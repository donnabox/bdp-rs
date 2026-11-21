//! The Issue PACK — the `call` operations (claim/close/ready/dep-add …) over the generic data
//! primitives of an `InMemScope`. Behaviour the generic CRUD verbs do NOT carry lives here (§2.B/
//! §2.C of issue.lumen); each op reads/writes beads through the scope and returns a `rep<Issue>`
//! (or `rep<Dependency>` / a `Rev`), wrapped by the caller into a `Reply.outcome`.
//!
//! Semantic choices are PROPOSALS pending Lydia's rulings (see WIRE-CONTRACT.md ⚑Q8/Q9):
//!   - closed  ⇔  `body.closedAt` is set (a lifecycle field), independent of the free `status`.
//!   - a claim is a lease stored under `metadata._lease = { holder, expiresAt, node }`; the actor
//!     is taken from the request provenance (⚑Q9), default `"anon"`.
//!   - `isBlocked` ⇔ an OPEN HardBlocking Dependency (source = this issue) targets an UNCLOSED
//!     issue. `blockedByCount` = how many.

use std::sync::Arc;

use bytes::Bytes;
use serde_json::json;
use serde_json::value::RawValue;

use bdp_inmem::InMemScope;
use bdp_primitives as p;
use bdp_primitives::BdpScope;

use crate::wire::{WireOutcome, WireReply, WireRep, WireRequest};

const LEASE_SECS: i64 = 15 * 60; // 15-minute play lease
const HARD_BLOCKING_PREFIX: &str = "dependency/ready-affecting/hard-blocking";

/// The intrinsic pack operations this backend serves, addressed by path (⚑Q3). Published in
/// discovery so a client can enumerate the `call`-able surface without a stored Operation bead.
pub const OPERATIONS: &[&str] = &[
    "issue/claim", "issue/unclaim", "issue/heartbeat", "issue/close", "issue/reopen",
    "issue/comment", "issue/ready", "issue/blocked",
    "issue/dep/add", "issue/dep/remove", "issue/dep/edges",
    "issue/stats", "issue/reclaim",
];

/// Read-only Issue body members — `computed` (derived, revision-transparent) + `serviceManaged`
/// (service-stored, not client-settable). Per Lydia's F5 ruling these are IGNORED on write
/// (create/put/patch), never faulted — so a get→put round-trip of a materialized body is safe.
pub const READONLY_BODY_MEMBERS: &[&str] = &[
    // computed (derived)
    "isBlocked", "blockedByCount", "labels", "comments", "dependencies",
    "totalChildren", "closedChildren", "closeable",
    // serviceManaged (service-stored; F4 reclassification)
    "createdBy", "closedBySession", "arrivalSeq",
    "leaseExpiresAt", "heartbeatAt", "leaseGrantedNode",
    "compactionLevel", "compactedAt",
];

/// Drop read-only members from an incoming body object in place (F5: ignore, don't fault).
pub fn strip_readonly_body(body: &mut serde_json::Value) {
    if let Some(map) = body.as_object_mut() {
        for k in READONLY_BODY_MEMBERS {
            map.remove(*k);
        }
    }
}

/// Does a JSON-Patch path target a read-only `/body/<member>`? (Such an op is dropped on patch.)
pub fn is_readonly_body_path(path: &str) -> bool {
    path.strip_prefix("/body/")
        .and_then(|rest| rest.split('/').next())
        .map(|member| READONLY_BODY_MEMBERS.contains(&member))
        .unwrap_or(false)
}

/// A pre-dispatch failure (unresolvable op / malformed request): faults as a bare Problem with NO
/// Outcome (the operation never ran). Carries an HTTP status + RFC 9457 code.
pub struct PreDispatch {
    pub status: u16,
    pub code: &'static str,
    pub detail: String,
}

impl PreDispatch {
    fn new(status: u16, code: &'static str, detail: impl Into<String>) -> Self {
        Self { status, code, detail: detail.into() }
    }
    pub fn problem_json(&self) -> Vec<u8> {
        serde_json::to_vec(&json!({
            "type": format!("https://bdp.dev/problems/{}", self.code),
            "title": self.detail,
            "status": self.status,
            "code": self.code,
            "retry": "never",
            "detail": self.detail,
        })).unwrap()
    }
}

/// The settled outcome of a dispatched call, plus the HTTP status its arm maps to.
pub struct Dispatched {
    pub status: u16,
    pub reply: WireReply,
}

