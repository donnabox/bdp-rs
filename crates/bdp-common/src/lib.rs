//! RC7 Common Package bindings. Backends run a plan while holding their
//! own writer lock and validate the entire resulting snapshot before commit.
use bdp_primitives::*;
use bdp_protocol::{stdlib::cond::wire_path, wire::WireRep};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::OnceLock,
};
mod graph;
mod operations;

type Result<T> = std::result::Result<T, BdpError>;
type Docs = BTreeMap<String, Value>;
fn invalid(s: impl ToString) -> BdpError {
    BdpError::InvalidParameter {
        param: "arguments".into(),
        detail: s.to_string(),
    }
}
fn raw(v: &Value) -> RawJson {
    RawJson(v.to_string().into())
}
fn local(id: &str) -> ResourceId {
    ResourceId::head(Scope::This, Id(id.into()))
}
fn authority(package: &str) -> ResourceId {
    ResourceId::head(Scope::Web,Id(format!("https://pkg.gastownhall.dev/{package}/0.1.0-draft.1/09735a434b8b27b2ba24a3f703f29b99836d0df1").into()))
}
pub fn is_memory_authority(id: &str) -> bool {
    authority("memory").id.0.as_ref() == id
}

fn catalog() -> &'static Value {
    static DATA: OnceLock<Value> = OnceLock::new();
    DATA.get_or_init(|| serde_json::from_str(include_str!("catalog.json")).unwrap())
}
fn schema(ty: &str) -> Value {
    if let Some(inner) = ty.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        return json!({"kind":"array","element":schema(inner.trim())});
    }
    if let Some(inner) = ty.strip_prefix("set<").and_then(|s| s.strip_suffix('>')) {
        return json!({"kind":"set","element":schema(inner)});
    }
    if ty.starts_with("ref<") || matches!(ty, "ResourceRef" | "BondRef") {
        return json!({"kind":"ref"});
    }
    if ty.starts_with("rep<")
        || matches!(
            ty,
            "Resource" | "DependencyEntry" | "MemorySummary" | "MemoryView"
        )
    {
        return json!({"kind":"record","open":true,"properties":[]});
    }
    match ty {
        "integer" | "bool" => json!({"kind":"scalar","of":ty}),
        "any" | "Filter" | "Metadata" | "Dependency" => {
            json!({"kind":"json-type","jsonSchema":{"kind":"inline","text":"{}"}})
        }
        _ => json!({"kind":"scalar","of":"string"}),
    }
}
fn fields(pack: &str, name: &str) -> Vec<Value> {
    let ty = &catalog()[pack]["types"][name];
    let mut props = match ty["parent"].as_str() {
        Some("Bead") | None => vec![],
        Some(parent) => fields(pack, parent),
    };
    props.extend(ty["fields"].as_array().unwrap().iter().cloned());
    props
}
pub fn types(issues: bool) -> Vec<TypeDecl> {
    let mut out = vec![];
    for (pack, spec) in catalog().as_object().unwrap() {
        if pack == "issue" && !issues {
            continue;
        }
        let auth = authority(pack);
        for (name, ty) in spec["types"].as_object().unwrap() {
            let member_name = format!("{pack}/{name}");
            let parent = ty["parent"].as_str().unwrap();
            let mut props:Vec<_>=fields(pack,name).iter().map(|f|{
                let mut prop=json!({"name":f["name"],"type":schema(f["ty"].as_str().unwrap()),"required":f["required"],"metadata":{"extern":{"cli":f["cli"]}}});
                if f["readonly"]==true{prop["access"]=json!("readonly")}
                if f["name"]=="dependencies"{prop["type"]["on"]=json!(["target"])}
                prop
            }).collect();
            let mut derived = |field: &str, ty: &str| {
                props.push(
                    json!({"name":field,"type":schema(ty),"access":"computed","required":false}),
                )
            };
            if pack == "memory" {
                derived("current", "ref<Memory>");
                derived("supersedes", "set<ref<Memory>>");
                derived("isSuperseded", "bool");
                if name != "Memory" {
                    for f in ["requiredBy", "subrequirements"] {
                        derived(f, "set<ref<Constraint>>")
                    }
                }
            } else {
                for f in ["blockedBy", "blocks", "children", "dependents"] {
                    derived(f, "set<ref<Issue>>")
                }
                for f in ["ready", "isBlocked"] {
                    derived(f, "bool")
                }
                derived("blockedByCount", "integer");
                if name == "Epic" {
                    derived("totalChildren", "integer");
                    derived("closedChildren", "integer")
                }
                if name == "Epic" || name == "Milestone" {
                    derived("closeable", "bool")
                }
            }
            out.push(TypeDecl{
                address:Some(format!("sys/packages/{member_name}")),member_name,package_authority:Some(auth.clone()),
                body_schema:raw(&json!({"kind":"record","open":false,"properties":props})),
                refines:(parent!="Bead").then(||raw(&json!({"type":format!("{pack}/{parent}"),"authority":{"scope":"uri","id":auth.id.0.as_ref()}}))),
                is_abstract:ty["abstract"].as_bool(),
                metadata:Some(raw(&json!({"rc7":spec["selectors"]}))),
                about:None
            })
        }
    }
    out
}
pub fn operations(issues: bool) -> Vec<OperationDecl> {
    let mut out = vec![];
    for (pack, spec) in catalog().as_object().unwrap() {
        if pack == "issue" && !issues {
            continue;
        }
        for (name, op) in spec["operations"].as_object().unwrap() {
            if !issues && name == "forget" {
                continue;
            } // unversioned FS cannot return a tombstone revision
            let member_name = format!("{pack}/{name}");
            let parameters = op["args"]
                .as_array()
                .unwrap()
                .iter()
                .map(|p| ParameterDecl {
                    name: p["name"].as_str().unwrap().into(),
                    required: p["required"].as_bool(),
                    ty: raw(&schema(p["ty"].as_str().unwrap())),
                    metadata: Some(raw(&json!({"extern":{"cli":p["cli"]}}))),
                    ..Default::default()
                })
                .collect();
            let result = op["result"].as_str().unwrap();
            let result = result
                .strip_prefix("Result<")
                .and_then(|t| t.split_once(','))
                .map_or(result, |(ok, _)| ok);
            out.push(OperationDecl {
                address: Some(format!("sys/packages/{}", op["path"].as_str().unwrap())),
                member_name,
                parameters,
                package_authority: Some(authority(pack)),
                about: op["about"].as_str().map(String::from),
                safe: op["safe"].as_bool(),
                success: Some(raw(&schema(result))),
                response_format: Some(vec!["json".into()]),
                metadata: Some(raw(&json!({"extern":{"cli":op["cli"]}}))),
                ..Default::default()
            })
        }
    }
    out
}

