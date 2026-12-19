//! Isolated fixture store. One atomic file per resource, one directory per scope.
#[path = "../../bdp-postgres/examples/rc7/catalog.rs"]
mod catalog;
#[path = "../../bdp-postgres/examples/rc7/memory.rs"]
mod memory;
#[path = "../../bdp-postgres/examples/rc7/presentation.rs"]
mod presentation;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use catalog::{resolve, string};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    path::Path,
};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn publish(dir: &Path, name: &str, value: &Value) -> Result<()> {
    let tmp = dir.join(format!(".{}.tmp", uuid::Uuid::new_v4()));
    let file = File::create_new(&tmp)?;
    serde_json::to_writer_pretty(&file, value)?;
    file.sync_all()?;
    fs::rename(tmp, dir.join(name))?;
    File::open(dir)?.sync_all()?;
    Ok(())
}

fn filename(id: &str) -> String {
    format!("{}.json", URL_SAFE_NO_PAD.encode(id))
}

fn run(dir: &Path, r: &Value) -> Result<Value> {
    let lock = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join(".lock"))?;
    lock.lock()?;
    let fixture: Value =
        serde_json::from_str(include_str!("../../bdp-postgres/examples/rc7/memory.json"))?;
    let op = string(r, "op")?;
    let viewer = string(r, "viewer")?;
    if r["scope"] != fixture["scope"] {
        return Err("unsupported scope".into());
    }
    let shapes = catalog::compile(&fixture)?;
    let bindings = &fixture["bindings"];
    let manifest = dir.join("catalog");
    if op == "install" {
        let mut input = r.clone();
        input.as_object_mut().unwrap().remove("viewer");
        if input != fixture || manifest.try_exists()? {
            return Err("expected fresh Memory fixture".into());
        }
        publish(dir, "catalog", &fixture)?;
        return Ok(json!({"generation":1}));
    }
    if serde_json::from_reader::<_, Value>(File::open(manifest)?)? != fixture {
        return Err("catalog mismatch".into());
    }
    let write = matches!(op, "create" | "update");
    if matches!(op, "delete" | "previewDelete") {
        return Err("Memory deletion unsupported".into());
    }
    if r.get("rev").is_some() {
        return Err("Memory pins unsupported".into());
    }
    for k in r.as_object().unwrap().keys() {
        let ok = match k.as_str() {
            "scope" | "viewer" | "op" => true,
            "id" => write || matches!(op, "show" | "markdown"),
            "key" | "generation" | "body" | "type" => write,
            "ifRev" => op == "update",
            "filter" => matches!(op, "list" | "query" | "count"),
            _ => false,
        };
        if !ok {
            return Err("unsupported argument".into());
        }
    }
    let mut docs = BTreeMap::new();
    let mut records = BTreeMap::new();
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.extension().is_none_or(|e| e != "json") {
            continue;
        }
        let record: Value = serde_json::from_reader(File::open(&path)?)?;
        let doc = &record["doc"];
        let id = string(doc, "id")?.to_owned();
        if path != dir.join(filename(&id))
            || doc["type"]["authority"] != memory::URI
            || !shapes.contains_key(&(memory::URI, string(&doc["type"], "type")?))
        {
            return Err("invalid stored document".into());
        }
        docs.insert(id.clone(), doc.clone());
        records.insert(id, record);
    }
    if write {
        let id = string(r, "id")?;
        let token = json!([viewer, string(r, "key")?]).to_string();
        for record in records.values() {
            if let Some(saved) = record["receipts"].get(&token) {
                if saved["request"] != *r {
                    return Err("key conflict".into());
                }
                return Ok(saved["reply"].clone());
            }
        }
        if r["generation"] != 1 {
            return Err("stale catalog".into());
        }
        let (ty, rev, body) = if op == "create" {
            if docs.contains_key(id) {
                return Err("invalid create".into());
            }
            (resolve(bindings, viewer, &r["type"])?, 1, &r["body"])
        } else {
            let old = docs.get(id).ok_or("unknown id")?;
            if r.get("ifRev").is_some_and(|v| *v != old["rev"]) {
                return Err("revision conflict".into());
            }
            if let Some(arg) = r.get("type") {
                if resolve(bindings, viewer, arg)? != old["type"] {
                    return Err("Memory retyping unsupported".into());
                }
            }
            (
                old["type"].clone(),
                old["rev"].as_u64().ok_or("invalid revision")? + 1,
                r.get("body").unwrap_or(&old["body"]),
            )
        };
        if !body.is_object() {
            return Err("object body required".into());
        }
        let shape = &shapes[&(memory::URI, string(&ty, "type")?)];
        presentation::validate(shape, body)?;
        let mut doc = json!({"id":id,"type":ty,"body":body,"rev":rev,"retired":false});
        for (selector, slot) in [("titleProperty", "title"), ("bodyProperty", "bodyText")] {
            if let Some(field) = shape[selector].as_str() {
                if let Some(text) = body[field].as_str() {
                    if slot != "title" || !text.is_empty() {
                        doc[slot] = json!(text)
                    }
                }
            }
        }
        docs.insert(id.to_owned(), doc.clone());
        memory::compute(&docs.into_values().collect::<Vec<_>>())?;
        let mut record = records.remove(id).unwrap_or_else(|| json!({"receipts":{}}));
        record["doc"] = doc.clone();
        record["receipts"][token] = json!({"request":r,"reply":doc});
        publish(dir, &filename(id), &record)?;
        return Ok(doc);
    }
    let mut rows: Vec<_> = docs.into_values().collect();
    let mut views = memory::compute(&rows)?;
    for row in &mut rows {
        if let Some(view) = views.remove(string(row, "id")?) {
            row["computed"] = view
        }
    }
    if matches!(op, "show" | "markdown") {
        let id = string(r, "id")?;
        let doc = rows
            .into_iter()
            .find(|d| d["id"] == id)
            .ok_or("unknown id")?;
        if op == "show" {
            return Ok(doc);
        }
        return Ok(json!(presentation::markdown(
            &doc,
            &shapes[&(memory::URI, string(&doc["type"], "type")?)]
        )?));
    }
    if let Some(filter) = r.get("filter") {
        if !filter
            .as_object()
            .is_some_and(|o| o.len() == 1 && o.contains_key("type"))
        {
            return Err("unsupported predicate".into());
        }
        let ty = resolve(bindings, viewer, &filter["type"])?;
        rows.retain(|d| {
            shapes[&(memory::URI, d["type"]["type"].as_str().unwrap())]["ancestors"]
                .as_array()
                .unwrap()
                .contains(&ty)
        });
    }
    match op {
        "list" | "query" => Ok(Value::Array(rows)),
        "count" => Ok(json!(rows.len())),
        _ => Err("unsupported command".into()),
    }
}

fn main() -> Result<()> {
    let dir = std::env::args()
        .nth(1)
        .ok_or("private directory required")?;
    let request = serde_json::from_reader(std::io::stdin())?;
    println!("{}", run(Path::new(&dir), &request)?);
    Ok(())
}