/// Dispatch an issue operation by its well-known pack path (⚑Q3: intrinsic ops are addressed by
/// path, not a stored Operation bead). `Err(PreDispatch)` = the call could not run.
pub async fn dispatch(scope: &InMemScope, op_path: &str, req: &WireRequest)
    -> Result<Dispatched, PreDispatch>
{
    let actor = actor_of(req);
    let outcome = match op_path {
        "issue/claim"     => claim_issue(scope, req, &actor).await?,
        "issue/unclaim"   => release_issue(scope, req, &actor).await?,
        "issue/heartbeat" => heartbeat_issue(scope, req, &actor).await?,
        "issue/close"     => close_issue(scope, req, &actor).await?,
        "issue/reopen"    => reopen_issue(scope, req).await?,
        "issue/comment"   => add_comment(scope, req, &actor).await?,
        "issue/ready"     => list_ready_work(scope, req).await?,
        "issue/blocked"   => list_blocked(scope, req).await?,
        "issue/dep/add"   => add_dependency(scope, req, &actor).await?,
        "issue/dep/remove"=> remove_dependency(scope, req).await?,
        "issue/dep/edges" => list_dependencies(scope, req).await?,
        "issue/stats"     => get_stats(scope).await?,
        "issue/reclaim"   => reclaim_issues(scope).await?,
        other => return Err(PreDispatch::new(404, "operation-not-found",
            format!("unknown operation '{other}'"))),
    };
    let status = match &outcome {
        WireOutcome::Success { .. } => 200,
        WireOutcome::Failure { .. } => 409, // declared failure
        WireOutcome::Fault { .. } => 422,
        WireOutcome::Canceled { .. } => 200,
    };
    Ok(Dispatched {
        status,
        reply: WireReply {
            outcome,
            cause: req.caused_by.clone().unwrap_or_else(new_token),
            call_id: new_token(),
            transaction: None,
        },
    })
}

// ---- operations -----------------------------------------------------------------

async fn claim_issue(scope: &InMemScope, req: &WireRequest, actor: &str) -> Result<WireOutcome, PreDispatch> {
    let id = ref_arg(req, "issue")?;
    let issue = load_issue(scope, &id).await?;
    if is_closed(&issue) {
        return Ok(fail("closed"));
    }
    if let Some(lease) = live_lease(&issue) {
        if lease != actor {
            return Ok(fail("already-claimed"));
        }
    }
    let patch = json!([
        { "op": "add", "path": "/metadata/_lease", "value": { "holder": actor, "expiresAt": now_plus(LEASE_SECS), "node": "inmem" } },
        { "op": "add", "path": "/body/status", "value": "in_progress" },
        { "op": "add", "path": "/body/startedAt", "value": now() },
    ]);
    apply_patch_rep(scope, &id, &patch).await
}

async fn release_issue(scope: &InMemScope, req: &WireRequest, actor: &str) -> Result<WireOutcome, PreDispatch> {
    let id = ref_arg(req, "issue")?;
    let issue = load_issue(scope, &id).await?;
    match lease_holder(&issue) {
        None => Ok(fail("not-claimed")),
        Some(h) if h != actor => Ok(fail("not-owner")),
        Some(_) => {
            let patch = json!([
                { "op": "remove", "path": "/metadata/_lease" },
                { "op": "add", "path": "/body/status", "value": "open" },
            ]);
            apply_patch_rep(scope, &id, &patch).await
        }
    }
}

async fn heartbeat_issue(scope: &InMemScope, req: &WireRequest, actor: &str) -> Result<WireOutcome, PreDispatch> {
    let id = ref_arg(req, "issue")?;
    let issue = load_issue(scope, &id).await?;
    match lease_holder(&issue) {
        None => Ok(fail("not-claimed")),
        Some(h) if h != actor => Ok(fail("not-owner")),
        Some(_) if live_lease(&issue).is_none() => Ok(fail("lease-expired")),
        Some(_) => {
            let patch = json!([
                { "op": "add", "path": "/metadata/_lease/expiresAt", "value": now_plus(LEASE_SECS) },
            ]);
            apply_patch_rep(scope, &id, &patch).await
        }
    }
}

