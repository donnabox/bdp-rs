//! The operations, each over Core primitives. Results are JSON in the wire shapes asdesired
//! declares (`ShowResult`, `ResourcePage`, `ResourceCount`, `rep<any>`, `[ UpdateOutcome ]`,
//! `[ DeleteOutcome ]`).

use std::cmp::Ordering;

use bdp_primitives as p;
use bdp_primitives::BdpScope;
use serde_json::{json, Map, Value};

use super::args;
use super::cond::{json_cmp, lookup};
use super::query::{self, QueryExpr};
use super::select::{self as selector, Selector};
use super::Fault;
use crate::wire::{WireCreateBody, WireRep, WireResourceId};

/// The window `list` pages the scope's own `list` in.
const PAGE: u32 = 500;

pub struct Ctx<'a, S: BdpScope> {
    pub scope: &'a S,
    pub base: &'a str,
    pub intrinsics: Option<&'a [Value]>,
}

/// A `ref<any>` argument: a bare id string, or a `ResourceRef` object.
fn rid(v: &Value, param: &str) -> Result<p::ResourceId, Fault> {
    let (id, rev) = match v {
        Value::String(s) => (s.clone(), None),
        Value::Object(o) => (
            o.get("id").and_then(Value::as_str).ok_or_else(|| Fault::param(param, "a ref has no `id`"))?.to_string(),
            o.get("rev").and_then(Value::as_str).map(str::to_string),
        ),
        other => return Err(Fault::param(param, format!("a ref is an id or a ResourceRef, not {other}"))),
    };
    if id.is_empty() {
        return Err(Fault::param(param, "an empty id"));
    }
    Ok(p::ResourceId { scope: p::Scope::This, id: p::Id(id.into()), rev: rev.map(|r| p::Rev(r.into())) })
}

fn unpinned(r: &p::ResourceId) -> p::ResourceId {
    p::ResourceId { rev: None, ..r.clone() }
}

/// The problem body a per-ref outcome carries for a fault.
fn problem(e: &p::BdpError) -> Value {
    let (_, prob) = crate::wire::WireProblem::from_error(e);
    serde_json::to_value(prob).unwrap_or(Value::Null)
}

/// A primitive the scope does not offer, as the whole call's fault.
fn missing_primitive(op: &str) -> Fault {
    Fault::unprocessable(format!("this scope does not offer `{op}`, which this stdlib operation needs"))
}

