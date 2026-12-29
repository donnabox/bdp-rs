//! Offline installation for the two fixed packages of gastownhall/bdp
//! d69a6d4e0e889c91dc8ab1833f101620b5d81f65. See scripts/rc811-documents.py.
//! No authority or schema is obtained from the service under test.
pub mod graph;
pub mod leaf;
pub mod protected;
use serde_json::{Value, json};
use serde_yaml::Value as Yaml;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

const MODEL: &str = "c1fccbf52659a93a017733c85109bbc4dfc6514140c8b1660931553ee07b2d51";
const CORE: &str = "68c592557a34783d0ee58131d1338ad883a0e26f6fd9cea1a58492173738df6e";

pub(super) fn digest(data: &[u8]) -> String {
    Sha256::digest(data)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn declaration(text: &str, expected: &str) -> Result<Yaml, String> {
    if digest(text.as_bytes()) != expected {
        return Err("wrong package document".into());
    }
    let (mapping, _) = super::markdown_parts(text)?;
    // The installed schema uses machine numbers. Refuse unsupported precision
    // before conversion. Decode JSON into the ordered representation directly
    // to preserve parameter order without a second YAML scalar resolver.
    super::request::exact_numbers("declaration", mapping.as_bytes())
        .map_err(|_| "unsupported declaration precision")?;
    serde_json::from_str(&mapping).map_err(|e| e.to_string())
}

// Traverse the pinned local JSON Schema graph once per reachable definition.
// Never fetch a URL or use a runtime resolver.
fn inline(source: &Value, defs: &Value) -> Value {
    fn collect(v: &Value, defs: &Value, out: &mut BTreeMap<String, Value>) {
        match v {
            Value::Object(m) => {
                if let Some(r) = m.get("$ref").and_then(Value::as_str) {
                    let key = r.strip_prefix("#/$defs/").expect("local Set 1 reference");
                    if !out.contains_key(key) {
                        let def = defs.get(key).expect("closed Set 1");
                        out.insert(key.to_owned(), def.clone());
                        collect(def, defs, out);
                    }
                }
                for value in m.values() {
                    collect(value, defs, out)
                }
            }
            Value::Array(a) => {
                for value in a {
                    collect(value, defs, out)
                }
            }
            _ => {}
        }
    }
    let mut closure = BTreeMap::new();
    collect(source, defs, &mut closure);
    let mut schema = source.clone();
    schema["$defs"] = json!(closure);
    json!({"kind":"json-type","jsonSchema":{"kind":"inline","text":schema.to_string()}})
}

fn operation(name: &str, decl: &Yaml, defs: &Value) -> Value {
    let args = &defs[format!("core.{name}.arguments")];
    let mut params = vec![];
    for (key, p) in decl["parameters"].as_mapping().unwrap() {
        let key = key.as_str().unwrap();
        let raw = &args["properties"][key];
        let typ = if p["type"] == "sequence" {
            json!({"kind":"sequence","element":inline(&raw["items"],defs)})
        } else {
            inline(raw, defs)
        };
        let mut entry = json!({"name":key,"type":typ,"required":p["optional"]!=true});
        if let Some(v) = p.get("default") {
            entry["default"] = json!(v);
        }
        if let Some(hint) = p["$metadata"].get("extern.cli") {
            entry["metadata"] = json!({"extern.cli":hint});
        }
        if let Some(about) = p["$metadata"].get("description") {
            entry["about"] = json!(about);
        }
        params.push(entry);
    }
    let success = match decl["success"]["type"].as_str() {
        Some(kind @ ("sequence" | "stream")) => {
            json!({"kind":kind,"element":inline(&defs[format!("core.{name}.responseItem")],defs)})
        }
        _ => inline(&defs[format!("core.{name}.success")], defs),
    };
    let mut body =
        json!({"signature":{"parameters":params,"success":success},"safe":decl["safe"]==true});
    if decl["idempotent"] == true {
        body["idempotent"] = json!(true);
    }
    // Core write-atomic. The installed workspace plans and validates these
    // three writes under its transaction lock before acknowledging commit.
    if matches!(name, "create" | "update" | "delete") {
        body["atomic"] = json!(true);
    }
    // The development profile only supports exact revision guards.
    let limits = match name {
        "list" => json!({"conditions":[],"sort":false,"selector":false,"maxLimit":1000}),
        "update" => json!({"ifRevision":true,"ifAbsent":false,"precondition":false}),
        "delete" => json!({"ifRevision":true,"ifAffected":false,"precondition":false}),
        _ => return body,
    };
    body["limits"] = limits;
    body["limitsFor"] = json!("0.2.3");
    body
}

fn seal(
    rows: &mut BTreeMap<String, Value>,
    model: &str,
    id: String,
    kind: &str,
    body: Value,
) -> Value {
    let mut row = json!({"id":{"id":id},"authority":model,"type":kind,"storageClass":"intrinsic","body":body});
    // Omission means durable. Pin the complete stable template before
    // adding scope-local installation times and anonymous provenance.
    if matches!(kind, "Package" | "PackageDefinition") {
        row.as_object_mut().unwrap().remove("storageClass");
    }
    if kind == "Operation" {
        let name = &row["body"]["memberName"];
        row["metadata"] = json!({"bdp.cli.paths":[{"words":["core",name],"outside":false}]});
    }
    row["id"]["rev"] = json!(digest(row.to_string().as_bytes()));
    let pin = row["id"].clone();
    assert!(rows.insert(id, row).is_none());
    pin
}

/// Derive all fixed points from both complete, byte-verified documents.
/// Generation alone does not register a service or authorize any operation.
pub fn fixed(model_doc: &str, core_doc: &str) -> Result<BTreeMap<String, Value>, String> {
    placed(model_doc, core_doc, |pkg, kind, name| {
        Ok(match kind {
            "Package" => format!("sys/packages/{pkg}"),
            "PackageDefinition" => format!("sys/definitions/{name}"),
            _ => format!("sys/packages/{pkg}/{name}"),
        })
    })
}

/// Only addresses vary. Derive the entire expected closure from the two
/// compiled document digests, including new pins for moved dependencies.
pub(super) fn placed(
    model_doc: &str,
    core_doc: &str,
    locate: impl Fn(&str, &str, &str) -> Result<String, String>,
) -> Result<BTreeMap<String, Value>, String> {
    let mut used = std::collections::BTreeSet::new();
    let mut place = |pkg: &str, kind: &str, name: &str| {
        let id = locate(pkg, kind, name)?;
        if !used.insert(id.clone()) {
            return Err("ambiguous placement".to_owned());
        }
        Ok(id)
    };
    let model = declaration(model_doc, MODEL)?;
    let core = declaration(core_doc, CORE)?;
    let authority = model["authority"].as_str().unwrap();
    let schema: Value = serde_json::from_str(include_str!("contract.json")).unwrap();
    let defs = &schema["$defs"];
    let mut rows = BTreeMap::new();
    let mut imports = json!({});
    for (decl, doc, hash) in [(&model, model_doc, MODEL), (&core, core_doc, CORE)] {
        let pkg = decl["package"].as_str().unwrap();
        let a = &decl["authority"];
        let prefix = place(pkg, "Package", "")?;
        let definition = seal(
            &mut rows,
            authority,
            place(pkg, "PackageDefinition", hash)?,
            "PackageDefinition",
            json!({"packageAuthority":a,"document":doc}),
        );
        let mut members = json!({});
        for (name, t) in decl["beadTypes"].as_mapping().unwrap() {
            let name = name.as_str().unwrap();
            let mut body = json!({"memberName":name,"packageAuthority":a,"definition":definition,
                "bodySchema":inline(&defs[format!("{pkg}.{name}")],defs)});
            let mut supers = vec![];
            let mut node = t;
            while let Some(parent) = node["refines"].as_str() {
                let parent = parent.strip_prefix("model.").unwrap_or(parent);
                supers.push(json!({"authority":authority,"memberName":parent}));
                node = &model["beadTypes"][parent];
            }
            if let Some(parent) = supers.first() {
                body["refines"] = json!({"kind":"type-ref","id":parent});
            }
            body["supertypes"] = json!(supers);
            if t["abstract"] == true {
                body["abstract"] = json!(true);
            }
            let id = place(pkg, "BeadType", name)?;
            members[name] = json!({"id":id});
            seal(&mut rows, authority, id, "BeadType", body);
        }
        if let Some(entries) = decl["operations"].as_mapping() {
            for (name, op) in entries {
                let name = name.as_str().unwrap();
                let mut body = operation(name, op, defs);
                body["definition"] = definition.clone();
                body["memberName"] = json!(name);
                body["packageAuthority"] = json!(a);
                let id = place(pkg, "Operation", name)?;
                members[name] = json!({"id":id});
                seal(&mut rows, authority, id, "Operation", body);
            }
        }
        let binding = json!({"name":pkg,"packageAuthority":a,"version":decl["version"],"definition":definition,"members":members,"imports":imports});
        imports[pkg] = seal(&mut rows, authority, prefix, "Package", binding);
    }
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn substitution_refused() {
        assert!(fixed("", "").is_err());
    }

    #[test]
    fn recursive_refs_are_local_and_bounded() {
        let defs = json!({"a":{"$ref":"#/$defs/b"},"b":{"$ref":"#/$defs/a"},"unused":{}});
        let result = inline(&defs["a"], &defs);
        let closed: Value =
            serde_json::from_str(result["jsonSchema"]["text"].as_str().unwrap()).unwrap();
        assert_eq!(closed["$defs"].as_object().unwrap().len(), 2);
        assert_eq!(closed["$defs"]["a"], defs["a"]);
        assert_eq!(closed["$defs"]["b"], defs["b"]);
    }

    #[test]
    #[ignore = "set BDP_DOCUMENTS to the output of scripts/rc811-documents.py"]
    fn public_documents() {
        let dir = std::path::PathBuf::from(std::env::var_os("BDP_DOCUMENTS").unwrap());
        let model = std::fs::read_to_string(dir.join("model.md")).unwrap();
        let core = std::fs::read_to_string(dir.join("core.md")).unwrap();
        assert!(fixed(&model, &format!("{core} ")).is_err());
        assert!(fixed(&format!(" {model}"), &core).is_err());
        let rows = fixed(&model, &core).unwrap();
        assert_eq!(rows.len(), 26);
        for name in ["create", "update", "delete"] {
            assert_eq!(
                rows[&format!("sys/packages/core/{name}")]["body"]["atomic"],
                true
            );
        }
        let contract: Value = serde_json::from_str(include_str!("contract.json")).unwrap();
        for (path, row) in &rows {
            assert_eq!(row["id"]["id"], *path);
            let mut source = row.clone();
            let pin = source["id"].as_object_mut().unwrap().remove("rev").unwrap();
            assert_eq!(pin, digest(source.to_string().as_bytes()));
            let mut schema = contract.clone();
            schema["$ref"] = json!(format!("#/$defs/model.{}", row["type"].as_str().unwrap()));
            let body = &row["body"];
            jsonschema::validator_for(&schema)
                .unwrap()
                .validate(body)
                .unwrap();
            if row["type"] != "PackageDefinition" {
                let def = &body["definition"];
                assert_eq!(rows[def["id"].as_str().unwrap()]["id"], *def);
            }
            if row["type"] == "Package" {
                for (name, r) in body["members"].as_object().unwrap() {
                    let item = &rows[r["id"].as_str().unwrap()]["body"];
                    assert_eq!(item["memberName"], *name);
                    assert_eq!(item["definition"], body["definition"]);
                }
            }
        }
        assert_eq!(
            rows["sys/packages/core"]["body"]["imports"]["model"],
            rows["sys/packages/model"]["id"]
        );
        let params = rows["sys/packages/core/list"]["body"]["signature"]["parameters"]
            .as_array()
            .unwrap();
        assert_eq!(params.len(), 5);
        assert!(params.iter().all(|p| p["required"] == false));
        assert_eq!(params[4]["name"], "includeSystem");
        assert_eq!(params[4]["default"], false);
        assert!(params[..4].iter().all(|p| p.get("default").is_none()));
        let dry = rows["sys/packages/core/delete"]["body"]["signature"]["parameters"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["name"] == "dryRun")
            .unwrap();
        assert_eq!(dry["metadata"]["extern.cli"]["default"], true);
        assert!(dry.get("default").is_none());
    }
}

#[cfg(test)]
mod profile {
    use super::*;

    fn read(front: &str) -> Result<Yaml, String> {
        let doc = format!("---\n{front}\n---\nignored");
        declaration(&doc, &digest(doc.as_bytes()))
    }

    #[test]
    fn rehashed_documents_still_require_core_yaml() {
        let mut accepted = Vec::new();
        for bad in [
            "package: !!str example",
            "fields: !!map {key: value}",
            "package: &p example",
            "fields: [&x example, *x]",
            "fields: {true: value}",
            "fields: {007: value}",
            "fields: {null: value}",
            "x: .inf",
            "x: .NaN",
            r#"fields: [{a: 1, "\u0061": 2}]"#,
            "x: 9007199254740993.1",
            "x: 1000000000000000.3",
            "x: -10000000000000003e-1",
            "x: 900719925474099312345",
        ] {
            if read(bad).is_ok() {
                accepted.push(bad);
            }
        }
        assert!(accepted.is_empty(), "{accepted:?}");
    }

    #[test]
    fn ordered_package_fields_and_exact_scalars() {
        let doc =
            read("parameters:\n  z: 007\n  a: no\n  'true': [9007199254740993, '007', 2026-01-01]")
                .unwrap();
        let keys = doc["parameters"]
            .as_mapping()
            .unwrap()
            .keys()
            .map(|key| key.as_str().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(keys, ["z", "a", "true"]);
        assert_eq!(
            json!(doc["parameters"]),
            json!({"z":7,"a":"no","true":[9007199254740993u64,"007","2026-01-01"]})
        );
    }
}