async fn close_issue(scope: &InMemScope, req: &WireRequest, _actor: &str) -> Result<WireOutcome, PreDispatch> {
    let id = ref_arg(req, "issue")?;
    let issue = load_issue(scope, &id).await?;
    if is_closed(&issue) {
        return Ok(fail("already-closed"));
    }
    let reason = req.arg_str("closeReason").unwrap_or_default();
    let mut ops = vec![
        json!({ "op": "add", "path": "/body/closedAt", "value": now() }),
        json!({ "op": "add", "path": "/body/status", "value": "closed" }),
    ];
    if !reason.is_empty() {
        ops.push(json!({ "op": "add", "path": "/body/closeReason", "value": reason }));
    }
    // drop any live lease on close (best-effort: only if present)
    if lease_holder(&issue).is_some() {
        ops.push(json!({ "op": "remove", "path": "/metadata/_lease" }));
    }
    apply_patch_rep(scope, &id, &serde_json::Value::Array(ops)).await
}

async fn reopen_issue(scope: &InMemScope, req: &WireRequest) -> Result<WireOutcome, PreDispatch> {
    let id = ref_arg(req, "issue")?;
    let issue = load_issue(scope, &id).await?;
    if !is_closed(&issue) {
        return Ok(fail("not-closed"));
    }
    let mut ops = vec![
        json!({ "op": "remove", "path": "/body/closedAt" }),
        json!({ "op": "add", "path": "/body/status", "value": "open" }),
    ];
    if issue.get("body").and_then(|b| b.get("closeReason")).is_some() {
        ops.push(json!({ "op": "remove", "path": "/body/closeReason" }));
    }
    apply_patch_rep(scope, &id, &serde_json::Value::Array(ops)).await
}

async fn add_comment(scope: &InMemScope, req: &WireRequest, actor: &str) -> Result<WireOutcome, PreDispatch> {
    let issue_id = ref_arg(req, "issue")?;
    // the target issue must exist — a comment on a missing issue faults not-found, like the
    // lifecycle ops (no dangling annotations). (TS-CLI nit #1.)
    load_issue(scope, &issue_id).await?;
    let body_text = req.arg_str("body")
        .ok_or_else(|| PreDispatch::new(400, "bad-request", "addComment requires `body`"))?;
    let comment_body = json!({ "issue": { "id": issue_id }, "author": actor, "body": body_text });
    let create = p::CreateBody {
        // kind-casing is KEBAB (core §2.1, Lydia F9): IssueComment ⇒ "issue-comment".
        kind: p::Kind(Arc::from("issue-comment")),
        r#type: crate::wire::absent_authority(),
        properties: p::RawJson(Bytes::from(comment_body.to_string().into_bytes())),
        metadata: p::RawJson::default(),
    };
    let r = scope.create(None, create).await.map_err(backend_pre)?;
    let created = r.value.ok_or_else(|| PreDispatch::new(500, "backend", "create returned no id"))?;
    let rep = rep_of(scope, &created.id.0, None).await?;
    Ok(success(&rep))
}

async fn list_ready_work(scope: &InMemScope, req: &WireRequest) -> Result<WireOutcome, PreDispatch> {
    let type_prefix = req.arg_str("type");
    let exclude = req.arg_str("excludeType");
    let assignee = req.arg_str("assignee");
    let limit = req.arg_str("limit").and_then(|s| s.parse::<usize>().ok());
    let g = Graph::load(scope);
    let now = now();
    let mut out = Vec::new();
    for iss in &g.issues {
        if iss.closed { continue; }
        if g.is_blocked(&iss.id) { continue; }
        if let Some(d) = &iss.defer_until { if d.as_str() > now.as_str() { continue; } }
        // ready = the CLAIMABLE FRONTIER (Lydia-ruled, native beads): exclude already-claimed /
        // in-progress issues. A claim sets status="in_progress" (atomically with the lease), so an
        // in_progress status is the claimed signal; release/reopen reset it.
        if iss.status.as_deref() == Some("in_progress") { continue; }
        if let Some(t) = &type_prefix { if !kind_matches(&iss.kind, t) { continue; } }
        if let Some(t) = &exclude { if kind_matches(&iss.kind, t) { continue; } }
        if let Some(a) = &assignee { if iss.assignee.as_deref() != Some(a.as_str()) { continue; } }
        out.push(iss.id.clone());
    }
    if let Some(n) = limit { out.truncate(n); }
    reps_outcome(scope, &out).await
}

async fn list_blocked(scope: &InMemScope, req: &WireRequest) -> Result<WireOutcome, PreDispatch> {
    let type_prefix = req.arg_str("type");
    let limit = req.arg_str("limit").and_then(|s| s.parse::<usize>().ok());
    let g = Graph::load(scope);
    let mut out = Vec::new();
    for iss in &g.issues {
        if iss.closed { continue; }
        if !g.is_blocked(&iss.id) { continue; }
        if let Some(t) = &type_prefix { if !kind_matches(&iss.kind, t) { continue; } }
        out.push(iss.id.clone());
    }
    if let Some(n) = limit { out.truncate(n); }
    reps_outcome(scope, &out).await
}