impl<S: BdpScope> Ctx<'_, S> {
    /// `select`, checked against the scope: an `expand` name it cannot expand faults `400`.
    fn selector(&self, select: &Option<Value>) -> Result<Option<Selector>, Fault> {
        let Some(sel) = Selector::parse(select)? else { return Ok(None) };
        if !sel.expand.is_empty() {
            let schemas: Vec<Value> = self
                .scope
                .types()
                .iter()
                .map(|t| serde_json::from_slice(&t.body_schema.0).unwrap_or(Value::Null))
                .collect();
            let known = selector::expandable(&schemas);
            if let Some(bad) = sel.expand.iter().find(|n| !known.contains(n)) {
                return Err(Fault::param("select", format!("`{bad}` is no reference this scope can expand")));
            }
        }
        Ok(Some(sel))
    }

    /// Each resource projected by `sel`, its expanded references inlined first.
    async fn project(&self, docs: Vec<Value>, sel: &Option<Selector>) -> Result<Vec<Value>, Fault> {
        let Some(sel) = sel else { return Ok(docs) };
        let mut out = Vec::with_capacity(docs.len());
        for mut d in docs {
            for name in &sel.expand {
                let slot = if matches!(name.as_str(), "authority" | "source" | "target") {
                    d.get_mut(name)
                } else {
                    d.get_mut("body").and_then(|b| b.get_mut(name))
                };
                if let Some(slot) = slot {
                    let refs: Vec<&mut Value> = match slot {
                        Value::Array(a) => a.iter_mut().collect(),
                        one => vec![one],
                    };
                    for r in refs {
                        if let Ok(id) = rid(r, "select") {
                            if let Read::Found(rep) = self.read(&id).await? {
                                *r = self.wire(&rep);
                            }
                        }
                    }
                }
            }
            out.push(sel.project(&d));
        }
        Ok(out)
    }

    fn wire(&self, rep: &p::Resource) -> Value {
        serde_json::to_value(WireRep::from_trait(rep).served_from(self.base)).expect("a representation serializes")
    }

    /// Read binding-owned beads using the same representations as Core GET.
    /// Only ordinary stored resources fall through to the backing scope.
    fn intrinsic(
        &self,
        catalog: &mut Option<crate::reflect::Catalog>,
        r: &p::ResourceId,
    ) -> Result<Option<Value>, p::BdpError> {
        use crate::server::Server;
        let mut rep = match r.id.0.trim_start_matches('/') {
            crate::wire::CAPABILITIES_ID => Server::capabilities_rep(self.scope),
            _ => {
                let members = catalog.get_or_insert_with(|| crate::reflect::Catalog::of(self.scope));
                return members.lookup(r).map(|m| m.cloned());
            }
        };
        if r.rev.is_some() {
            return Err(p::BdpError::InvalidParameter {
                param: "revision".into(),
                detail: "an intrinsic resource keeps no revisions; read it unpinned".into(),
            });
        }
        crate::server::stamp_intrinsic(&mut rep);
        Ok(Some(rep))
    }

    /// `get`, with absence and retirement as values rather than faults.
    async fn read(&self, r: &p::ResourceId) -> Result<Read, Fault> {
        match self.scope.get(r, None).await {
            Ok(res) if res.not_implemented => Err(missing_primitive("get")),
            Ok(res) => Ok(res.value.map_or(Read::Missing, |rep| Read::Found(Box::new(rep)))),
            Err(p::BdpError::NotFound(_)) => Ok(Read::Missing),
            Err(p::BdpError::Erased { .. }) => Ok(Read::Retired),
            Err(e) => Err(Fault::from(e)),
        }
    }

    /// Every resource the scope lists, the `pushdown` filter applied by the scope, in its order.
    async fn scan(&self, pushdown: &p::Filter) -> Result<Vec<Value>, Fault> {
        let mut out = Vec::new();
        let mut after: Option<p::Cursor> = None;
        let mut filter = pushdown.clone();
        loop {
            let page = p::Page { after: after.clone(), from: None, limit: Some(PAGE) };
            let res = match self.scope.list(&filter, None, page).await {
                Ok(res) => res,
                // A scope that cannot evaluate part of the pushed-down filter is asked for
                // everything; the whole expression is evaluated here anyway.
                Err(p::BdpError::InvalidParameter { .. }) if !filter.0.is_empty() && out.is_empty() && after.is_none() => {
                    filter = p::Filter::default();
                    continue;
                }
                Err(e) => return Err(Fault::from(e)),
            };
            if res.not_implemented {
                return Err(missing_primitive("list"));
            }
            out.extend(res.value.unwrap_or_default().iter().map(|r| self.wire(r)));
            match res.protocol.cursor {
                Some(c) if after.as_ref().map(|a| a.0.as_ref()) != Some(c.0.as_ref()) => after = Some(c),
                _ => break,
            }
        }
        Ok(out)
    }

    /// The resources `where` selects.
    pub(super) async fn select_where(&self, where_: &Option<Value>) -> Result<Vec<Value>, Fault> {
        let expr = match where_ {
            None | Some(Value::Null) => None,
            Some(v) => Some(QueryExpr::parse(v, "where")?),
        };
        let pushdown = expr.as_ref().map(QueryExpr::pushdown).unwrap_or_default();
        let types = super::cond::Hierarchy::of(&self.scope.types())
            .with_catalog(self.intrinsics.unwrap_or_default());
        let mut docs = self.scan(&pushdown).await?;
        if let Some(intrinsics) = self.intrinsics {
            // Match Protocol list ownership of sys/ and evaluate the complete
            // predicate on both sources before ordering, limits or projection.
            docs.retain(|row| !row["id"]["id"].as_str().is_some_and(|id| id.starts_with("sys/")));
            docs.extend_from_slice(intrinsics);
            docs.sort_by(|a,b| a["id"]["id"].as_str().cmp(&b["id"]["id"].as_str()));
            docs.dedup_by(|a,b| a["id"]["id"] == b["id"]["id"]);
        }
        if let Some(e) = &expr {
            let mut kept = Vec::with_capacity(docs.len());
            for d in docs {
                if e.eval(&d, &types)? {
                    kept.push(d);
                }
            }
            docs = kept;
        }
        Ok(docs)
    }

    pub async fn show(&self, a: args::Show, mut catalog:Option<crate::reflect::Catalog>) -> Result<Value, Fault> {
        let sel = self.selector(&a.select)?;
        // `current` is issue meaning (asdesired, Still open item 7): only a scope that hosts the
        // issue package answers it, and this binding hosts none.
        if a.current == Some(true) {
            return Err(Fault::param("current", "`current` needs the issue package"));
        }
        let mut found = Vec::new();
        let mut missing = Vec::new();

        for given in a.refs.unwrap_or_default() {
            let mut r = rid(&given, "refs")?;
            if let Some(rev) = &a.as_of {
                r.rev = Some(p::Rev(rev.as_str().into()));
            }
            let doc = match self.intrinsic(&mut catalog, &r) {
                Ok(Some(rep)) => rep,
                Err(p::BdpError::NotFound(_)) => {
                    missing.push(json!({ "ref": given }));
                    continue;
                }
                Err(e) => return Err(e.into()),
                Ok(None) => match self.read(&r).await? {
                    Read::Found(rep) => self.wire(&rep),
                    Read::Missing => {
                        missing.push(json!({ "ref": given }));
                        continue;
                    }
                    Read::Retired => {
                        missing.push(json!({ "ref": given, "retired": true }));
                        continue;
                    }
                },
            };
            let resource = self.project(vec![doc], &sel).await?.remove(0);
            found.push(json!({ "ref": given, "resource": resource }));
        }
        Ok(json!({ "found": found, "missing": missing }))
    }

    pub async fn list(&self, a: args::List) -> Result<Value, Fault> {
        let sel = self.selector(&a.select)?;
        let limit = limit(a.limit)?;
        let mut docs = self.select_where(&a.where_).await?;
        sort(&mut docs, a.sort.as_deref().unwrap_or_default())?;
        if let Some(n) = limit { docs.truncate(n as usize); }
        Ok(Value::Array(self.project(docs, &sel).await?))
    }

    /// `groupBy` (interim, asdesired at bdp 990b1722): the key is the JSON value at the path, an
    /// array being one key; resources with none share one keyless group; groups by count
    /// descending, then key in JSON order; `total` counts every match.
    pub async fn count(&self, a: args::Count) -> Result<Value, Fault> {
        let docs = self.select_where(&a.where_).await?;
        let total = docs.len();
        let Some(path) = a.group_by else { return Ok(json!({ "total": total })) };
        let path = p::FieldPath(path);
        let mut groups: Vec<(Option<Value>, usize)> = Vec::new();
        for d in &docs {
            let key = lookup(d, &path).cloned();
            match groups.iter_mut().find(|(k, _)| *k == key) {
                Some((_, n)) => *n += 1,
                None => groups.push((key, 1)),
            }
        }
        groups.sort_by(|(ka, na), (kb, nb)| nb.cmp(na).then_with(|| json_order(ka.as_ref(), kb.as_ref())));
        let groups: Vec<Value> = groups
            .into_iter()
            .map(|(k, n)| match k {
                Some(k) => json!({ "key": k, "count": n }),
                None => json!({ "count": n }),
            })
            .collect();
        Ok(json!({ "total": total, "groups": groups }))
    }

    /// Core's `create`, the same parameters. No type registers its own create on this binding yet
    /// (asdesired "Type-owned writes"), so every type takes the generic write.
    pub async fn create(&self, a: args::Create) -> Result<Value, Fault> {
        let mut wb = Map::new();
        wb.insert("type".into(), Value::String(a.type_.clone()));
        wb.insert("body".into(), a.body.unwrap_or_else(|| json!({})));
        if let Some(v) = a.authority.filter(|v| !v.is_null()) {
            wb.insert("authority".into(), match v {
                Value::String(s) => json!({ "id": s }),
                other => other,
            });
        }
        if let Some(v) = a.metadata.filter(|v| !v.is_null()) {
            wb.insert("metadata".into(), v);
        }
        let wire: WireCreateBody = serde_json::from_value(Value::Object(wb)).map_err(|e| Fault::param("body", e.to_string()))?;
        let requested = match a.requested_id.filter(|v| !v.is_null()) {
            None => None,
            Some(v) => {
                let kind = v.get("kind").and_then(Value::as_str);
                let value = v.get("value").and_then(Value::as_str).ok_or_else(|| Fault::param("requestedId", "`value` is a string"))?;
                // The reserved roots are the binding's, as on Core `create`.
                if matches!(value.split('/').next(), Some("sys" | "bdp")) {
                    return Err(Fault::param("requestedId", format!("`{value}` is under a reserved root")));
                }
                Some(match kind {
                    Some("exact") => p::RequestedId::Exact(p::Id(value.into())),
                    Some("prefix") => p::RequestedId::Prefix(value.into()),
                    other => return Err(Fault::param("requestedId", format!("`kind` is \"exact\" or \"prefix\", not {other:?}"))),
                })
            }
        };
        let res = self.scope.create(requested, wire.into_trait()).await?;
        if res.not_implemented {
            return Err(missing_primitive("create"));
        }
        let id = res.value.ok_or_else(|| Fault::unprocessable("create answered no id"))?;
        match self.read(&unpinned(&id)).await? {
            Read::Found(rep) => Ok(self.wire(&rep)),
            _ => Err(Fault::unprocessable("the created resource does not read back")),
        }
    }

    /// One `UpdateOutcome` per ref, best-effort: `set` merges into the body, `unset` removes
    /// root-addressed paths, as one Core `patch` per ref.
    pub async fn update(&self, a: args::Update) -> Result<Value, Fault> {
        if a.if_revision.is_some() && a.refs.len() != 1 {
            return Err(Fault::param("ifRevision", "only with a single ref"));
        }
        let set = match a.set {
            None | Some(Value::Null) => Map::new(),
            Some(Value::Object(m)) => m,
            Some(other) => return Err(Fault::param("set", format!("an object, not {other}"))),
        };
        let unset = a.unset.unwrap_or_default();
        for path in &unset {
            if path.first().map(String::as_str) != Some("body") && path.first().map(String::as_str) != Some("metadata") {
                return Err(Fault::param("unset", format!("{path:?}: only `body` and `metadata` members can be removed")));
            }
        }
        let precondition = a.precondition.as_ref().filter(|v| !v.is_null()).map(|v| query::filter(v, "precondition")).transpose()?;
        let mut out = Vec::new();
        for given in &a.refs {
            let r = unpinned(&rid(given, "refs")?);
            let current = match self.read(&r).await? {
                Read::Found(rep) => self.wire(&rep),
                Read::Missing => {
                    out.push(json!({ "ref": given, "status": "not-found" }));
                    continue;
                }
                Read::Retired => {
                    out.push(json!({ "ref": given, "status": "not-found", "reason": "retired" }));
                    continue;
                }
            };
            let mut ops = Vec::new();
            for (k, v) in &set {
                ops.push(json!({ "op": "add", "path": format!("/body/{}", pointer(k)), "value": v }));
            }
            for path in &unset {
                if lookup(&current, &p::FieldPath(path.clone())).is_some() {
                    let ptr: Vec<String> = path.iter().map(|s| pointer(s)).collect();
                    ops.push(json!({ "op": "remove", "path": format!("/{}", ptr.join("/")) }));
                }
            }
            let guards = p::Guards {
                if_revision: a.if_revision.as_ref().map(|r| p::Rev(r.as_str().into())),
                precondition: precondition.clone(),
                ..Default::default()
            };
            let patch = p::JsonPatch(p::RawJson(bytes::Bytes::from(serde_json::to_vec(&ops).expect("JSON"))));
            let outcome = match self.scope.patch(r.clone(), patch, guards).await {
                Ok(res) if res.not_implemented => return Err(missing_primitive("patch")),
                Ok(_) => match self.read(&r).await? {
                    Read::Found(rep) => {
                        let rep = self.wire(&rep);
                        let mut o = json!({ "ref": given, "status": "updated", "resource": rep });
                        if let Some(rev) = o["resource"]["id"]["rev"].as_str().map(str::to_string) {
                            o["rev"] = json!(rev);
                        }
                        o
                    }
                    _ => json!({ "ref": given, "status": "not-found" }),
                },
                Err(p::BdpError::RevisionMismatch { .. }) => json!({ "ref": given, "status": "blocked", "reason": "revision-mismatch" }),
                Err(p::BdpError::PreconditionFailed { .. }) => json!({ "ref": given, "status": "blocked", "reason": "precondition-failed" }),
                Err(p::BdpError::NotFound(_)) => json!({ "ref": given, "status": "not-found" }),
                Err(p::BdpError::Erased { .. }) => json!({ "ref": given, "status": "not-found", "reason": "retired" }),
                Err(e) => json!({ "ref": given, "status": "failed", "problem": problem(&e) }),
            };
            out.push(outcome);
        }
        Ok(Value::Array(out))
    }

    /// Core's `delete` over several refs, one `DeleteOutcome` each, best-effort.
    ///
    /// `cascade`: this binding knows no relationship that makes one resource block another's
    /// delete (the dependency pass has not settled which are generic), so there are never
    /// dependents to retire and `retired` is the target alone.
    pub async fn delete(&self, a: args::Delete) -> Result<Value, Fault> {
        if a.cascade == Some(true) { return Err(Fault::param("cascade", "not offered by this scope")); }
        if a.if_revision.is_some() && a.refs.len() != 1 {
            return Err(Fault::param("ifRevision", "only with a single ref"));
        }
        let precondition = a.precondition.as_ref().filter(|v| !v.is_null()).map(|v| query::filter(v, "precondition")).transpose()?;
        let dry = a.dry_run.unwrap_or(false);
        let mut out = Vec::new();
        for given in &a.refs {
            let r = rid(given, "refs")?;
            if r.rev.is_some() {
                return Err(Fault::param("refs", "a delete target is unpinned"));
            }
            let current = match self.read(&r).await? {
                Read::Found(rep) => self.wire(&rep),
                Read::Missing => {
                    out.push(json!({ "ref": given, "status": "not-found" }));
                    continue;
                }
                Read::Retired => {
                    out.push(json!({ "ref": given, "status": "not-found", "reason": "retired" }));
                    continue;
                }
            };
            if dry && self.scope.primary_resource_type().is_some() {
                let guards=p::Guards{if_revision:a.if_revision.as_deref().map(|s|p::Rev(s.into())),precondition:precondition.clone(),..Default::default()};
                let result=self.scope.core_write(Some(&r),true,false,&guards,|_|Ok(p::Write::Delete{target:r.clone(),guards:guards.clone()})).await;
                out.push(match result {
                    Ok(_) => json!({"ref":given,"status":"would-delete","retired":[current["id"]]}),
                    Err(e) => json!({"ref":given,"status":"blocked","reason":problem(&e)["code"]}),
                });
                continue;
            }
            if dry {
                let rev_ok = a.if_revision.as_deref().is_none_or(|want| current["id"]["rev"].as_str() == Some(want));
                let pre_ok = match &precondition {
                    Some(f) => super::cond::matches(&current, f, &super::cond::Hierarchy::of(&self.scope.types())).map_err(Fault::unprocessable)?,
                    None => true,
                };
                out.push(match (rev_ok, pre_ok) {
                    (false, _) => json!({ "ref": given, "status": "blocked", "reason": "revision-mismatch" }),
                    (_, false) => json!({ "ref": given, "status": "blocked", "reason": "precondition-failed" }),
                    _ => json!({ "ref": given, "status": "would-delete", "retired": [current["id"]] }),
                });
                continue;
            }
            let guards = p::Guards {
                if_revision: a.if_revision.as_ref().map(|r| p::Rev(r.as_str().into())),
                precondition: precondition.clone(),
                ..Default::default()
            };
            out.push(match self.scope.delete(r.clone(), guards).await {
                Ok(res) if res.not_implemented => return Err(missing_primitive("delete")),
                Ok(res) => {
                    let mut o = json!({ "ref": given, "status": "deleted", "retired": [WireResourceId::from_trait(&unpinned(&r))] });
                    if let Some(rev) = res.value.and_then(|id| id.rev).or(res.protocol.rev) {
                        o["rev"] = json!(rev.0.as_ref());
                    }
                    o
                }
                Err(p::BdpError::RevisionMismatch { .. }) => json!({ "ref": given, "status": "blocked", "reason": "revision-mismatch" }),
                Err(p::BdpError::PreconditionFailed { .. }) => json!({ "ref": given, "status": "blocked", "reason": "precondition-failed" }),
                Err(p::BdpError::NotFound(_)) => json!({ "ref": given, "status": "not-found" }),
                Err(p::BdpError::Erased { .. }) => json!({ "ref": given, "status": "not-found", "reason": "retired" }),
                Err(e) => json!({ "ref": given, "status": "failed", "problem": problem(&e) }),
            });
        }
        Ok(Value::Array(out))
    }

    /// Core's `revisions`, as a `ResourcePage`.
    pub async fn versions(&self, a: args::Versions) -> Result<Value, Fault> {
        let r = unpinned(&rid(&a.ref_, "ref")?);
        let mut items = Vec::new();
        let mut after: Option<p::Cursor> = None;
        loop {
            let page = p::Page { after: after.clone(), from: None, limit: Some(PAGE) };
            let res = self.scope.revisions(&r, None, page).await?;
            if res.not_implemented {
                return Err(missing_primitive("revisions"));
            }
            items.extend(res.value.unwrap_or_default().iter().map(|rep| self.wire(rep)));
            match res.protocol.cursor {
                Some(c) if after.as_ref().map(|a| a.0.as_ref()) != Some(c.0.as_ref()) => after = Some(c),
                _ => break,
            }
        }
        Ok(Value::Array(items))
    }
}