fn kind(path: &str, issues: bool) -> Option<(&'static str, &'static str)> {
    let (pack, name) = path.split_once('/')?;
    let package = match pack {
        "issue" if issues => "issue",
        "memory" => "memory",
        _ => return None,
    };
    catalog()[package]["types"]
        .as_object()?
        .keys()
        .find(|k| k.as_str() == name || wire_path(k) == name)
        .map(|k| (package, k.as_str()))
}
fn value(rep: &Resource) -> Result<Value> {
    serde_json::from_slice(&rep.body.0).map_err(invalid)
}
fn now() -> String {
    time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap()
}
fn check(ty: &str, v: &Value) -> Result<()> {
    let valid = match ty {
        "bool" => v.is_boolean(),
        "integer" => v.is_i64() || v.is_u64(),
        "Filter" => v.is_array(),
        "any" => true,
        "Metadata" | "Dependency" => v.is_object(),
        "Timestamp" => v.as_str().is_some_and(|s| {
            time::OffsetDateTime::parse(s, &time::format_description::well_known::Rfc3339).is_ok()
        }),
        "MolType" => matches!(v.as_str(), Some("swarm" | "patrol" | "work")),
        "WorkType" => matches!(v.as_str(), Some("mutex" | "open_competition")),
        _ if ty.starts_with('[') => {
            for item in v.as_array().ok_or_else(|| invalid("expected array"))? {
                check(ty[1..ty.len() - 1].trim(), item)?;
            }
            true
        }
        "ResourceRef" | "BondRef" => v["id"].is_string(),
        _ if ty.starts_with("ref<") => v["id"].is_string(),
        _ if ty.starts_with("set<") => {
            let mut seen = BTreeSet::new();
            for item in v.as_array().ok_or_else(|| invalid("expected set"))? {
                check(&ty[4..ty.len() - 1], item)?;
                if !seen.insert(item.to_string()) {
                    return Err(invalid("duplicate set member"));
                }
            }
            true
        }
        _ => v.is_string(),
    };
    if valid {
        Ok(())
    } else {
        Err(invalid(format!("expected {ty}")))
    }
}