async fn add_dependency(scope: &InMemScope, req: &WireRequest, _actor: &str) -> Result<WireOutcome, PreDispatch> {
    let source = ref_arg(req, "source")?;
    let target = ref_arg(req, "target")?;
    let short = req.arg_str("type").unwrap_or_else(|| "Blocks".to_string());
    let dt = DepType::resolve(&short);
    // acyclicity on the enforced set — would the edge close a cycle over same-type edges?
    if dt.acyclic {
        let g = Graph::load(scope);
        if source == target || g.reaches(&target, &source, &dt.kind) {
            return Ok(fail("would-cycle"));
        }
    }
    let dep_id = dep_id(&dt.short, &source, &target);
    let mut body = json!({ "source": { "id": source }, "target": { "id": target } });
    if let Some(cb) = req.arg_str("createdBy") { body["createdBy"] = json!(cb); }
    if let Some(ti) = req.arg_str("threadId") { body["threadId"] = json!(ti); }
    let create = p::CreateBody {
        kind: p::Kind(Arc::from(dt.kind.as_str())),
        r#type: crate::wire::absent_authority(),
        properties: p::RawJson(Bytes::from(body.to_string().into_bytes())),
        metadata: p::RawJson::default(),
    };
    // `unique` upsert: a same-key re-add replaces (put at the derived id).
    let target_rid = p::ResourceId::head(scope_this(), p::Id(Arc::from(dep_id.as_str())));
    scope.put(target_rid, create).await.map_err(backend_pre)?;
    let rep = rep_of(scope, &dep_id, None).await?;
    Ok(success(&rep))
}

async fn remove_dependency(scope: &InMemScope, req: &WireRequest) -> Result<WireOutcome, PreDispatch> {
    let dep = ref_arg(req, "dependency")?;
    let target_rid = p::ResourceId::head(scope_this(), p::Id(Arc::from(dep.as_str())));
    // the dependency must currently exist — removing a never-created (or already-removed) edge
    // faults not-found rather than minting a tombstone for a phantom id. (TS-CLI nit #2.)
    match scope.get(&target_rid, None).await {
        Ok(_) => {}
        Err(p::BdpError::NotFound(_)) | Err(p::BdpError::Erased { .. }) =>
            return Err(PreDispatch::new(404, "not-found", format!("dependency '{dep}' not found"))),
        Err(e) => return Err(backend_pre(e)),
    }
    let r = scope.delete(target_rid, None).await.map_err(backend_pre)?;
    let rev = r.value.and_then(|rid| rid.rev).map(|rv| rv.0.to_string()).unwrap_or_default();
    Ok(WireOutcome::Success { value: raw(&json!({ "rev": rev })) })
}

async fn list_dependencies(scope: &InMemScope, req: &WireRequest) -> Result<WireOutcome, PreDispatch> {
    let source = req.arg_ref_id("source");
    let type_prefix = req.arg_str("type").map(|s| DepType::resolve(&s).kind);
    let g = Graph::load(scope);
    let mut out = Vec::new();
    for d in &g.deps {
        if let Some(s) = &source { if &d.source != s { continue; } }
        if let Some(tp) = &type_prefix { if !kind_matches(&d.kind, tp) { continue; } }
        out.push(d.id.clone());
    }
    reps_outcome(scope, &out).await
}

/// `issue/stats` (getStats → Resource): aggregate counts over the current issues. A `fn` (safe).
async fn get_stats(scope: &InMemScope) -> Result<WireOutcome, PreDispatch> {
    let g = Graph::load(scope);
    let total = g.issues.len();
    let closed = g.issues.iter().filter(|i| i.closed).count();
    let open = total - closed;
    let blocked = g.issues.iter().filter(|i| !i.closed && g.is_blocked(&i.id)).count();
    let mut by_type = serde_json::Map::new();
    for i in &g.issues {
        let e = by_type.entry(i.kind.clone()).or_insert(json!(0));
        *e = json!(e.as_u64().unwrap_or(0) + 1);
    }
    let stats = json!({
        "total": total, "open": open, "closed": closed, "blocked": blocked,
        "dependencies": g.deps.len(), "byType": by_type,
    });
    // getStats returns a generic Resource (rep<any>); surface it as the success value directly.
    Ok(WireOutcome::Success { value: raw(&stats) })
}

