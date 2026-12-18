//! Isolated storage exercise. Accept one JSON command on stdin, using a private Unix socket.
mod catalog;
mod issue;
mod memory;
mod presentation;
use presentation::markdown;

async fn views(
    tx: &Transaction<'_>,
    scope: &str,
) -> Result<std::collections::BTreeMap<String, Value>> {
    let rows = tx
        .query(
            "SELECT doc::text FROM rc7.heads WHERE scope=$1 AND NOT retired",
            &[&scope],
        )
        .await?;
    let docs = rows
        .iter()
        .map(|row| serde_json::from_str(row.get(0)))
        .collect::<serde_json::Result<Vec<_>>>()?;
    memory::compute(&docs)
}

use catalog::{compile, resolve, string};
use serde_json::{json, Value};
use tokio_postgres::{Config, NoTls, Transaction};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

async fn install(tx: &Transaction<'_>, scope: &str, r: &Value) -> Result<Value> {
    let shapes = compile(r)?;
    let fixture: Value = serde_json::from_str(include_str!("memory.json"))?;
    for d in r["definitions"].as_array().unwrap() {
        if d["authority"] == memory::URI && d != &fixture["definitions"][0] {
            return Err("unexpected Memory definition".into());
        }
    }
    // Serialize closure registrations shared by otherwise independent scopes.
    tx.query_one("SELECT pg_advisory_xact_lock(701991)", &[])
        .await?;
    for d in r["definitions"].as_array().unwrap() {
        let uri = string(d, "authority")?;
        tx.execute(
            "INSERT INTO rc7.packages VALUES($1,$2::text::jsonb) ON CONFLICT DO NOTHING",
            &[&uri, &d.to_string()],
        )
        .await?;
        if !tx
            .query_one(
                "SELECT definition=$2::text::jsonb FROM rc7.packages WHERE uri=$1",
                &[&uri, &d.to_string()],
            )
            .await?
            .get::<_, bool>(0)
        {
            return Err("authority conflict".into());
        }
    }
    for ((uri, name), shape) in shapes {
        tx.execute(
            "INSERT INTO rc7.types VALUES($1,$2,$3::text::jsonb) ON CONFLICT DO NOTHING",
            &[&uri, &name, &shape.to_string()],
        )
        .await?;
    }
    let row=tx.query_one("INSERT INTO rc7.catalog VALUES($1,1,$2::text::jsonb)
        ON CONFLICT(scope) DO UPDATE SET generation=rc7.catalog.generation+1,bindings=excluded.bindings
        RETURNING generation",&[&scope,&r["bindings"].to_string()]).await?;
    Ok(json!({"generation":row.get::<_,i64>(0)}))
}

fn predicate(bindings: &Value, viewer: &str, p: Option<&Value>) -> Result<Option<String>> {
    let Some(p) = p else { return Ok(None) };
    if !p.as_object().is_some_and(|o| {
        o.keys()
            .all(|k| matches!(k.as_str(), "type" | "match" | "negate"))
    }) {
        return Err("unsupported predicate".into());
    }
    let mode = p.get("match").unwrap_or(&Value::Null);
    if p.get("match").is_some() && mode != "exact" && mode != "is-a" {
        return Err("unsupported match".into());
    }
    let negate = p
        .get("negate")
        .map_or(Some(false), Value::as_bool)
        .ok_or("invalid negate")?;
    Ok(Some(
        json!({"type":resolve(bindings,viewer,&p["type"])?,"match":mode,"negate":negate})
            .to_string(),
    ))
}
async fn run(tx: &Transaction<'_>, r: &Value) -> Result<Value> {
    if r["scope"] == "issue" {
        return issue::run(tx, r).await;
    }
    let scope = string(r, "scope")?;
    let op = string(r, "op")?;
    let write = matches!(op, "create" | "update" | "previewDelete" | "delete");
    for key in r.as_object().unwrap().keys() {
        let allowed = match key.as_str() {
            "op" | "scope" | "viewer" => true,
            "definitions" | "bindings" => op == "install",
            "type" => matches!(op, "resolve" | "create" | "update"),
            "body" => matches!(op, "create" | "update"),
            "key" | "generation" => write,
            "guard" | "ifRev" => write && op != "create",
            "id" => write || matches!(op, "show" | "markdown"),
            "rev" => matches!(op, "show" | "markdown"),
            "filter" => matches!(op, "list" | "query" | "count"),
            _ => false,
        };
        if !allowed {
            return Err("unsupported argument".into());
        }
    }
    let lock = if write || op == "install" {
        "pg_advisory_xact_lock"
    } else {
        "pg_advisory_xact_lock_shared"
    };
    tx.query_one(
        &format!("SELECT {lock}(hashtextextended($1,991))"),
        &[&scope],
    )
    .await?;
    if op == "install" {
        return install(tx, scope, r).await;
    }
    let viewer = string(r, "viewer")?;
    let row = tx
        .query_one(
            "SELECT generation,bindings::text FROM rc7.catalog WHERE scope=$1",
            &[&scope],
        )
        .await?;
    let generation: i64 = row.get(0);
    let bindings: Value = serde_json::from_str(row.get(1))?;
    if op == "resolve" {
        return Ok(json!({"generation":generation,"type":resolve(&bindings,viewer,&r["type"])?}));
    }
    if matches!(op, "list" | "query" | "count") {
        let filter = predicate(&bindings, viewer, r.get("filter"))?;
        let aggregate = if op == "count" {
            "count(*)"
        } else {
            "coalesce(jsonb_agg(doc ORDER BY id),'[]')"
        };
        let query = format!(
            "SELECT ({aggregate})::text FROM rc7.heads
            WHERE scope=$1 AND NOT retired AND rc7.matches(shape,$2::text::jsonb)"
        );
        let row = tx.query_one(&query, &[&scope, &filter]).await?;
        let mut value: Value = serde_json::from_str(row.get(0))?;
        if let Some(items) = value.as_array_mut() {
            if items.iter().any(memory::applies) {
                let computed = views(tx, scope).await?;
                for item in items.iter_mut().filter(|v| memory::applies(v)) {
                    item["computed"] = computed[string(item, "id")?].clone();
                }
            }
        }
        return Ok(value);
    }
    let id = string(r, "id")?;
    if matches!(op, "show" | "markdown") {
        let rev = r
            .get("rev")
            .map(|v| v.as_i64().ok_or("invalid revision"))
            .transpose()?;
        let row = tx
            .query_opt(
                "SELECT doc::text, shape::text FROM rc7.versions WHERE scope=$1 AND id=$2
             AND ($3::bigint IS NULL OR rev=$3) ORDER BY rev DESC LIMIT 1",
                &[&scope, &id, &rev],
            )
            .await?
            .ok_or("unknown id")?;
        let mut doc: Value = serde_json::from_str(row.get(0))?;
        if memory::applies(&doc) {
            if rev.is_some() {
                return Err("Memory pins unsupported".into());
            }
            doc["computed"] = views(tx, scope)
                .await?
                .remove(id)
                .ok_or("unresolved Memory")?;
        }
        if op == "markdown" {
            let shape = serde_json::from_str(row.get(1))?;
            return Ok(Value::String(markdown(&doc, &shape)?));
        }
        return Ok(doc);
    }
    if !write {
        return Err("unknown command".into());
    }
    let key = string(r, "key")?;
    if let Some(row) = tx
        .query_opt(
            "SELECT request=$4::text::jsonb, reply::text FROM rc7.replays
         WHERE scope=$1 AND viewer=$2 AND key=$3",
            &[&scope, &viewer, &key, &r.to_string()],
        )
        .await?
    {
        if !row.get::<_, bool>(0) {
            return Err("key conflict".into());
        }
        return Ok(serde_json::from_str(row.get(1))?);
    }
    if r["generation"].as_i64() != Some(generation) {
        return Err("stale catalog".into());
    }
    let current = tx
        .query_opt(
            "SELECT doc::text FROM rc7.heads WHERE scope=$1 AND id=$2",
            &[&scope, &id],
        )
        .await?;
    let mut rev = 1;
    let mut body = Value::Null;
    let mut ty = Value::Null;
    if op == "create" {
        if current.is_some() || r.get("guard").is_some() || r.get("ifRev").is_some() {
            return Err("invalid create".into());
        }
    } else {
        let row = current.ok_or("unknown id")?;
        let old: Value = serde_json::from_str(row.get(0))?;
        if old["retired"] == true {
            return Err("retired".into());
        }
        if r.get("ifRev").is_some_and(|v| v != &old["rev"]) {
            return Err("revision conflict".into());
        }
        let guard = predicate(&bindings, viewer, r.get("guard"))?;
        if !tx
            .query_one(
                "SELECT rc7.matches(shape,$3::text::jsonb) FROM rc7.heads WHERE scope=$1 AND id=$2",
                &[&scope, &id, &guard],
            )
            .await?
            .get::<_, bool>(0)
        {
            return Err("412 precondition-failed".into());
        }
        if memory::applies(&old) && matches!(op, "previewDelete" | "delete") {
            return Err("Memory deletion unsupported".into());
        }
        if op == "previewDelete" {
            return record(tx, r, old).await;
        }
        rev = old["rev"].as_i64().unwrap() + 1;
        ty = old["type"].clone();
        body = old["body"].clone();
    }
    if let Some(arg) = r.get("type") {
        let resolved = resolve(&bindings, viewer, arg)?;
        if op == "update"
            && ty != resolved
            && (ty["authority"] == memory::URI || resolved["authority"] == memory::URI)
        {
            return Err("Memory retyping unsupported".into());
        }
        ty = resolved;
    }
    if let Some(value) = r.get("body") {
        body = value.clone()
    }
    if !body.is_object() {
        return Err("object body required".into());
    }
    let uri = string(&ty, "authority")?;
    let name = string(&ty, "type")?;
    let row = tx
        .query_one(
            "SELECT shape::text FROM rc7.types WHERE uri=$1 AND name=$2",
            &[&uri, &name],
        )
        .await?;
    let shape: Value = serde_json::from_str(row.get(0))?;
    presentation::validate(&shape, &body)?;
    tx.execute(
        "INSERT INTO rc7.history VALUES($1,$2,$3,$4,$5,$6::text::jsonb,$7)",
        &[
            &scope,
            &id,
            &rev,
            &uri,
            &name,
            &body.to_string(),
            &(op == "delete"),
        ],
    )
    .await?;
    let row = tx
        .query_one(
            "SELECT doc::text FROM rc7.heads WHERE scope=$1 AND id=$2",
            &[&scope, &id],
        )
        .await?;
    let doc: Value = serde_json::from_str(row.get(0))?;
    if memory::applies(&doc) {
        views(tx, scope).await?;
    }
    record(tx, r, doc).await
}

async fn record(tx: &Transaction<'_>, r: &Value, reply: Value) -> Result<Value> {
    tx.execute(
        "INSERT INTO rc7.replays VALUES($1,$2,$3,$4::text::jsonb,$5::text::jsonb)",
        &[
            &string(r, "scope")?,
            &string(r, "viewer")?,
            &string(r, "key")?,
            &r.to_string(),
            &reply.to_string(),
        ],
    )
    .await?;
    Ok(reply)
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let root = std::env::args()
        .nth(1)
        .ok_or("private socket directory required")?;
    if !root.starts_with('/') {
        return Err("absolute socket directory required".into());
    }
    let (mut client, conn) = Config::new()
        .host_path(root)
        .user("fixture")
        .dbname("postgres")
        .connect(NoTls)
        .await?;
    tokio::spawn(conn);
    let req: Value = serde_json::from_reader(std::io::stdin())?;
    if req["op"] == "init" {
        client.batch_execute(include_str!("schema.sql")).await?;
        return Ok(());
    }
    let tx = client.transaction().await?;
    let reply = run(&tx, &req).await?;
    tx.commit().await?;
    println!("{reply}");
    Ok(())
}