/// Run under the same lock as the Core edit. Never persist derived fields.
pub fn prepare(w: &mut Write, old: Option<&Resource>, issues: bool) -> Result<()> {
    let body = match w {
        Write::Create { body, .. } | Write::Put { body, .. } => body,
        _ => return Ok(()),
    };
    let Some((pack, name)) = kind(&body.r#type.0, issues) else {
        return Ok(());
    };
    let auth = authority(pack);
    if body.authority.as_ref().is_some_and(|a| a != &auth) {
        return Err(invalid("different package authority"));
    }
    body.authority = Some(auth);
    body.r#type = Kind(format!("{pack}/{}", wire_path(name)).into());
    if name == "Constraint" {
        return Err(invalid("abstract Constraint"));
    }
    let mut data: Value = serde_json::from_slice(&body.body.0).map_err(invalid)?;
    let obj = data
        .as_object_mut()
        .ok_or_else(|| invalid("expected body object"))?;
    let previous = old.map(value).transpose()?.unwrap_or_default();
    let props = fields(pack, name);
    for (k, v) in obj.iter() {
        let f = props
            .iter()
            .find(|f| f["name"] == *k)
            .ok_or_else(|| invalid(format!("unknown or computed field {k}")))?;
        if f["readonly"] == true && previous.get(k) != Some(v) {
            return Err(invalid(format!("read-only field {k}")));
        }
        check(f["ty"].as_str().unwrap(), v)?;
    }
    if pack == "issue" {
        obj.entry("priority").or_insert(json!(2));
        obj.entry("status").or_insert(json!("open"));
        obj.entry("dependencies").or_insert(json!([]));
        if obj["status"] == "closed" {
            obj.entry("closedAt").or_insert_with(|| json!(now()));
        } else if previous["status"] == "closed" {
            obj.remove("closedAt");
            obj.remove("closeReason");
        } else if obj.contains_key("closedAt") {
            return Err(invalid("closedAt requires closed status"));
        }
        if !obj["priority"].as_u64().is_some_and(|n| n <= 4) {
            return Err(invalid("priority must be 0..4"));
        }
    }
    for f in props {
        let k = f["name"].as_str().unwrap();
        if f["readonly"] == true && previous.get(k).is_some() && previous.get(k) != obj.get(k) {
            return Err(invalid(format!("read-only field {k}")));
        }
        if f["required"] == true && !obj.contains_key(k) && f["readonly"] != true {
            return Err(invalid(format!("missing {k}")));
        }
    }
    if data["title"] == ""
        || data["status"] == ""
        || (pack == "issue"
            && data["title"]
                .as_str()
                .is_some_and(|s| s.chars().count() > 255))
    {
        return Err(invalid("invalid title or status"));
    }
    body.body = raw(&data);
    Ok(())
}