/// `issue/reclaim` (reclaimIssues → [rep<Issue>]): clear EXPIRED leases and return the reclaimed
/// issues. (The lease is serviceManaged state in `metadata._lease`; an expired one frees the work.)
async fn reclaim_issues(scope: &InMemScope) -> Result<WireOutcome, PreDispatch> {
    let now = now();
    let mut reclaimed = Vec::new();
    for id in scope.current_ids() {
        let rid = p::ResourceId::head(p::Scope::This, p::Id(Arc::from(id.as_str())));
        let meta = match scope.get(&rid, None).await {
            Ok(res) => match res.value {
                Some(p::Representation::Bead { kind, metadata, .. }) if is_issue_kind(&kind.0) => {
                    serde_json::from_slice::<serde_json::Value>(&metadata.0).unwrap_or_else(|_| json!({}))
                }
                _ => continue,
            },
            Err(_) => continue,
        };
        let expired = meta.get("_lease").and_then(|l| l.get("expiresAt")).and_then(|v| v.as_str())
            .map(|e| e <= now.as_str()).unwrap_or(false);
        if expired {
            let patch = json!([
                { "op": "remove", "path": "/metadata/_lease" },
                { "op": "add", "path": "/body/status", "value": "open" },
            ]);
            let _ = apply_patch_rep(scope, &id, &patch).await?;
            reclaimed.push(id);
        }
    }
    reps_outcome(scope, &reclaimed).await
}

// ---- the dependency graph (loaded per call; a scan — fine for play) --------------

struct IssueNode {
    id: String,
    kind: String,
    closed: bool,
    assignee: Option<String>,
    defer_until: Option<String>,
    status: Option<String>,
}

struct DepEdge {
    id: String,
    source: String,
    target: String,
    kind: String,
}

/// An annotation edge (IssueLabel / IssueComment): its own id + the issue it points AT.
struct AnnEdge {
    id: String,
    issue: String,
}

struct Graph {
    issues: Vec<IssueNode>,
    deps: Vec<DepEdge>,
    labels: Vec<AnnEdge>,
    comments: Vec<AnnEdge>,
}

impl Graph {
    fn load(scope: &InMemScope) -> Self {
        let mut issues = Vec::new();
        let mut deps = Vec::new();
        let mut labels = Vec::new();
        let mut comments = Vec::new();
        for id in scope.current_ids() {
            if let Some((kind_path, props)) = scope.current_resource(&id) {
                let kind = kind_path.join("/");
                let target_issue = || props.get("issue").and_then(|v| v.get("id")).and_then(|v| v.as_str()).unwrap_or_default().to_string();
                match kind_path.first().map(String::as_str) {
                    // a real issue's first kind segment is exactly "issue" (subtypes are "issue/<x>");
                    // "issuecomment"/"issuelabel" are their OWN first segments, so this never confuses them.
                    Some("issue") => issues.push(IssueNode {
                        id,
                        kind,
                        closed: props.get("closedAt").map(|v| !v.is_null()).unwrap_or(false),
                        assignee: props.get("assignee").and_then(|v| v.as_str()).map(str::to_string),
                        defer_until: props.get("deferUntil").and_then(|v| v.as_str()).map(str::to_string),
                        status: props.get("status").and_then(|v| v.as_str()).map(str::to_string),
                    }),
                    Some("dependency") => {
                        let source = props.get("source").and_then(|v| v.get("id")).and_then(|v| v.as_str()).unwrap_or_default().to_string();
                        let target = props.get("target").and_then(|v| v.get("id")).and_then(|v| v.as_str()).unwrap_or_default().to_string();
                        deps.push(DepEdge { id, source, target, kind });
                    }
                    // kebab kinds (core §2.1, F9): issue-label / issue-comment.
                    Some("issue-label") => labels.push(AnnEdge { issue: target_issue(), id }),
                    Some("issue-comment") => comments.push(AnnEdge { issue: target_issue(), id }),
                    _ => {}
                }
            }
        }
        Graph { issues, deps, labels, comments }
    }

    /// The reverse-lookup projections for an issue (⚑Q6, materialize-all for play): the ids of the
    /// labels / comments pointing AT it and the dependency edges sourced FROM it.
    fn projections(&self, issue_id: &str) -> (Vec<String>, Vec<String>, Vec<String>) {
        let labels = self.labels.iter().filter(|a| a.issue == issue_id).map(|a| a.id.clone()).collect();
        let comments = self.comments.iter().filter(|a| a.issue == issue_id).map(|a| a.id.clone()).collect();
        let deps = self.deps.iter().filter(|d| d.source == issue_id).map(|d| d.id.clone()).collect();
        (labels, comments, deps)
    }