fn limit(n: Option<i64>) -> Result<Option<u32>, Fault> {
    match n {
        None => Ok(None),
        Some(n) if n < 0 => Err(Fault::param("limit", "a negative limit")),
        Some(n) => Ok(Some(u32::try_from(n).unwrap_or(u32::MAX))),
    }
}

enum Read {
    Found(Box<p::Resource>),
    Missing,
    Retired,
}

/// A JSON Pointer reference token (RFC 6901).
fn pointer(s: &str) -> String {
    s.replace('~', "~0").replace('/', "~1")
}

/// Values in JSON order: absent first, then by kind (null, bool, number, string, array, object),
/// then within a kind as `json_cmp` orders it, else by text.
fn json_order(a: Option<&Value>, b: Option<&Value>) -> Ordering {
    fn rank(v: &Value) -> u8 {
        match v {
            Value::Null => 0,
            Value::Bool(_) => 1,
            Value::Number(_) => 2,
            Value::String(_) => 3,
            Value::Array(_) => 4,
            Value::Object(_) => 5,
        }
    }
    match (a, b) {
        (None, None) => Ordering::Equal,
        (None, _) => Ordering::Less,
        (_, None) => Ordering::Greater,
        (Some(x), Some(y)) => rank(x)
            .cmp(&rank(y))
            .then_with(|| json_cmp(x, y).unwrap_or_else(|| x.to_string().cmp(&y.to_string()))),
    }
}

/// Sort by each key in turn, a resource with no value at a key after those with one.
fn sort(docs: &mut [Value], keys: &[args::SortKey]) -> Result<(), Fault> {
    for k in keys {
        if !matches!(k.direction.as_deref(), None | Some("asc") | Some("desc")) {
            return Err(Fault::param("sort", format!("direction is \"asc\" or \"desc\", not {:?}", k.direction)));
        }
    }
    docs.sort_by(|a, b| {
        for k in keys {
            let path = p::FieldPath(k.field.clone());
            let (x, y) = (lookup(a, &path), lookup(b, &path));
            let ord = match (x, y) {
                (None, None) => Ordering::Equal,
                (None, _) => Ordering::Greater,
                (_, None) => Ordering::Less,
                (Some(_), Some(_)) => {
                    let o = json_order(x, y);
                    if k.direction.as_deref() == Some("desc") { o.reverse() } else { o }
                }
            };
            if ord != Ordering::Equal {
                return ord;
            }
        }
        Ordering::Equal
    });
    Ok(())
}