pub struct Snapshot {
    rows: BTreeMap<String, Resource>,
    docs: Docs,
    computed: Docs,
    issues: bool,
}
impl Snapshot {
    pub fn new(rows: Vec<Resource>, issues: bool) -> Result<Self> {
        let mut all = BTreeMap::new();
        let mut docs = Docs::new();
        for r in rows {
            let id = r.id.id.0.to_string();
            if let Some((p, n)) = kind(&r.r#type.0, issues) {
                if r.authority.as_ref() == Some(&authority(p)) {
                    // A file may have been edited outside the service. Validate
                    // stored shapes before traversing or changing collections.
                    let content = value(&r)?;
                    if !content.is_object() {
                        return Err(invalid("invalid stored package body"));
                    }
                    for field in fields(p, n) {
                        let key = field["name"].as_str().unwrap();
                        if let Some(v) = content.get(key) {
                            check(field["ty"].as_str().unwrap(), v)?;
                        } else if field["required"] == true {
                            return Err(invalid(format!("missing stored {key}")));
                        }
                    }
                    docs.insert(
                        id.clone(),
                        json!({"id":id,"package":p,"name":n,"body":content}),
                    );
                }
            }
            all.insert(id, r);
        }
        let computed = graph::compute(&docs, &all)?;
        Ok(Self {
            rows: all,
            docs,
            computed,
            issues,
        })
    }
    pub fn decorate(&self, r: &mut Resource) {
        if let Some(c) = self.computed.get(r.id.id.0.as_ref()) {
            if self
                .rows
                .get(r.id.id.0.as_ref())
                .is_some_and(|old| old.id.rev == r.id.rev)
            {
                if let Ok(mut b) = value(r) {
                    if let Some(obj) = b.as_object_mut() {
                        obj.extend(c.as_object().unwrap().clone());
                        r.body = raw(&b);
                    }
                }
            }
        }
    }
}

pub struct Plan {
    pub writes: Vec<Write>,
    result: Answer,
}
enum Answer {
    Data(Value),
    Owner(String),
    Owners(Vec<String>),
    Forgotten,
}
impl Plan {
    fn read(data: Value) -> Self {
        Self {
            writes: vec![],
            result: Answer::Data(data),
        }
    }
    pub fn reply(
        self,
        state: &Snapshot,
        last: Option<&ResourceId>,
    ) -> Result<BdpResult<CallReply>> {
        let data = match self.result {
            Answer::Data(data) => data,
            Answer::Owners(ids) => Value::Array(
                ids.into_iter()
                    .map(|id| state.wire(&id))
                    .collect::<Result<_>>()?,
            ),
            Answer::Owner(id) => state.wire(&id)?,
            Answer::Forgotten => json!(last
                .and_then(|r| r.rev.as_ref())
                .ok_or_else(|| invalid("missing tombstone revision"))?
                .0
                .as_ref()),
        };
        Ok(BdpResult::ok(CallReply::bare(
            bdp_protocol::stdlib::success(&data),
        )))
    }
}

impl Snapshot {
    fn wire(&self, key: &str) -> Result<Value> {
        let mut r = self
            .rows
            .get(key)
            .ok_or_else(|| BdpError::NotFound(local(key)))?
            .clone();
        self.decorate(&mut r);
        r.id.scope = Scope::This;
        serde_json::to_value(WireRep::from_trait(&r)).map_err(invalid)
    }
    fn put(&self, key: &str, b: Value, meta: Option<Value>) -> Result<Option<Write>> {
        let r = &self.rows[key];
        if b == value(r)? && meta.is_none() {
            return Ok(None);
        }
        Ok(Some(Write::Put {
            target: local(key),
            guards: Guards::default(),
            body: CreateBody {
                r#type: r.r#type.clone(),
                authority: r.authority.clone(),
                body: raw(&b),
                metadata: meta.as_ref().map(raw).or_else(|| r.metadata.clone()),
            },
        }))
    }
    fn owner(&self, key: &str, b: Value) -> Result<Plan> {
        Ok(Plan {
            writes: self.put(key, b, None)?.into_iter().collect(),
            result: Answer::Owner(key.into()),
        })
    }
    /// The store checks revision and envelope guards. Body conditions on
    /// package resources need the same computed view as list. Keep the raw
    /// stored document as the edit base so an edit cannot persist that view.
    pub fn stored_guards(&self, target: &ResourceId, guards: &Guards) -> Guards {
        let mut stored = guards.clone();
        if self.computed.contains_key(target.id.0.as_ref()) {
            if let Some(filter) = &mut stored.precondition {
                filter.0.retain(|c| !body_condition(c));
                if filter.0.is_empty() {
                    stored.precondition = None;
                }
            }
        }
        stored
    }