    fn closed(&self, id: &str) -> bool {
        self.issues.iter().find(|i| i.id == id).map(|i| i.closed).unwrap_or(false)
    }

    /// Blocked ⇔ `id` is the TARGET of an open HardBlocking edge whose SOURCE (the blocker) is
    /// UNCLOSED. SETTLED direction (Lydia spec commit 156c245c; native beads authoritative):
    /// `Blocks(source, target)` = "source BLOCKS target" — the source is the blocker, the target
    /// is blocked and depends on it. Native beads: a `blocks:<id>` edge's HOLDER (= the edge
    /// source) is the blocker, `<id>` (= the target) depends on it. So `a Blocks b` ⇒ b blocked,
    /// a ready; closing the blocker `a` unblocks `b`.
    fn is_blocked(&self, id: &str) -> bool {
        self.block_count(id) > 0
    }
    fn block_count(&self, id: &str) -> usize {
        self.deps.iter()
            .filter(|d| d.target == id && kind_matches(&d.kind, HARD_BLOCKING_PREFIX) && !self.closed(&d.source))
            .count()
    }

    /// Can `from` reach `to` following `kind` edges (for same-type acyclicity on dep-add)?
    fn reaches(&self, from: &str, to: &str, kind: &str) -> bool {
        let mut stack = vec![from.to_string()];
        let mut seen = std::collections::HashSet::new();
        while let Some(n) = stack.pop() {
            if n == to { return true; }
            if !seen.insert(n.clone()) { continue; }
            for d in self.deps.iter().filter(|d| d.source == n && d.kind == kind) {
                stack.push(d.target.clone());
            }
        }
        false
    }
}

// ---- concrete dependency types --------------------------------------------------

struct DepType {
    short: String,
    kind: String, // full kind path
    acyclic: bool,
}

impl DepType {
    /// Resolve a short name (or a full path) to its kind path + acyclicity flag. Unknown short
    /// names fall back to `dependency/<kebab>` (a plain, non-acyclic edge).
    fn resolve(name: &str) -> Self {
        let (kind, acyclic) = match name {
            "Blocks" | "blocks" => ("dependency/ready-affecting/hard-blocking/blocks", true),
            "ConditionalBlocks" | "conditional-blocks" => ("dependency/ready-affecting/hard-blocking/conditional-blocks", true),
            "WaitsFor" | "waits-for" => ("dependency/ready-affecting/hard-blocking/waits-for", false),
            "ParentChild" | "parent-child" => ("dependency/ready-affecting/parent-child", true),
            other if other.starts_with("dependency/") => (other, other.contains("/blocks") || other.contains("/conditional-blocks") || other.contains("/parent-child")),
            other => return DepType { short: other.to_string(), kind: format!("dependency/{}", kebab(other)), acyclic: false },
        };
        DepType { short: name.to_string(), kind: kind.to_string(), acyclic }
    }
}

// ---- small helpers --------------------------------------------------------------

fn scope_this() -> p::Scope {
    // write targets are addressed within the operating scope; the inmem scope resolves `This`.
    p::Scope::This
}

fn actor_of(req: &WireRequest) -> String {
    req.provenance.as_ref()
        .and_then(|pr| pr.principals.first())
        .and_then(|pp| serde_json::from_str::<serde_json::Value>(pp.get()).ok())
        .and_then(|v| v.get("id").and_then(|x| x.as_str()).map(str::to_string)
            .or_else(|| v.as_str().map(str::to_string)))
        .unwrap_or_else(|| "anon".to_string())
}

fn ref_arg(req: &WireRequest, name: &str) -> Result<String, PreDispatch> {
    req.arg_ref_id(name)
        .ok_or_else(|| PreDispatch::new(400, "bad-request", format!("missing or malformed ref argument '{name}'")))
}

