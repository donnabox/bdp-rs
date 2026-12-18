//! Two installed Issue services, one private correspondence file per pair.
use crate::{
    contract,
    coordinator::{local_path, Coordinator, Endpoint, Intent, Result},
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{collections::BTreeMap, path::Path, sync::OnceLock};
const LIST: &str = "sync/fetchIssues";
const GET: &str = "sync/fetchIssue";
const CREATE: &str = "sync/createIssue";
const EDIT: &str = "sync/updateIssue";
const FIELDS: [&str; 4] = ["title", "description", "status", "blocked"];

pub async fn discover(port: u16, scope: &str) -> Result<Endpoint> {
    let authority =
        json!({"scope":"uri","id":"https://pkg.gastownhall.dev/issue","rev":contract::REVISION});
    let e =
        Endpoint::discover(port, scope, &authority, "0.2.3", &[LIST, GET, CREATE, EDIT]).await?;
    for name in [LIST, GET, CREATE, EDIT] {
        let body = &e.members[name]["body"];
        if body["safe"] != matches!(name, LIST | GET)
            || body.get("limits").is_some_and(|l| !l.is_object())
            || FIELDS
                .iter()
                .any(|f| !allows(&e, name, "fields", &json!(f)))
        {
            return Err("requires four-field Issue installation".into());
        }
    }
    Ok(e)
}
fn allows(e: &Endpoint, member: &str, key: &str, value: &Value) -> bool {
    e.members[member]["body"]["limits"]
        .get(key)
        .is_none_or(|list| list.as_array().is_some_and(|items| items.contains(value)))
}
fn guard(e: &Endpoint) -> Result<bool> {
    match e.members[EDIT]["body"]["limits"].get("ifRevision") {
        None | Some(Value::Bool(true)) => Ok(true),
        Some(Value::Bool(false)) => Ok(false),
        _ => Err("invalid guard limit".into()),
    }
}
fn incremental(e: &Endpoint) -> bool {
    let body = &e.members[LIST]["body"];
    body["limits"].get("since").is_none_or(|v| v == true)
        && body["signature"]["parameters"]
            .as_array()
            .is_some_and(|ps| {
                ps.iter()
                    .any(|p| p["name"] == "since" && p["required"] == false)
            })
}
#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
struct Identity {
    id: String,
    identifier: Option<String>,
}
#[derive(Clone, Serialize, Deserialize)]
struct Pair {
    ids: [Identity; 2],
    baseline: Value,
}
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Book {
    visibility: String,
    checkpoints: [Option<String>; 2],
    rounds: u64,
    pairs: Vec<Pair>,
}
impl Book {
    fn find(&self, side: usize, id: &str) -> Option<usize> {
        self.pairs.iter().position(|p| p.ids[side].id == id)
    }
}
fn identity(row: &Value) -> Result<Identity> {
    static SCHEMA: OnceLock<jsonschema::Validator> = OnceLock::new();
    let schema = SCHEMA.get_or_init(|| {
        let ty = contract::operations("", |_| Value::Null)
            .into_iter()
            .find(|op| op.member_name == GET)
            .unwrap()
            .success
            .unwrap();
        let inline: Value = serde_json::from_slice(&ty.0).unwrap();
        jsonschema::validator_for(
            &serde_json::from_str(inline["jsonSchema"]["text"].as_str().unwrap()).unwrap(),
        )
        .unwrap()
    });
    if !schema.is_valid(row)
        || !row["fields"]["blocked"].is_boolean()
        || row
            .get("updatedAt")
            .is_some_and(|t| !contract::utc_second(t.as_str().unwrap()))
    {
        return Err("incomplete observation".into());
    }
    let id = row["ref"]["id"].as_str().unwrap();
    let identifier = row["identifier"].as_str();
    if !local_path(id) || identifier == Some("") {
        return Err("invalid identity".into());
    }
    Ok(Identity {
        id: id.into(),
        identifier: identifier.map(String::from),
    })
}
fn fields(row: &Value) -> Value {
    Value::Object(
        FIELDS
            .into_iter()
            .map(|k| (k.into(), row["fields"][k].clone()))
            .collect(),
    )
}
fn winner(base: &Value, left: &Value, right: &Value) -> Result<Option<usize>> {
    if left == right {
        Ok(None)
    } else if right == base {
        Ok(Some(0))
    } else if left == base {
        Ok(Some(1))
    } else {
        Err("conflict: both issues changed".into())
    }
}
fn update(e: &Endpoint, row: &Value) -> Result<Value> {
    let mut args = json!({"target":{"id":row["ref"]["id"]}});
    if guard(e)? {
        args["ifRevision"] = row["ref"]
            .get("rev")
            .ok_or("missing revision for guarded update")?
            .clone();
    }
    Ok(args)
}
fn apply(book: &mut Book, intent: &Intent, row: &Value) -> Result<()> {
    let id = identity(row)?;
    let side = intent.side;
    let args = &intent.request["arguments"];
    if let Some(delta) = args["fields"].as_object() {
        for (k, v) in delta {
            if row["fields"].get(k) != Some(v) {
                return Err("receipt differs from request".into());
            }
        }
    }
    if intent.member == CREATE {
        let source: Identity = serde_json::from_value(intent.context.clone())?;
        if book.find(side, &id.id).is_some() || book.find(1 - side, &source.id).is_some() {
            return Err("duplicate correspondence".into());
        }
        let mut ids = [source, id];
        if side == 0 {
            ids.swap(0, 1)
        }
        book.pairs.push(Pair {
            ids,
            baseline: fields(row),
        });
    } else {
        let index = book
            .find(side, args["target"]["id"].as_str().ok_or("missing target")?)
            .ok_or("unknown target")?;
        let pair = &mut book.pairs[index];
        if pair.ids[side] != id {
            return Err("identity changed on edit".into());
        }
        if args.get("fields").is_some() {
            if fields(row) != intent.context {
                return Err("unexpected stored fields".into());
            }
            pair.baseline = intent.context.clone();
        } else {
            let deps = row["dependencies"]
                .as_array()
                .ok_or("unobserved dependencies")?;
            if let Some(add) = args.get("addDependencies") {
                if !deps.contains(&add[0]) {
                    return Err("link absent after add".into());
                }
            } else if deps.contains(&args["removeDependencies"][0]) {
                return Err("link present after removal".into());
            }
        }
    }
    Ok(())
}

type Rows = BTreeMap<String, Value>;
async fn walk(e: &Endpoint, bound: Option<&str>) -> Result<(Rows, Option<String>)> {
    let args = if let Some(t) = bound.filter(|_| incremental(e)) {
        json!({"since":t})
    } else {
        json!({})
    };
    let reply = e.read(LIST, args.clone()).await?;
    let mut rows = Rows::new();
    let mut max = None;
    for row in reply.as_array().ok_or("not an inventory")? {
        let id = identity(row)?;
        if incremental(e) {
            let stamp = row["updatedAt"]
                .as_str()
                .ok_or("missing modification time")?;
            if args["since"].as_str().is_some_and(|t| stamp < t) {
                return Err("inventory precedes bound".into());
            }
            max = max.max(Some(stamp.to_owned()));
        }
        if rows.insert(id.id, row.clone()).is_some() {
            return Err("duplicate inventory id".into());
        }
    }
    Ok((rows, max))
}
async fn point(e: &Endpoint, id: &Identity) -> Result<Value> {
    let row = e.read(GET, json!({"target":{"id":id.id}})).await?;
    if identity(&row)? != *id {
        return Err("identity changed: explicit rebinding required".into());
    }
    Ok(row)
}

#[derive(Default)]
pub struct Options {
    pub init: bool,
    pub single_writer: bool,
    pub confirmed_journal: bool,
    pub full: bool,
    pub visibility: String,
    pub link: Option<Link>,
}
pub struct Link {
    pub add: bool,
    pub kind: String,
    pub source: String,
    pub target: String,
}

pub async fn sync(dir: &Path, endpoints: [Endpoint; 2], opts: Options) -> Result<usize> {
    if opts.visibility.is_empty() {
        return Err("visibility context required".into());
    }
    for e in &endpoints {
        if !guard(e)? && !opts.single_writer {
            return Err("unguarded endpoint requires --single-writer".into());
        }
    }
    let mut c = Coordinator::<Book>::open(dir, endpoints, opts.init)?;
    if c.has_pending() && c.data().visibility != opts.visibility {
        return Err("pending call belongs to another visibility context".into());
    }
    c.recover(opts.confirmed_journal, apply).await?;
    let mut next = c.data().clone();
    if next.visibility != opts.visibility {
        next.visibility = opts.visibility;
        next.checkpoints = [None, None];
        c.checkpoint(next.clone())?;
    }
    let full = opts.full || next.rounds.is_multiple_of(10);
    let mut rows = [Rows::new(), Rows::new()];
    // Complete both walks and verify known identities before any fresh writes.
    for (side, slot) in rows.iter_mut().enumerate() {
        let bound = if full {
            None
        } else {
            next.checkpoints[side].as_deref()
        };
        let (mut inventory, high) = walk(&c.endpoints[side], bound).await?;
        next.checkpoints[side] = next.checkpoints[side].clone().max(high);
        for pair in &next.pairs {
            let id = &pair.ids[side];
            if let Some(row) = inventory.get(&id.id) {
                if identity(row)? != *id {
                    return Err("reused address".into());
                }
            }
            inventory.insert(id.id.clone(), point(&c.endpoints[side], id).await?);
        }
        let mut seen = std::collections::BTreeSet::new();
        for row in inventory.values() {
            if row["identifier"].as_str().is_some_and(|s| !seen.insert(s)) {
                return Err("duplicate identifier".into());
            }
        }
        *slot = inventory;
    }
    // Detect divergent pairs before dispatching any of this round's edits.
    let mut edits = Vec::new();
    for pair in &mut next.pairs {
        let observed = [&rows[0][&pair.ids[0].id], &rows[1][&pair.ids[1].id]];
        let values = observed.map(fields);
        let source = winner(&pair.baseline, &values[0], &values[1])?;
        if let Some(src) = source {
            edits.push((1 - src, observed[1 - src], values[src].clone()));
        }
        pair.baseline = values[source.unwrap_or(0)].clone();
    }
    for (dst, row, desired) in edits {
        edit_fields(&mut c, dst, row, &desired).await?;
    }
    for (src, inventory) in rows.iter().enumerate() {
        for (id, row) in inventory {
            if c.data().find(src, id).is_some() {
                continue;
            }
            let dst = 1 - src;
            let mut create = fields(row);
            let desired = create.clone();
            if !allows(&c.endpoints[dst], CREATE, "statuses", &create["status"]) {
                if !allows(&c.endpoints[dst], EDIT, "statuses", &desired["status"]) {
                    return Err("unrepresentable status".into());
                }
                create["status"] = json!("open");
            }
            c.write(
                dst,
                CREATE,
                json!({"fields":create}),
                json!(identity(row)?),
                apply,
            )
            .await?;
            if desired != create {
                let created =
                    point(&c.endpoints[dst], &c.data().pairs.last().unwrap().ids[dst]).await?;
                if fields(&created) != create {
                    return Err("concurrent change after create".into());
                }
                edit_fields(&mut c, dst, &created, &desired).await?;
            }
        }
    }
    if let Some(link) = opts.link {
        edit_link(&mut c, link).await?;
    }
    next.pairs
        .extend_from_slice(&c.data().pairs[next.pairs.len()..]);
    next.rounds += 1;
    c.checkpoint(next)?;
    Ok(c.writes)
}

async fn edit_fields(
    c: &mut Coordinator<Book>,
    dst: usize,
    row: &Value,
    desired: &Value,
) -> Result<()> {
    let mut args = update(&c.endpoints[dst], row)?;
    let mut delta = json!({});
    for key in FIELDS {
        if row["fields"][key] != desired[key] {
            if key == "status" && !allows(&c.endpoints[dst], EDIT, "statuses", &desired[key]) {
                return Err("unrepresentable status".into());
            }
            delta[key] = desired[key].clone();
        }
    }
    args["fields"] = delta;
    c.write(dst, EDIT, args, desired.clone(), apply).await
}

// Explicit instructions use left-hand IDs. Inventory absence never unlinks.
async fn edit_link(c: &mut Coordinator<Book>, link: Link) -> Result<()> {
    let pair = |id: &str| {
        c.data()
            .find(0, id)
            .map(|i| c.data().pairs[i].ids.clone())
            .ok_or("unpaired endpoint")
    };
    let src = pair(&link.source)?;
    let dst = pair(&link.target)?;
    if src == dst {
        return Err("self link".into());
    }
    let mut edits = vec![];
    for side in 0..2 {
        let e = &c.endpoints[side];
        if !allows(e, EDIT, "dependencyKinds", &json!(link.kind))
            || e.members[EDIT]["body"]["limits"]["maxDependencyEdits"] == 0
        {
            return Err("unsupported link".into());
        }
        let row = point(e, &src[side]).await?;
        let peer = point(e, &dst[side]).await?;
        let deps = row["dependencies"].as_array().ok_or("unknown links")?;
        let edge = json!({"kind":link.kind,"direction":"outgoing","peer":{"id":dst[side].id}});
        if deps.contains(&edge) == link.add {
            continue;
        }
        if link.add
            && link.kind == "ParentChild"
            && peer["dependencies"]
                .as_array()
                .ok_or("unknown parent")?
                .iter()
                .any(|d| d["kind"] == "ParentChild" && d["direction"] == "incoming")
        {
            return Err("different parent".into());
        }
        let mut args = update(e, &row)?;
        args[if link.add {
            "addDependencies"
        } else {
            "removeDependencies"
        }] = json!([edge]);
        edits.push((side, args));
    }
    for (side, args) in edits {
        c.write(side, EDIT, args, Value::Null, apply).await?;
    }
    Ok(())
}