    pub fn check_body(&self, target: &ResourceId, guards: &Guards) -> Result<()> {
        let key = target.id.0.as_ref();
        let Some(filter) = &guards.precondition else {
            return Ok(());
        };
        if !self.computed.contains_key(key) || !filter.0.iter().any(body_condition) {
            return Ok(());
        }
        let current = self.wire(key)?;
        for condition in filter.0.iter().filter(|c| body_condition(c)) {
            if !bdp_protocol::stdlib::cond::eval(&current, condition, &Default::default())
                .map_err(invalid)?
            {
                return Err(BdpError::PreconditionFailed {
                    id: target.clone(),
                    detail: "current body does not satisfy precondition".into(),
                });
            }
        }
        Ok(())
    }

    /// The planner carries the original guards into commit. Verify those
    /// under the same lock before handing the remaining checks to storage.
    pub fn validate_core_write(&self, write: &mut Write) -> Result<()> {
        if let Write::Put { target, guards, .. } | Write::Delete { target, guards } = write {
            self.check_body(target, guards)?;
            *guards = self.stored_guards(target, guards);
        }
        self.validate_write(write)
    }

    pub fn validate_write(&self, w: &Write) -> Result<()> {
        let mut next = self.rows.clone();
        let (key, b) = match w {
            Write::Put { target, body, .. } => (target.id.0.to_string(), Some(body)),
            Write::Create { requested, body } => (
                if let Some(RequestedId::Exact(id)) = requested {
                    id.0.to_string()
                } else {
                    uuid::Uuid::new_v4().to_string()
                },
                Some(body),
            ),
            Write::Delete { target, .. } => (target.id.0.to_string(), None),
            _ => return Err(invalid("unsupported common write")),
        };
        if let Some(b) = b {
            next.insert(
                key.clone(),
                Rep {
                    id: local(&key),
                    r#type: b.r#type.clone(),
                    authority: b.authority.clone(),
                    body: b.body.clone(),
                    metadata: b.metadata.clone(),
                    retired: None,
                    created_at: None,
                    provenance: None,
                    storage_class: Some(StorageClass::Durable),
                },
            );
        } else {
            next.remove(&key);
        }
        Self::new(next.into_values().collect(), self.issues)?;
        Ok(())
    }
}

fn body_condition(c: &ListCondition) -> bool {
    c.field()
        .is_some_and(|path| path.0.first().is_some_and(|root| root == "body"))
}

/// Only predicates on stored fields are safe to push below decoration.
/// A body condition can also compare the entire body, including derived fields.
pub fn split_filter(filter: &Filter, common: bool) -> (Filter, Filter) {
    let (body, stored) = filter
        .0
        .iter()
        .cloned()
        .partition(|c| common && body_condition(c));
    (Filter(stored), Filter(body))
}

pub fn decorate_page(snapshot: &Snapshot, rows: &mut Vec<Resource>, body: &Filter) -> Result<()> {
    let mut kept = 0;
    for i in 0..rows.len() {
        snapshot.decorate(&mut rows[i]);
        if !body.0.is_empty() {
            let doc = serde_json::to_value(WireRep::from_trait(&rows[i])).map_err(invalid)?;
            if !bdp_protocol::stdlib::cond::matches(&doc, body, &Default::default())
                .map_err(invalid)?
            {
                continue;
            }
        }
        rows.swap(i, kept);
        kept += 1;
    }
    rows.truncate(kept);
    Ok(())
}