/// Load an issue's current rep as a JSON object `{ id, type, body, metadata }`, or a pre-dispatch
/// 404 when absent/erased (not-found is a Problem, never a domain E). Reads the head via `get` so
/// the metadata sidecar (the lease) is included.
async fn load_issue(scope: &InMemScope, id: &str) -> Result<serde_json::Value, PreDispatch> {
    let rid = p::ResourceId::head(p::Scope::This, p::Id(Arc::from(id)));
    match scope.get(&rid, None).await {
        Ok(res) => match res.value {
            Some(p::Representation::Bead { kind, properties, metadata, .. }) => Ok(json!({
                "id": { "id": id },
                "type": kind.0.to_string(),
                "body": serde_json::from_slice::<serde_json::Value>(&properties.0).unwrap_or_else(|_| json!({})),
                "metadata": serde_json::from_slice::<serde_json::Value>(&metadata.0).unwrap_or_else(|_| json!({})),
            })),
            _ => Err(PreDispatch::new(404, "not-found", format!("issue '{id}' not found"))),
        },
        Err(p::BdpError::NotFound(_)) | Err(p::BdpError::Erased { .. }) =>
            Err(PreDispatch::new(404, "not-found", format!("issue '{id}' not found"))),
        Err(e) => Err(backend_pre(e)),
    }
}

fn is_closed(issue: &serde_json::Value) -> bool {
    issue.get("body").and_then(|b| b.get("closedAt")).map(|v| !v.is_null()).unwrap_or(false)
}

fn lease_holder(issue: &serde_json::Value) -> Option<String> {
    issue.get("metadata")?.get("_lease")?.get("holder")?.as_str().map(str::to_string)
}

/// The lease holder IF the lease is still live (expiresAt > now); else None.
fn live_lease(issue: &serde_json::Value) -> Option<String> {
    let lease = issue.get("metadata")?.get("_lease")?;
    let holder = lease.get("holder")?.as_str()?;
    let expires = lease.get("expiresAt")?.as_str()?;
    if expires > now().as_str() { Some(holder.to_string()) } else { None }
}

/// Apply a root-addressed JSON Patch to an issue via the backend `patch`, then return a
/// materialized `rep<Issue>` success outcome.
async fn apply_patch_rep(scope: &InMemScope, id: &str, patch: &serde_json::Value) -> Result<WireOutcome, PreDispatch> {
    let body_patch = lower_root_patch(patch);
    let target = p::ResourceId::head(p::Scope::This, p::Id(Arc::from(id)));
    let jp = p::JsonPatch(p::RawJson(Bytes::from(body_patch.to_string().into_bytes())));
    scope.patch(target, jp, None).await.map_err(backend_pre)?;
    let rep = rep_of(scope, id, None).await?;
    Ok(success(&rep))
}

/// Lower a root-addressed patch (`/body/…`, `/metadata/…`) to the backend's
/// `{properties, metadata}` document addressing (`/properties/…`, `/metadata/…`). The inmem patch
/// applies over `{ "properties": …, "metadata": … }`, so `/body` ⇒ `/properties`.
pub(crate) fn lower_root_patch(patch: &serde_json::Value) -> serde_json::Value {
    let arr = match patch.as_array() {
        Some(a) => a,
        None => return patch.clone(),
    };
    let lowered: Vec<serde_json::Value> = arr.iter().map(|op| {
        let mut op = op.clone();
        if let Some(path) = op.get("path").and_then(|p| p.as_str()) {
            let new = if let Some(rest) = path.strip_prefix("/body") {
                format!("/properties{rest}")
            } else {
                path.to_string()
            };
            op["path"] = json!(new);
        }
        op
    }).collect();
    serde_json::Value::Array(lowered)
}

/// Build a materialized `rep<Issue>`/`rep<Dependency>` for `id`. For an issue, computed
/// `isBlocked`/`blockedByCount` are folded into `body` (⚑Q6).
async fn rep_of(scope: &InMemScope, id: &str, _sel: Option<()>) -> Result<WireRep, PreDispatch> {
    let rid = p::ResourceId::head(p::Scope::This, p::Id(Arc::from(id)));
    let res = scope.get(&rid, None).await.map_err(backend_pre)?;
    let rep = res.value.ok_or_else(|| PreDispatch::new(500, "backend", "get returned no representation"))?;
    Ok(materialize(scope, &rep))
}

/// Fold computed fields into an issue's body on read (⚑Q6: materialize-all, READ-ONLY); pass
/// non-issues (incl. `issue-comment`/`issue-label`/`dependency`) through unchanged.
pub fn materialize(scope: &InMemScope, rep: &p::Representation) -> WireRep {
    if let p::Representation::Bead { id, kind, properties, .. } = rep {
        if is_issue_kind(&kind.0) {
            let mut body: serde_json::Value = serde_json::from_slice(&properties.0).unwrap_or_else(|_| json!({}));
            if let serde_json::Value::Object(map) = &mut body {
                let g = Graph::load(scope);
                let n = g.block_count(&id.id.0);
                map.insert("isBlocked".to_string(), json!(n > 0));
                map.insert("blockedByCount".to_string(), json!(n));
                let (labels, comments, deps) = g.projections(&id.id.0);
                map.insert("labels".to_string(), ref_array(&labels));
                map.insert("comments".to_string(), ref_array(&comments));
                map.insert("dependencies".to_string(), ref_array(&deps));
            }
            let raw = RawValue::from_string(body.to_string()).unwrap();
            return WireRep::from_bead(rep, Some(raw));
        }
    }
    WireRep::from_bead(rep, None)
}

/// A kind path names an Issue (and not `issuecomment`/`issuelabel`) iff it is exactly `issue` or a
/// subtype path `issue/<x>`.
fn is_issue_kind(kind: &str) -> bool {
    kind == "issue" || kind.starts_with("issue/")
}

/// Render a list of resource ids as an array of bare refs `[{"id":"…"}, …]`.
fn ref_array(ids: &[String]) -> serde_json::Value {
    serde_json::Value::Array(ids.iter().map(|id| json!({ "id": id })).collect())
}

async fn reps_outcome(scope: &InMemScope, ids: &[String]) -> Result<WireOutcome, PreDispatch> {
    let mut reps = Vec::new();
    for id in ids {
        reps.push(rep_of(scope, id, None).await?);
    }
    Ok(WireOutcome::Success { value: raw(&serde_json::to_value(&reps).unwrap()) })
}

fn success(rep: &WireRep) -> WireOutcome {
    WireOutcome::Success { value: raw(&serde_json::to_value(rep).unwrap()) }
}

fn fail(e: &str) -> WireOutcome {
    WireOutcome::Failure { error: raw(&json!(e)) }
}

fn raw(v: &serde_json::Value) -> Box<RawValue> {
    RawValue::from_string(v.to_string()).unwrap()
}

/// A backend error during a dispatched op → a pre-dispatch-style Problem (not a domain E). Maps the
/// few that matter for play; the rest become a 500 backend problem.
fn backend_pre(e: p::BdpError) -> PreDispatch {
    match e {
        p::BdpError::NotFound(id) => PreDispatch::new(404, "not-found", format!("{:?}", id.id.0)),
        p::BdpError::Erased { id, .. } => PreDispatch::new(410, "erased", format!("{:?}", id.id.0)),
        p::BdpError::AlreadyExists(id) => PreDispatch::new(409, "already-exists", format!("{:?}", id.id.0)),
        p::BdpError::Unprocessable(m) => PreDispatch::new(422, "unprocessable", m),
        other => PreDispatch::new(500, "backend", format!("{other:?}")),
    }
}

/// The canonical SEGMENT-BOUNDED type-path prefix test (core §2.1, Lydia-pinned): a prefix matches
/// only the whole path or at a `/` boundary — so `issue` matches `issue/bug` but NOT `issuecomment`,
/// and `…/hard-blocking` matches `…/hard-blocking/blocks` but not `…/hard-blocking-foo`. Used for
/// every capability-prefix/is-a check (ready/blocked type filters, hard-blocking membership, dep
/// type filters).
fn kind_matches(kind: &str, prefix: &str) -> bool {
    kind == prefix || kind.starts_with(&format!("{prefix}/"))
}

fn kebab(s: &str) -> String {
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if c.is_uppercase() {
            if i != 0 { out.push('-'); }
            out.extend(c.to_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

fn dep_id(short: &str, source: &str, target: &str) -> String {
    format!("dep-{}-{}-{}", kebab(short), sanitize(source), sanitize(target))
}
fn sanitize(s: &str) -> String {
    s.chars().map(|c| if c.is_alphanumeric() || c == '-' { c } else { '_' }).collect()
}

fn new_token() -> String {
    uuid::Uuid::new_v4().to_string()
}

// ---- time (UTC RFC 3339; self-contained, no deps) -------------------------------

fn now() -> String { rfc3339(epoch_secs()) }
fn now_plus(secs: i64) -> String { rfc3339(epoch_secs() + secs) }

fn epoch_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn rfc3339(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (h, mi, s) = (rem / 3600, (rem % 3600) / 60, rem % 60);
    let (y, m, day) = civil_from_days(days);
    format!("{y:04}-{m:02}-{day:02}T{h:02}:{mi:02}:{s:02}Z")
}

fn civil_from_days(z0: i64) -> (i64, u32, u32) {
    let z = z0 + 719_468;
    let era = (if z >= 0 { z } else { z - 146_096 }) / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    (y + if m <= 2 { 1 } else { 0 }, m, d)
}
