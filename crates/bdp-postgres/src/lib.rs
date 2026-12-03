//! Postgres-backed BDP scope — the event-sourced store (Shelly, charter priority #1).
//!
//! The `resources` append-only revision log is the source of truth; `edges` is a materialized
//! projection of every ref-property; a transaction = an atomic log-append + projection update;
//! the changefeed IS the log tailed by a cursor. See `migrations/0001_init.sql`.
//!
//! Wired so far: `get` (point read), `create` / `put` / `delete` / `apply` (the write path over
//! the append-log, atomic per `apply`). `patch`, `list`, `changes`, edge re-derivation and the
//! acyclicity check are the next increment.

use std::collections::BTreeSet;

use bdp_primitives::*;
use bytes::Bytes;
use tokio_postgres::error::SqlState;
use tokio_postgres::{Client, NoTls};
use uuid::Uuid;

mod runs;
pub use runs::{AsyncHandle, RunReply, RunRecord, RunStatus, StorageClass};

fn be<E: std::fmt::Display>(e: E) -> BdpError {
    BdpError::Backend(e.to_string())
}

/// An opened, postgres-backed BDP scope, bound to one scope name.
pub struct PgScope {
    client: Client,
    scope_name: String,
}

/// Traversal direction — the SQL pivot: forward follows from->to, reverse to->from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Forward,
    Reverse,
}

struct Head {
    rev: String,
    op: String,
    created_at: String,
    kind: String,
}

impl PgScope {
    /// Connect and bind to `scope_name`. Spawns the connection driver on the current runtime.
    pub async fn connect(conn: &str, scope_name: impl Into<String>) -> Result<Self, BdpError> {
        let (client, connection) = tokio_postgres::connect(conn, NoTls).await.map_err(be)?;
        tokio::spawn(async move {
            let _ = connection.await;
        });
        Ok(Self { client, scope_name: scope_name.into() })
    }

    /// Apply the schema migrations. Every statement is `create ... if not exists`, so this is
    /// idempotent: a fresh database self-initializes, an already-migrated one is untouched. Lets
    /// the scope be stood up (e.g. by the server binary) without an out-of-band migration step.
    pub async fn migrate(&self) -> Result<(), BdpError> {
        for sql in [
            include_str!("../migrations/0001_init.sql"),
            include_str!("../migrations/0002_runs.sql"),
        ] {
            self.client.batch_execute(sql).await.map_err(be)?;
        }
        Ok(())
    }

    fn scope_str(&self, s: &Scope) -> String {
        match s {
            Scope::This => self.scope_name.clone(),
            Scope::Web => "WEB".to_string(),
            Scope::Named(n) => n.0.to_string(),
        }
    }

    async fn head(&self, scope: &str, id: &str) -> Result<Option<Head>, BdpError> {
        let row = self
            .client
            .query_opt(
                "select rev, op, created_at::text, kind from resources \
                 where scope=$1 and id=$2 order by ordinal desc limit 1",
                &[&scope, &id],
            )
            .await
            .map_err(be)?;
        Ok(row.map(|r| Head { rev: r.get(0), op: r.get(1), created_at: r.get(2), kind: r.get(3) }))
    }

    /// Re-derive the holder's edge rows in the SAME transaction as its revision append (model §5),
    /// then run the family-scoped acyclicity reachability check (model §6). Delete-then-insert =
    /// the "current" projection. A uniqueness clash -> `Conflict(Uniqueness)`; a cycle ->
    /// `Conflict(Cycle)`. This is the advertised GRAPH capability, enforced on write.
    async fn rederive_edges(&self, scope: &str, id: &str, props: &RawJson, rev: &str) -> Result<(), BdpError> {
        self.client
            .execute("delete from edges where scope=$1 and from_id=$2", &[&scope, &id])
            .await
            .map_err(be)?;
        let edges = derive_edges(scope, props);
        let mut families: BTreeSet<String> = BTreeSet::new();
        for e in &edges {
            let r = self
                .client
                .execute(
                    "insert into edges (scope,fromprop,from_id,to_scope,to_id,idx,family,rev) \
                     values ($1,$2,$3,$4,$5,$6,$7,$8)",
                    &[&scope, &e.fromprop, &id, &e.to_scope, &e.to_id, &e.idx, &e.family, &rev],
                )
                .await;
            if let Err(err) = r {
                if err.as_db_error().map(|d| d.code() == &SqlState::UNIQUE_VIOLATION).unwrap_or(false) {
                    return Err(BdpError::Conflict(ConstraintViolation::Uniqueness {
                        fromprop: e.fromprop.clone(),
                        to: ResourceId::head(scope_from_str(&e.to_scope), Id(e.to_id.clone().into())),
                    }));
                }
                return Err(be(err));
            }
            families.insert(e.family.clone());
        }
        for fam in &families {
            if self.reaches_self(scope, id, fam).await? {
                return Err(BdpError::Conflict(ConstraintViolation::Cycle {
                    family: fam.clone(),
                    from: ResourceId::head(Scope::Named(ScopeName(scope.into())), Id(id.into())),
                    to: ResourceId::head(Scope::Named(ScopeName(scope.into())), Id(id.into())),
                }));
            }
        }
        Ok(())
    }

    /// Family-scoped reachability: can `id` reach itself following `family` edges? (A cycle.) The
    /// one constraint that is a graph query in the write path (model §6) — a recursive CTE.
    async fn reaches_self(&self, scope: &str, id: &str, family: &str) -> Result<bool, BdpError> {
        let row = self
            .client
            .query_opt(
                "with recursive reach(node) as ( \
                    select to_id from edges where scope=$1 and from_id=$2 and family=$3 \
                    union \
                    select e.to_id from edges e join reach r on e.from_id = r.node \
                      where e.scope=$1 and e.family=$3 \
                 ) select 1 from reach where node=$2 limit 1",
                &[&scope, &id, &family],
            )
            .await
            .map_err(be)?;
        Ok(row.is_some())
    }

    /// walk — the edges-backed traversal (the BDPAst walk-op lowering target). From `from`, follow
    /// the relationship (filtered by `prop` and/or `family`) in `direction`, up to `depth` hops
    /// (None = full transitive closure), returning the reachable ids. One recursive CTE; forward
    /// pivots from->to, reverse to->from. (Cross-scope targets return under this scope for now.)
    pub async fn walk(
        &self,
        from: &ResourceId,
        prop: Option<&str>,
        family: Option<&str>,
        direction: Direction,
        depth: Option<u32>,
    ) -> Result<Vec<ResourceId>, BdpError> {
        if prop.is_none() && family.is_none() {
            return Err(BdpError::Unprocessable("walk: prop or family required".into()));
        }
        let scope = self.scope_str(&from.scope);
        let from_id = from.id.0.to_string();
        let prop_s = prop.unwrap_or("").to_string();
        let fam_s = family.unwrap_or("").to_string();
        let depth_i = depth.map(|d| d as i32);
        let (seed_key, seed_val, step_join, step_val) = match direction {
            Direction::Forward => ("from_id", "to_id", "e.from_id = r.node", "e.to_id"),
            Direction::Reverse => ("to_id", "from_id", "e.to_id = r.node", "e.from_id"),
        };
        let depth_clause = if depth_i.is_some() { " and r.d < $5" } else { "" };
        // $3/$4 filter on prop/family; an empty string disables that side. The recursive step
        // re-applies the same relationship filter, so a walk stays within one relationship family.
        let sql = format!(
            "with recursive reach(node, d) as ( \
                select {seed_val}, 1 from edges \
                  where scope = $1 and {seed_key} = $2 \
                    and ($3 = '' or fromprop = $3) and ($4 = '' or family = $4) \
                union \
                select {step_val}, r.d + 1 from edges e join reach r on {step_join} \
                  where e.scope = $1 \
                    and ($3 = '' or e.fromprop = $3) and ($4 = '' or e.family = $4){depth_clause} \
             ) select distinct node from reach"
        );
        let mut params: Vec<&(dyn tokio_postgres::types::ToSql + Sync)> =
            vec![&scope, &from_id, &prop_s, &fam_s];
        if let Some(d) = &depth_i {
            params.push(d);
        }
        let rows = self.client.query(&sql, &params).await.map_err(be)?;
        Ok(rows
            .iter()
            .map(|r| ResourceId::head(Scope::Named(ScopeName(scope.clone().into())), Id(r.get::<_, String>(0).into())))
            .collect())
    }

    /// Test/inspection hook: the current derived edges for a holder as (fromprop, to_id, family).
    #[doc(hidden)]
    pub async fn edges_from(&self, id: &str) -> Result<Vec<(String, String, String)>, BdpError> {
        let scope = self.scope_name.clone();
        let rows = self
            .client
            .query(
                "select fromprop, to_id, family from edges where scope=$1 and from_id=$2 order by fromprop, to_id",
                &[&scope, &id],
            )
            .await
            .map_err(be)?;
        Ok(rows.iter().map(|r| (r.get(0), r.get(1), r.get(2))).collect())
    }

    #[allow(clippy::too_many_arguments)]
    async fn insert(
        &self,
        scope: &str,
        id: &str,
        rev: &str,
        kind: &str,
        type_scope: Option<&str>,
        type_id: Option<&str>,
        properties: Option<&str>,
        metadata: Option<&str>,
        op: &str,
        provenance: &str,
        prev_rev: Option<&str>,
        transaction: &str,
        created_at: Option<&str>,
    ) -> Result<(), BdpError> {
        self.client
            .execute(
                "insert into resources \
                 (scope,id,rev,category,kind,type_scope,type_id,properties,metadata,op,provenance,prev_rev,transaction,created_at) \
                 values ($1,$2,$3,'bead',$4,$5,$6,$7::text::jsonb,$8::text::jsonb,$9,$10::text::jsonb,$11,$12, coalesce($13::text::timestamptz, now()))",
                &[&scope, &id, &rev, &kind, &type_scope, &type_id, &properties, &metadata, &op, &provenance, &prev_rev, &transaction, &created_at],
            )
            .await
            .map_err(be)?;
        Ok(())
    }

    /// Atomic write-set: BEGIN, apply each write (re-deriving head/op), COMMIT. Any error rolls
    /// the whole set back. (`batch`/`apply` boundary; single writes go through here as one-elem.)
    async fn commit(&self, writes: &[Write]) -> Result<Vec<ResourceId>, BdpError> {
        let txn = Uuid::new_v4().to_string();
        self.client.batch_execute("BEGIN").await.map_err(be)?;
        let mut out = Vec::with_capacity(writes.len());
        for w in writes {
            match self.apply_one(w, &txn).await {
                Ok(r) => out.push(r),
                Err(e) => {
                    let _ = self.client.batch_execute("ROLLBACK").await;
                    return Err(e);
                }
            }
        }
        self.client.batch_execute("COMMIT").await.map_err(be)?;
        Ok(out)
    }

    async fn apply_one(&self, w: &Write, txn: &str) -> Result<ResourceId, BdpError> {
        match w {
            Write::Create { id, body } => {
                let scope = self.scope_name.clone();
                let id_s = id.clone().map(|i| i.0.to_string()).unwrap_or_else(|| Uuid::new_v4().to_string());
                if id.is_some() && self.head(&scope, &id_s).await?.is_some() {
                    return Err(BdpError::AlreadyExists(ResourceId::head(
                        Scope::Named(ScopeName(scope.clone().into())),
                        Id(id_s.clone().into()),
                    )));
                }
                let rev = Uuid::new_v4().to_string();
                let (ts, ti) = ref_parts(&body.r#type);
                let prov = prov_json("create", None);
                let (props, meta) = (json_str(&body.properties), json_str(&body.metadata));
                self.insert(&scope, &id_s, &rev, body.kind.0.as_ref(), ts.as_deref(), ti.as_deref(),
                    Some(&props), Some(&meta), "create", &prov, None, txn, None).await?;
                self.rederive_edges(&scope, &id_s, &body.properties, &rev).await?;
                Ok(ResourceId::pinned(Scope::Named(ScopeName(scope.into())), Id(id_s.into()), Rev(rev.into())))
            }
            Write::Put { target, body } => {
                let scope = self.scope_str(&target.scope);
                let id_s = target.id.0.to_string();
                let head = self.head(&scope, &id_s).await?;
                let (op, prev, created_at) = match &head {
                    None => ("create", None, None),
                    Some(h) if h.op == "delete" => ("create", None, None),
                    Some(h) => ("update", Some(h.rev.clone()), Some(h.created_at.clone())),
                };
                let rev = Uuid::new_v4().to_string();
                let (ts, ti) = ref_parts(&body.r#type);
                let prov = prov_json(op, prev.as_deref());
                let (props, meta) = (json_str(&body.properties), json_str(&body.metadata));
                self.insert(&scope, &id_s, &rev, body.kind.0.as_ref(), ts.as_deref(), ti.as_deref(),
                    Some(&props), Some(&meta), op, &prov, prev.as_deref(), txn, created_at.as_deref()).await?;
                self.rederive_edges(&scope, &id_s, &body.properties, &rev).await?;
                Ok(ResourceId::pinned(target.scope.clone(), target.id.clone(), Rev(rev.into())))
            }
            Write::Delete { target, if_rev } => {
                let scope = self.scope_str(&target.scope);
                let id_s = target.id.0.to_string();
                let head = self.head(&scope, &id_s).await?;
                if let (Some(want), Some(h)) = (if_rev, &head) {
                    if want.0.as_ref() != h.rev {
                        return Err(BdpError::RevisionMismatch {
                            id: target.clone(),
                            expected: want.clone(),
                            found: Some(Rev(h.rev.clone().into())),
                        });
                    }
                }
                let rev = Uuid::new_v4().to_string();
                let prev = head.as_ref().map(|h| h.rev.clone());
                let kind = head.as_ref().map(|h| h.kind.clone()).unwrap_or_default();
                let created_at = head.as_ref().map(|h| h.created_at.clone());
                let prov = prov_json("delete", prev.as_deref());
                self.insert(&scope, &id_s, &rev, &kind, None, None, None, None, "delete", &prov,
                    prev.as_deref(), txn, created_at.as_deref()).await?;
                // tombstone drops the holder's edges (the ref-properties are gone)
                self.client
                    .execute("delete from edges where scope=$1 and from_id=$2", &[&scope, &id_s])
                    .await
                    .map_err(be)?;
                Ok(ResourceId::pinned(target.scope.clone(), target.id.clone(), Rev(rev.into())))
            }
            Write::Patch { target, patch, if_rev } => {
                let scope = self.scope_str(&target.scope);
                let id_s = target.id.0.to_string();
                // Read the current head in-transaction (its full state, not just head()'s summary).
                let row = self.client
                    .query_opt(
                        "select rev, op, kind, type_scope, type_id, properties::text, metadata::text, created_at::text \
                         from resources where scope=$1 and id=$2 order by ordinal desc limit 1",
                        &[&scope, &id_s],
                    )
                    .await
                    .map_err(be)?
                    .ok_or_else(|| BdpError::NotFound(target.clone()))?;
                let cur_rev: String = row.get(0);
                let op0: String = row.get(1);
                if op0 == "delete" {
                    return Err(BdpError::Erased { id: target.clone(), at: Rev(cur_rev.into()) });
                }
                if let Some(want) = if_rev {
                    if want.0.as_ref() != cur_rev {
                        return Err(BdpError::RevisionMismatch {
                            id: target.clone(),
                            expected: want.clone(),
                            found: Some(Rev(cur_rev.clone().into())),
                        });
                    }
                }
                let kind: String = row.get(2);
                let type_scope: Option<String> = row.get(3);
                let type_id: Option<String> = row.get(4);
                let cur_props: String = row.get(5);
                let cur_meta: String = row.get(6);
                let created_at: String = row.get(7);

                // Apply the RFC 6902 delta over a {properties, metadata} doc — the SAME shape and the
                // SAME shared applier the fs backend uses, so patch semantics can't diverge by backend.
                let props_v: serde_json::Value = serde_json::from_str(&cur_props)
                    .map_err(|e| BdpError::Unprocessable(format!("patch: current properties not json: {e}")))?;
                let meta_v: serde_json::Value = serde_json::from_str(&cur_meta)
                    .map_err(|e| BdpError::Unprocessable(format!("patch: current metadata not json: {e}")))?;
                let mut doc = serde_json::json!({ "properties": props_v, "metadata": meta_v });
                let patch_v: serde_json::Value = serde_json::from_slice(patch.0.0.as_ref())
                    .map_err(|e| BdpError::Unprocessable(format!("patch: patch document not json: {e}")))?;
                bdp_jsonpatch::apply_patch(&mut doc, &patch_v).map_err(BdpError::Unprocessable)?;
                let props_s = serde_json::to_string(doc.get("properties").unwrap_or(&serde_json::Value::Null))
                    .map_err(|e| BdpError::Unprocessable(e.to_string()))?;
                let meta_s = serde_json::to_string(doc.get("metadata").unwrap_or(&serde_json::Value::Null))
                    .map_err(|e| BdpError::Unprocessable(e.to_string()))?;

                // New "update" revision; kind/type carry over (patch is a delta over props+metadata only).
                let rev = Uuid::new_v4().to_string();
                let prov = prov_json("update", Some(&cur_rev));
                self.insert(&scope, &id_s, &rev, &kind, type_scope.as_deref(), type_id.as_deref(),
                    Some(&props_s), Some(&meta_s), "update", &prov, Some(&cur_rev), txn, Some(&created_at)).await?;
                self.rederive_edges(&scope, &id_s, &RawJson(Bytes::from(props_s.into_bytes())), &rev).await?;
                Ok(ResourceId::pinned(target.scope.clone(), target.id.clone(), Rev(rev.into())))
            }
        }
    }
}

fn ref_parts(r: &ResourceId) -> (Option<String>, Option<String>) {
    let s = match &r.scope {
        Scope::This => None,
        Scope::Web => Some("WEB".to_string()),
        Scope::Named(n) => Some(n.0.to_string()),
    };
    (s, Some(r.id.0.to_string()))
}

fn scope_from_opt(s: Option<String>) -> Scope {
    match s.as_deref() {
        None => Scope::This,
        Some("WEB") => Scope::Web,
        Some(n) => Scope::Named(ScopeName(n.into())),
    }
}

/// A non-delete `resources` row → a `Representation::Bead`. Shared by `get` (one row) and `export`
/// (every revision). Column order: rev, op, kind, type_scope, type_id, properties, metadata,
/// created_at, committed_at, prev_rev. Callers handle the op=="delete" tombstone case themselves.
fn bead_from_row(scope: &Scope, id: &Id, row: &tokio_postgres::Row) -> Representation {
    let rev: String = row.get(0);
    let op: String = row.get(1);
    let kind: String = row.get(2);
    let type_scope: Option<String> = row.get(3);
    let type_id: Option<String> = row.get(4);
    let properties: String = row.get(5);
    let metadata: String = row.get(6);
    let created_at: String = row.get(7);
    let committed_at: String = row.get(8);
    let prev: Option<String> = row.get(9);
    Representation::Bead {
        id: ResourceId::pinned(scope.clone(), id.clone(), Rev(rev.into())),
        kind: Kind(kind.into()),
        r#type: ResourceId { scope: scope_from_opt(type_scope), id: Id(type_id.unwrap_or_default().into()), rev: None },
        created_at: Timestamp(created_at.into()),
        properties: RawJson(Bytes::from(properties.into_bytes())),
        metadata: RawJson(Bytes::from(metadata.into_bytes())),
        provenance: Provenance {
            principals: vec![],
            inception: if op == "create" { Inception::Create } else { Inception::Unknown },
            committed_at: Timestamp(committed_at.into()),
            message: None,
            previous_revision: prev.map(|p| Rev(p.into())),
        },
    }
}

fn json_str(r: &RawJson) -> String {
    if r.0.is_empty() {
        "{}".to_string()
    } else {
        String::from_utf8_lossy(&r.0).to_string()
    }
}

/// A `FieldPath` -> (jsonb column, postgres text-array path literal). First segment selects the
/// column (`properties`/`metadata`); the rest is the jsonb path for `#>>`/`#>`.
fn pg_path(field: &FieldPath) -> (&'static str, String) {
    let segs = &field.0;
    let (col, rest): (&'static str, &[String]) = match segs.first().map(String::as_str) {
        Some("metadata") => ("metadata", &segs[1..]),
        Some("properties") => ("properties", &segs[1..]),
        _ => ("properties", &segs[..]),
    };
    // cleanroom: path segments are structural identifiers from a trusted filter DU; a production
    // impl would pass the path as a `$n::text[]` param rather than interpolate.
    (col, format!("{{{}}}", rest.join(",")))
}

/// A JSON value -> the text form `#>>` returns (a string field yields the unquoted string).
fn json_scalar_text(v: &RawJson) -> String {
    match serde_json::from_slice::<serde_json::Value>(&v.0) {
        Ok(serde_json::Value::String(s)) => s,
        Ok(serde_json::Value::Null) => String::new(),
        Ok(other) => other.to_string(),
        Err(_) => String::from_utf8_lossy(&v.0).to_string(),
    }
}

/// Lower one `ListCondition` to a SQL predicate, appending its value params (positional $n).
fn list_condition_sql(cond: &ListCondition, params: &mut Vec<String>) -> Result<String, BdpError> {
    let mut push = |v: String| -> usize {
        params.push(v);
        params.len()
    };
    Ok(match cond {
        ListCondition::Compare { field, op, value } => {
            let (col, path) = pg_path(field);
            let sqlop = match op {
                CompareOp::Eq => "=",
                CompareOp::Ne => "<>",
                CompareOp::Lt => "<",
                CompareOp::Le => "<=",
                CompareOp::Gt => ">",
                CompareOp::Ge => ">=",
                CompareOp::In => return Err(BdpError::Unprocessable("list: `in` not wired".into())),
            };
            let n = push(json_scalar_text(value));
            format!("({col} #>> '{path}') {sqlop} ${n}")
        }
        ListCondition::Matches { field, pattern, using } => {
            let (col, path) = pg_path(field);
            match using {
                MatchKind::Substring => {
                    let n = push(format!("%{pattern}%"));
                    format!("({col} #>> '{path}') ilike ${n}")
                }
                MatchKind::Regex => {
                    let n = push(pattern.clone());
                    format!("({col} #>> '{path}') ~ ${n}")
                }
                MatchKind::Glob => return Err(BdpError::Unprocessable("list: glob match not wired".into())),
            }
        }
        ListCondition::Has { field } => {
            let (col, path) = pg_path(field);
            format!("({col} #> '{path}') is not null and ({col} #>> '{path}') <> ''")
        }
        ListCondition::Missing { field } => {
            let (col, path) = pg_path(field);
            format!("({col} #> '{path}') is null")
        }
        ListCondition::IsType { r#type, exact } => {
            let t = r#type.0.clone();
            if *exact {
                let n = push(t);
                format!("kind = ${n}")
            } else {
                // Subtype test (exact:false) = the kind-PATH prefix: the type itself or any
                // descendant `type/...`. An indexed range scan via resources_kind
                // (text_pattern_ops) — no closure table, exactly the prefix-subtype model.
                let n = push(t.clone());
                let m = push(format!("{t}/%"));
                format!("(kind = ${n} or kind like ${m})")
            }
        }
        // An advertised `list` op given a condition KIND beyond its advertised set
        // (pg advertises Compare/Matches/Has/Missing/IsType) is an OVER-LIMIT request, not a
        // generic payload error and not not_implemented (Donna's capability ruling).
        other => return Err(BdpError::LimitExceeded {
            capability: "list".into(),
            limit: "conditions".into(),
            detail: format!("condition kind not in the advertised set: {other:?}"),
        }),
    })
}

fn prov_json(inception: &str, prev: Option<&str>) -> String {
    serde_json::json!({ "principals": [], "inception": inception, "previousRevision": prev }).to_string()
}

/// A derived edge — the runtime form of one `edges` row (scope/from/rev filled at insert time).
struct Edge {
    fromprop: String,
    to_scope: String,
    to_id: String,
    idx: Option<i32>,
    family: String,
}

/// Re-derive a bead's ref-property edges from its `properties`. A ref is a natural-JSON
/// `ResourceIdentifier` — an object with a string `id` (optional `scope`). A top-level property
/// that is a ref -> one edge; an array of refs -> one edge per element (carrying `idx`). `family`
/// defaults to the property name (leaf == super for now; real family grouping arrives with Types).
/// Set semantics: deduped on (fromprop, to_id).
fn derive_edges(scope_name: &str, props: &RawJson) -> Vec<Edge> {
    let v: serde_json::Value = serde_json::from_slice(&props.0).unwrap_or(serde_json::Value::Null);
    let mut out: Vec<Edge> = Vec::new();
    let mut seen: BTreeSet<(String, String)> = BTreeSet::new();
    if let serde_json::Value::Object(map) = v {
        for (k, val) in map {
            match &val {
                serde_json::Value::Object(_) => {
                    if let Some(e) = as_ref(&k, &val, None, scope_name) {
                        if seen.insert((e.fromprop.clone(), e.to_id.clone())) {
                            out.push(e);
                        }
                    }
                }
                serde_json::Value::Array(arr) => {
                    for (i, el) in arr.iter().enumerate() {
                        if let Some(e) = as_ref(&k, el, Some(i as i32), scope_name) {
                            if seen.insert((e.fromprop.clone(), e.to_id.clone())) {
                                out.push(e);
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }
    out
}

fn as_ref(prop: &str, val: &serde_json::Value, idx: Option<i32>, scope_name: &str) -> Option<Edge> {
    let obj = val.as_object()?;
    let id = obj.get("id")?.as_str()?;
    let to_scope = obj.get("scope").and_then(|s| s.as_str()).unwrap_or(scope_name).to_string();
    Some(Edge { fromprop: prop.to_string(), to_scope, to_id: id.to_string(), idx, family: prop.to_string() })
}

fn scope_from_str(s: &str) -> Scope {
    match s {
        "WEB" => Scope::Web,
        n => Scope::Named(ScopeName(n.into())),
    }
}

fn one(r: ResourceId) -> BdpResult<ResourceId> {
    let rev = r.rev.clone();
    BdpResult::ok(r).with_protocol(ProtocolMeta { rev, ..Default::default() })
}

impl BdpScope for PgScope {
    fn capabilities(&self) -> Vec<PrimitiveCapabilities> {
        vec![
            PrimitiveCapabilities::Get(GetCaps { selector: false }),
            PrimitiveCapabilities::Resolve(ResolveCaps { selector: false, max_batch: None }),
            PrimitiveCapabilities::Create(CreateCaps { server_allocates_id: true, client_proposed_id: true }),
            PrimitiveCapabilities::Put(PutCaps {}),
            PrimitiveCapabilities::Patch(PatchCaps { if_match: true }),
            PrimitiveCapabilities::Delete(DeleteCaps { if_match: true }),
            PrimitiveCapabilities::Apply(ApplyCaps { max_writes: None, acyclicity: true }),
            PrimitiveCapabilities::Export(ExportCaps { revisions: true }),
            PrimitiveCapabilities::Import(ImportCaps { history_restore: false }),
            PrimitiveCapabilities::Changes(ChangesCaps { sse: false, jsonl: false, filter: false, selector: false }),
            PrimitiveCapabilities::List(ListCaps {
                conditions: vec![
                    ConditionKind::Compare,
                    ConditionKind::Matches,
                    ConditionKind::Has,
                    ConditionKind::Missing,
                    ConditionKind::IsType,
                ],
                selector: false,
                sort: false,
                max_limit: None,
            }),
        ]
    }

    async fn get(&self, r: &ResourceId, _selector: Option<&Selector>) -> Result<BdpResult<Representation>, BdpError> {
        let scope = self.scope_str(&r.scope);
        let id = r.id.0.to_string();
        let cols = "rev, op, kind, type_scope, type_id, properties::text, metadata::text, created_at::text, committed_at::text, prev_rev";
        let row = match &r.rev {
            Some(rev) => {
                self.client
                    .query_opt(&format!("select {cols} from resources where scope=$1 and id=$2 and rev=$3"), &[&scope, &id, &rev.0.to_string()])
                    .await
                    .map_err(be)?
            }
            None => {
                self.client
                    .query_opt(&format!("select {cols} from resources where scope=$1 and id=$2 order by ordinal desc limit 1"), &[&scope, &id])
                    .await
                    .map_err(be)?
            }
        };
        let row = row.ok_or_else(|| BdpError::NotFound(r.clone()))?;
        let rev: String = row.get(0);
        let op: String = row.get(1);
        if op == "delete" {
            return Err(BdpError::Erased { id: r.clone(), at: Rev(rev.into()) });
        }
        let rep = bead_from_row(&r.scope, &r.id, &row);
        Ok(BdpResult::ok(rep).with_protocol(ProtocolMeta { rev: Some(Rev(rev.into())), ..Default::default() }))
    }

    /// resolve — batch read. Each ref maps to Present / Absent (unknown id) / Erased (tombstoned),
    /// reusing `get`'s single-ref semantics so the Present/Absent/Erased decision lives in one place.
    /// (A batched `id = any($1)` query is a later optimization; per-ref is correct and keeps parity
    /// with `get`.)
    async fn resolve(&self, refs: &[ResourceId], selector: Option<&Selector>)
        -> Result<BdpResult<Vec<ResolvedRepresentation>>, BdpError> {
        let mut out = Vec::with_capacity(refs.len());
        for r in refs {
            let resolved = match self.get(r, selector).await {
                Ok(res) => match res.value {
                    Some(rep) => ResolvedRepresentation::Present(rep),
                    None => ResolvedRepresentation::Absent,
                },
                Err(BdpError::NotFound(_)) => ResolvedRepresentation::Absent,
                Err(BdpError::Erased { at, .. }) => ResolvedRepresentation::Erased(at),
                Err(e) => return Err(e),
            };
            out.push(resolved);
        }
        Ok(BdpResult::ok(out))
    }

    async fn create(&self, id: Option<Id>, body: CreateBody) -> Result<BdpResult<ResourceId>, BdpError> {
        let r = self.commit(&[Write::Create { id, body }]).await?.pop().unwrap();
        Ok(one(r))
    }

    async fn put(&self, target: ResourceId, body: CreateBody) -> Result<BdpResult<ResourceId>, BdpError> {
        let r = self.commit(&[Write::Put { target, body }]).await?.pop().unwrap();
        Ok(one(r))
    }

    async fn delete(&self, target: ResourceId, if_rev: Option<Rev>) -> Result<BdpResult<ResourceId>, BdpError> {
        let r = self.commit(&[Write::Delete { target, if_rev }]).await?.pop().unwrap();
        Ok(one(r))
    }

    async fn patch(&self, target: ResourceId, patch: JsonPatch, if_rev: Option<Rev>) -> Result<BdpResult<ResourceId>, BdpError> {
        let r = self.commit(&[Write::Patch { target, patch, if_rev }]).await?.pop().unwrap();
        Ok(one(r))
    }

    /// export — a self-describing stream: Begin(cursor) · Record(Representation)* · End(count).
    /// The cursor is the scope's current max ordinal (the snapshot's consistency point). Covers
    /// resources matching `filter` (current-state): `revisions=false` emits each one's current
    /// representation; `revisions=true` emits every non-tombstone revision oldest-first. (A fully
    /// deleted resource isn't exported — a true full-history backup is a later pass.)
    async fn export(&self, filter: &ListFilter, selector: Option<&Selector>, revisions: bool, page: Page)
        -> Result<BdpResult<Vec<ExportRecord>>, BdpError> {
        let scope = self.scope_name.clone();
        let cur_ord: i64 = self.client
            .query_one("select coalesce(max(ordinal),0) from resources where scope=$1", &[&scope])
            .await.map_err(be)?.get(0);
        let mut out = vec![ExportRecord::Begin(ExportBegin {
            cursor: Cursor(Bytes::from(cur_ord.to_string().into_bytes())),
        })];
        let ids = self.list(filter, page).await?.value.unwrap_or_default();
        let scope_du = Scope::Named(ScopeName(scope.clone().into()));
        let mut count = 0u64;
        for rid in &ids {
            if revisions {
                let rows = self.client.query(
                    "select rev, op, kind, type_scope, type_id, properties::text, metadata::text, \
                     created_at::text, committed_at::text, prev_rev \
                     from resources where scope=$1 and id=$2 order by ordinal asc",
                    &[&scope, &rid.id.0.to_string()]).await.map_err(be)?;
                for row in &rows {
                    let op: String = row.get(1);
                    if op == "delete" { continue; }
                    out.push(ExportRecord::Record(bead_from_row(&scope_du, &rid.id, row)));
                    count += 1;
                }
            } else {
                let rep = self.get(rid, selector).await?.value.expect("get yields a representation");
                out.push(ExportRecord::Record(rep));
                count += 1;
            }
        }
        out.push(ExportRecord::End(ExportEnd { count }));
        Ok(BdpResult::ok(out))
    }

    /// import — replay a record stream into THIS scope. `SetCurrent` writes each record as current
    /// state in one atomic apply (a revision-stream collapses to its final state, minting fresh
    /// history — that is SetCurrent). `HistoryRestore` (rebuild the original rev chain) isn't wired
    /// yet, so the Import capability advertises `history_restore: false`.
    async fn import(&self, records: &[ExportRecord], strategy: ImportStrategy)
        -> Result<BdpResult<ImportReport>, BdpError> {
        match strategy {
            ImportStrategy::SetCurrent => {
                let mut writes = Vec::new();
                for rec in records {
                    if let ExportRecord::Record(Representation::Bead { id, kind, r#type, properties, metadata, .. }) = rec {
                        let target = ResourceId::head(
                            Scope::Named(ScopeName(self.scope_name.clone().into())),
                            id.id.clone(),
                        );
                        writes.push(Write::Put {
                            target,
                            body: CreateBody {
                                kind: kind.clone(),
                                r#type: r#type.clone(),
                                properties: properties.clone(),
                                metadata: metadata.clone(),
                            },
                        });
                    }
                    // Begin/End markers carry no state; a generic Resource record is out of scope (Bead-only).
                }
                let imported = writes.len() as u64;
                self.commit(&writes).await?;
                let report = format!(r#"{{"strategy":"set-current","imported":{imported}}}"#);
                Ok(BdpResult::ok(ImportReport(RawJson(Bytes::from(report.into_bytes())))))
            }
            ImportStrategy::HistoryRestore => Ok(BdpResult::not_implemented()),
        }
    }

    async fn apply(&self, writes: &[Write]) -> Result<BdpResult<Vec<ResourceId>>, BdpError> {
        let rs = self.commit(writes).await?;
        Ok(BdpResult::ok(rs))
    }

    /// list — current resources in this scope (latest-rev-per-id, not deleted) matching a flat
    /// `ListFilter`, as pinned refs. The filter lowers to one SQL `WHERE` over the current-state
    /// CTE; `distinct on (id) ... order by ordinal desc` is the latest-rev projection.
    async fn list(&self, filter: &ListFilter, page: Page) -> Result<BdpResult<Vec<ResourceId>>, BdpError> {
        let scope = self.scope_name.clone();
        let mut params: Vec<String> = vec![scope.clone()]; // $1 = scope; conditions append $2..
        let mut where_sql = String::new();
        for cond in &filter.0 {
            where_sql.push_str(" and ");
            where_sql.push_str(&list_condition_sql(cond, &mut params)?);
        }
        let limit_sql = page.limit.map(|n| format!(" limit {n}")).unwrap_or_default();
        let sql = format!(
            "with current as ( \
                select distinct on (id) id, rev, op, properties, metadata, kind \
                from resources where scope = $1 order by id, ordinal desc \
             ) select id, rev from current where op <> 'delete'{where_sql} order by id{limit_sql}"
        );
        let refs: Vec<&(dyn tokio_postgres::types::ToSql + Sync)> =
            params.iter().map(|s| s as &(dyn tokio_postgres::types::ToSql + Sync)).collect();
        let rows = self.client.query(&sql, &refs).await.map_err(be)?;
        let out = rows
            .iter()
            .map(|r| {
                ResourceId::pinned(
                    Scope::Named(ScopeName(scope.clone().into())),
                    Id(r.get::<_, String>(0).into()),
                    Rev(r.get::<_, String>(1).into()),
                )
            })
            .collect();
        Ok(BdpResult::ok(out))
    }

    /// changes — the scope's changefeed: the `resources` append-log tailed by a cursor. Resume
    /// `after` a cursor (exclusive) XOR `from` an ordinal (inclusive); `head` = caught up to the
    /// live edge. Each log row is one committed change; create/update carry the full post-image,
    /// delete carries top-level provenance (no body). (filter/select not yet wired.)
    async fn changes(
        &self,
        page: Page,
        _filter: Option<&ListFilter>,
        _selector: Option<&Selector>,
    ) -> Result<BdpResult<Vec<ChangeEvent>>, BdpError> {
        let scope = self.scope_name.clone();
        let after: i64 = match (&page.after, &page.from) {
            (Some(c), _) => std::str::from_utf8(&c.0)
                .ok()
                .and_then(|s| s.parse().ok())
                .ok_or_else(|| BdpError::CursorExpired(c.clone()))?,
            (None, Some(o)) => o.0 as i64 - 1,
            (None, None) => 0,
        };
        let limit = page.limit.unwrap_or(100) as i64;
        let rows = self
            .client
            .query(
                "select ordinal, id, rev, op, kind, type_scope, type_id, properties::text, metadata::text, \
                        created_at::text, committed_at::text, prev_rev, transaction \
                 from resources where scope = $1 and ordinal > $2 order by ordinal limit $3",
                &[&scope, &after, &limit],
            )
            .await
            .map_err(be)?;
        let mut last_ordinal = after;
        let mut events = Vec::with_capacity(rows.len());
        for row in &rows {
            let ordinal: i64 = row.get(0);
            last_ordinal = ordinal;
            let id: String = row.get(1);
            let rev: String = row.get(2);
            let op_s: String = row.get(3);
            let kind: String = row.get(4);
            let type_scope: Option<String> = row.get(5);
            let type_id: Option<String> = row.get(6);
            let properties: Option<String> = row.get(7);
            let metadata: Option<String> = row.get(8);
            let created_at: String = row.get(9);
            let committed_at: String = row.get(10);
            let prev: Option<String> = row.get(11);
            let txn: String = row.get(12);

            let subject = ResourceId::pinned(Scope::Named(ScopeName(scope.clone().into())), Id(id.into()), Rev(rev.into()));
            let op = match op_s.as_str() {
                "create" => ChangeOp::Create,
                "delete" => ChangeOp::Delete,
                _ => ChangeOp::Update,
            };
            let kind_k = Kind(kind.into());
            let prov = Provenance {
                principals: vec![],
                inception: if op_s == "create" { Inception::Create } else { Inception::Unknown },
                committed_at: Timestamp(committed_at.clone().into()),
                message: None,
                previous_revision: prev.map(|p| Rev(p.into())),
            };
            let (content, top_prov) = if op == ChangeOp::Delete {
                (None, Some(prov)) // tombstone: provenance rides top-level (no post-image)
            } else {
                let rep = Representation::Bead {
                    id: subject.clone(),
                    kind: kind_k.clone(),
                    r#type: ResourceId { scope: scope_from_opt(type_scope), id: Id(type_id.unwrap_or_default().into()), rev: None },
                    created_at: Timestamp(created_at.into()),
                    properties: RawJson(Bytes::from(properties.unwrap_or_default().into_bytes())),
                    metadata: RawJson(Bytes::from(metadata.unwrap_or_default().into_bytes())),
                    provenance: prov, // rides in the post-image
                };
                (Some(ChangeContent::Full { representation: rep }), None)
            };
            events.push(ChangeEvent {
                ordinal: Ordinal(ordinal as u64),
                at: Timestamp(committed_at.into()),
                subject,
                subject_kind: Some(kind_k),
                op,
                content,
                transaction: Transaction(txn.into()),
                cause: None,
                caused_by: None,
                provenance: top_prov,
            });
        }
        let head = (rows.len() as i64) < limit;
        let cursor = Cursor(Bytes::from(last_ordinal.to_string()));
        Ok(BdpResult::ok(events).with_protocol(ProtocolMeta { cursor: Some(cursor), head: Some(head), ..Default::default() }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONN: &str = "host=localhost port=5433 user=postgres password=bdp dbname=bdp";

    fn body(kind: &str, props: &str) -> CreateBody {
        CreateBody {
            kind: Kind(kind.into()),
            r#type: ResourceId::head(Scope::Named(ScopeName("types".into())), Id(kind.into())),
            properties: RawJson(Bytes::from(props.to_string())),
            metadata: RawJson::default(),
        }
    }

    async fn scope() -> PgScope {
        PgScope::connect(CONN, format!("test-{}", Uuid::new_v4())).await.unwrap()
    }

    #[tokio::test]
    async fn put_get_roundtrip() {
        let s = scope().await;
        let id = Id("t1".into());
        let w = s.put(ResourceId::head(Scope::This, id.clone()), body("Task", r#"{"status":"open"}"#)).await.unwrap();
        assert!(w.value.is_some() && !w.not_implemented);
        let got = s.get(&ResourceId::head(Scope::This, id.clone()), None).await.unwrap();
        match got.value.unwrap() {
            Representation::Bead { kind, properties, .. } => {
                assert_eq!(kind.0.as_ref(), "Task");
                assert!(String::from_utf8_lossy(&properties.0).contains("open"));
            }
            _ => panic!("expected a bead"),
        }
    }

    #[tokio::test]
    async fn create_allocates_id_then_resolves() {
        let s = scope().await;
        let w = s.create(None, body("Task", "{}")).await.unwrap();
        let reference = w.value.unwrap();
        // server allocated a non-empty id
        assert!(!reference.id.0.is_empty());
        let got = s.get(&ResourceId::head(Scope::This, reference.id.clone()), None).await.unwrap();
        assert!(matches!(got.value, Some(Representation::Bead { .. })));
    }

    #[tokio::test]
    async fn create_existing_id_is_already_exists() {
        let s = scope().await;
        let id = Id("dup".into());
        s.create(Some(id.clone()), body("Task", "{}")).await.unwrap();
        // re-creating a client-proposed id that already exists is an EXISTENCE conflict (409),
        // not a payload error and not a declared-constraint violation.
        let again = s.create(Some(id.clone()), body("Task", "{}")).await;
        assert!(matches!(again, Err(BdpError::AlreadyExists(_))), "re-create same id -> AlreadyExists; got {again:?}");
    }

    #[tokio::test]
    async fn delete_then_erased() {
        let s = scope().await;
        let id = Id("d1".into());
        s.put(ResourceId::head(Scope::This, id.clone()), body("Task", "{}")).await.unwrap();
        s.delete(ResourceId::head(Scope::This, id.clone()), None).await.unwrap();
        let got = s.get(&ResourceId::head(Scope::This, id.clone()), None).await;
        assert!(matches!(got, Err(BdpError::Erased { .. })), "got {got:?}");
    }

    #[tokio::test]
    async fn resolve_batch_present_absent_erased() {
        let s = scope().await;
        let present = Id("r-present".into());
        let erased = Id("r-erased".into());
        s.put(ResourceId::head(Scope::This, present.clone()), body("Task", r#"{"status":"open"}"#)).await.unwrap();
        s.put(ResourceId::head(Scope::This, erased.clone()), body("Task", "{}")).await.unwrap();
        s.delete(ResourceId::head(Scope::This, erased.clone()), None).await.unwrap();
        // order is preserved; a never-created id resolves Absent (not an error)
        let refs = vec![
            ResourceId::head(Scope::This, present.clone()),
            ResourceId::head(Scope::This, Id("r-missing".into())),
            ResourceId::head(Scope::This, erased.clone()),
        ];
        let v = s.resolve(&refs, None).await.unwrap().value.unwrap();
        assert_eq!(v.len(), 3);
        assert!(matches!(v[0], ResolvedRepresentation::Present(Representation::Bead { .. })), "present; got {:?}", v[0]);
        assert!(matches!(v[1], ResolvedRepresentation::Absent), "absent; got {:?}", v[1]);
        assert!(matches!(v[2], ResolvedRepresentation::Erased(_)), "erased; got {:?}", v[2]);
    }

    #[tokio::test]
    async fn apply_is_atomic() {
        let s = scope().await;
        let good = Id("a-good".into());
        let dup = Id("a-dup".into());
        // pre-create the id the second write will collide on
        s.put(ResourceId::head(Scope::This, dup.clone()), body("Task", "{}")).await.unwrap();
        // a write-set whose SECOND write fails (create of an existing id) must leave the first unwritten
        let writes = vec![
            Write::Put { target: ResourceId::head(Scope::This, good.clone()), body: body("Task", "{}") },
            Write::Create { id: Some(dup.clone()), body: body("Task", "{}") },
        ];
        let r = s.apply(&writes).await;
        assert!(r.is_err(), "apply should fail on the duplicate create");
        let got = s.get(&ResourceId::head(Scope::This, good.clone()), None).await;
        assert!(matches!(got, Err(BdpError::NotFound(_))), "rolled back; got {got:?}");
    }

    #[tokio::test]
    async fn patch_applies_delta_bumps_rev_keeps_kind() {
        let s = scope().await;
        let id = Id("p1".into());
        let r0 = s.put(ResourceId::head(Scope::This, id.clone()), body("Task", r#"{"status":"open","n":1}"#)).await.unwrap().value.unwrap();
        let rev0 = r0.rev.clone().unwrap();
        let patch = JsonPatch(RawJson(Bytes::from(
            r#"[{"op":"replace","path":"/properties/status","value":"closed"},{"op":"add","path":"/properties/assignee","value":"ada"}]"#.as_bytes().to_vec(),
        )));
        let r1 = s.patch(ResourceId::head(Scope::This, id.clone()), patch, None).await.unwrap().value.unwrap();
        assert_ne!(r1.rev.unwrap().0.as_ref(), rev0.0.as_ref(), "patch mints a new rev");
        match s.get(&ResourceId::head(Scope::This, id.clone()), None).await.unwrap().value.unwrap() {
            Representation::Bead { kind, properties, .. } => {
                assert_eq!(kind.0.as_ref(), "Task", "kind carries over");
                let p = String::from_utf8_lossy(&properties.0);
                assert!(p.contains("closed") && p.contains("ada") && p.contains(r#""n""#), "delta applied, untouched field kept: {p}");
            }
            _ => panic!("expected a bead"),
        }
    }

    #[tokio::test]
    async fn patch_if_rev_guards() {
        let s = scope().await;
        let id = Id("p2".into());
        s.put(ResourceId::head(Scope::This, id.clone()), body("Task", r#"{"n":1}"#)).await.unwrap();
        let patch = JsonPatch(RawJson(Bytes::from(r#"[{"op":"replace","path":"/properties/n","value":2}]"#.as_bytes().to_vec())));
        let r = s.patch(ResourceId::head(Scope::This, id.clone()), patch, Some(Rev("stale-rev".into()))).await;
        assert!(matches!(r, Err(BdpError::RevisionMismatch { .. })), "stale if_rev must be rejected; got {r:?}");
    }

    #[tokio::test]
    async fn export_import_roundtrip_set_current() {
        let a = scope().await;
        a.put(ResourceId::head(Scope::This, Id("x".into())), body("Task", r#"{"status":"open"}"#)).await.unwrap();
        a.put(ResourceId::head(Scope::This, Id("y".into())), body("Note", r#"{"text":"hi"}"#)).await.unwrap();

        // export current state: Begin · Record · Record · End(count=2)
        let exp = a.export(&ListFilter::default(), None, false, Page::default()).await.unwrap().value.unwrap();
        assert!(matches!(exp.first(), Some(ExportRecord::Begin(_))), "starts with Begin");
        assert!(matches!(exp.last(), Some(ExportRecord::End(ExportEnd { count })) if *count == 2), "ends with End(2)");
        assert_eq!(exp.iter().filter(|r| matches!(r, ExportRecord::Record(_))).count(), 2);

        // import into a FRESH scope and verify the round-trip
        let b = scope().await;
        let rep = b.import(&exp, ImportStrategy::SetCurrent).await.unwrap();
        assert!(rep.value.is_some() && !rep.not_implemented, "import reported");
        assert_eq!(b.list(&ListFilter::default(), Page::default()).await.unwrap().value.unwrap().len(), 2, "both beads imported");
        match b.get(&ResourceId::head(Scope::This, Id("x".into())), None).await.unwrap().value.unwrap() {
            Representation::Bead { kind, properties, .. } => {
                assert_eq!(kind.0.as_ref(), "Task", "kind survived the round-trip");
                assert!(String::from_utf8_lossy(&properties.0).contains("open"), "properties survived");
            }
            _ => panic!("expected a bead"),
        }
    }

    #[tokio::test]
    async fn export_revisions_includes_history() {
        let s = scope().await;
        let id = ResourceId::head(Scope::This, Id("h".into()));
        s.put(id.clone(), body("Task", r#"{"n":1}"#)).await.unwrap();
        s.put(id.clone(), body("Task", r#"{"n":2}"#)).await.unwrap();
        // current-state export: one record; revisions export: both revisions oldest-first
        let cur = s.export(&ListFilter::default(), None, false, Page::default()).await.unwrap().value.unwrap();
        assert_eq!(cur.iter().filter(|r| matches!(r, ExportRecord::Record(_))).count(), 1);
        let hist = s.export(&ListFilter::default(), None, true, Page::default()).await.unwrap().value.unwrap();
        let recs: Vec<_> = hist.iter().filter_map(|r| if let ExportRecord::Record(Representation::Bead { properties, .. }) = r { Some(String::from_utf8_lossy(&properties.0).into_owned()) } else { None }).collect();
        assert_eq!(recs.len(), 2, "both revisions exported");
        assert!(recs[0].contains("\"n\": 1") || recs[0].contains("\"n\":1"), "oldest first: {:?}", recs);
    }

    #[tokio::test]
    async fn istype_subtype_prefix_performs() {
        let s = scope().await;
        let n = 600usize;
        // half bead/issue/bug (⊑ bead/issue), half bead/task (not) — path-kinds
        let mut writes = Vec::with_capacity(n);
        for i in 0..n {
            let kind = if i % 2 == 0 { "bead/issue/bug" } else { "bead/task" };
            writes.push(Write::Put {
                target: ResourceId::head(Scope::This, Id(format!("k{i}").into())),
                body: body(kind, "{}"),
            });
        }
        s.apply(&writes).await.unwrap();

        // isType(bead/issue, exact:false) = the kind-path PREFIX → every bead/issue/* (indexed range scan)
        let sub = ListFilter(vec![ListCondition::IsType { r#type: RelativeId("bead/issue".into()), exact: false }]);
        let t = std::time::Instant::now();
        let got = s.list(&sub, Page::default()).await.unwrap().value.unwrap();
        let dt = t.elapsed();
        assert_eq!(got.len(), n / 2, "subtype prefix matched every bead/issue/* and no bead/task");

        // exact:true on the leaf matches the leaves; exact:true on the interior path matches nothing stored
        let leaf = ListFilter(vec![ListCondition::IsType { r#type: RelativeId("bead/issue/bug".into()), exact: true }]);
        assert_eq!(s.list(&leaf, Page::default()).await.unwrap().value.unwrap().len(), n / 2, "exact leaf");
        let interior = ListFilter(vec![ListCondition::IsType { r#type: RelativeId("bead/issue".into()), exact: true }]);
        assert_eq!(s.list(&interior, Page::default()).await.unwrap().value.unwrap().len(), 0, "exact interior matches no stored bead");

        println!("isType subtype-prefix over {n} beads: {dt:?}");
        assert!(dt < std::time::Duration::from_millis(500), "indexed prefix scan should be quick; was {dt:?}");
    }

    #[tokio::test]
    async fn list_unadvertised_condition_is_limit_exceeded() {
        let s = scope().await;
        s.put(ResourceId::head(Scope::This, Id("a".into())), body("Task", r#"{"tags":["x"]}"#)).await.unwrap();
        // pg advertises Compare/Matches/Has/Missing/IsType — NOT Contains. A Contains condition is
        // within the advertised `list` op but exceeds its advertised condition set → over-limit
        // (LimitExceeded), not not_implemented and not a generic Unprocessable.
        let filter = ListFilter(vec![ListCondition::Contains {
            field: FieldPath(vec!["properties".into(), "tags".into()]),
            value: RawJson(Bytes::from(b"\"x\"".to_vec())),
        }]);
        let r = s.list(&filter, Page::default()).await;
        assert!(matches!(r, Err(BdpError::LimitExceeded { .. })), "unadvertised condition kind -> LimitExceeded; got {r:?}");
    }

    // --- graph capability: edge derivation + acyclicity on write ---

    /// A bead with a single `dependsOn` ref property.
    fn dep(to: &str) -> CreateBody {
        body("Task", &format!(r#"{{"dependsOn":{{"id":"{to}"}}}}"#))
    }

    #[tokio::test]
    async fn edges_derived_from_ref_property() {
        let s = scope().await;
        s.put(ResourceId::head(Scope::This, Id("A".into())), dep("B")).await.unwrap();
        let edges = s.edges_from("A").await.unwrap();
        assert_eq!(edges, vec![("dependsOn".to_string(), "B".to_string(), "dependsOn".to_string())]);
    }

    #[tokio::test]
    async fn self_loop_rejected() {
        let s = scope().await;
        let r = s.put(ResourceId::head(Scope::This, Id("X".into())), dep("X")).await;
        assert!(matches!(r, Err(BdpError::Conflict(ConstraintViolation::Cycle { .. }))), "got {r:?}");
        // the write rolled back: X was never committed
        let got = s.get(&ResourceId::head(Scope::This, Id("X".into())), None).await;
        assert!(matches!(got, Err(BdpError::NotFound(_))), "got {got:?}");
    }

    #[tokio::test]
    async fn cycle_rejected_and_rolled_back() {
        let s = scope().await;
        s.put(ResourceId::head(Scope::This, Id("A".into())), dep("B")).await.unwrap();
        s.put(ResourceId::head(Scope::This, Id("B".into())), dep("C")).await.unwrap();
        s.put(ResourceId::head(Scope::This, Id("C".into())), body("Task", "{}")).await.unwrap();
        // C -> A would close A -> B -> C -> A
        let r = s.put(ResourceId::head(Scope::This, Id("C".into())), dep("A")).await;
        assert!(matches!(r, Err(BdpError::Conflict(ConstraintViolation::Cycle { .. }))), "got {r:?}");
        // C's failed write rolled back: no edge from C
        assert!(s.edges_from("C").await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn acyclicity_cost_on_a_long_chain() {
        let s = scope().await;
        let n = 200usize;
        for i in 0..n {
            s.put(ResourceId::head(Scope::This, Id(format!("n{i}").into())), dep(&format!("n{}", i + 1)))
                .await
                .unwrap();
        }
        s.put(ResourceId::head(Scope::This, Id(format!("n{n}").into())), body("Task", "{}")).await.unwrap();
        // close the loop: n{n} -> n0 makes the whole chain cyclic
        let t = std::time::Instant::now();
        let r = s.put(ResourceId::head(Scope::This, Id(format!("n{n}").into())), dep("n0")).await;
        let elapsed = t.elapsed();
        assert!(matches!(r, Err(BdpError::Conflict(ConstraintViolation::Cycle { .. }))), "got {r:?}");
        println!("acyclicity: a back-edge over a {n}-deep chain was rejected in {elapsed:?}");
    }

    // --- list: flat-filter discovery over current state ---

    #[tokio::test]
    async fn list_empty_and_compare() {
        let s = scope().await;
        s.put(ResourceId::head(Scope::This, Id("a".into())), body("Task", r#"{"status":"open"}"#)).await.unwrap();
        s.put(ResourceId::head(Scope::This, Id("b".into())), body("Task", r#"{"status":"closed"}"#)).await.unwrap();
        s.put(ResourceId::head(Scope::This, Id("c".into())), body("Task", r#"{"status":"open"}"#)).await.unwrap();
        // empty filter -> all current
        let all = s.list(&ListFilter::default(), Page::default()).await.unwrap().value.unwrap();
        assert_eq!(all.len(), 3);
        assert!(all.iter().all(|r| r.rev.is_some()), "list returns pinned refs");
        // status == "open" -> a, c (ordered by id)
        let f = ListFilter(vec![ListCondition::Compare {
            field: FieldPath(vec!["properties".into(), "status".into()]),
            op: CompareOp::Eq,
            value: RawJson(Bytes::from(r#""open""#.to_string())),
        }]);
        let open: Vec<String> = s.list(&f, Page::default()).await.unwrap().value.unwrap()
            .iter().map(|r| r.id.0.to_string()).collect();
        assert_eq!(open, vec!["a".to_string(), "c".to_string()]);
    }

    #[tokio::test]
    async fn list_has_missing_type_limit() {
        let s = scope().await;
        s.put(ResourceId::head(Scope::This, Id("x".into())), body("Task", r#"{"assignee":"kai"}"#)).await.unwrap();
        s.put(ResourceId::head(Scope::This, Id("y".into())), body("Bug", "{}")).await.unwrap();
        let ids = |v: Vec<ResourceId>| v.iter().map(|r| r.id.0.to_string()).collect::<Vec<_>>();
        let has = ListFilter(vec![ListCondition::Has { field: FieldPath(vec!["properties".into(), "assignee".into()]) }]);
        assert_eq!(ids(s.list(&has, Page::default()).await.unwrap().value.unwrap()), vec!["x".to_string()]);
        let missing = ListFilter(vec![ListCondition::Missing { field: FieldPath(vec!["properties".into(), "assignee".into()]) }]);
        assert_eq!(ids(s.list(&missing, Page::default()).await.unwrap().value.unwrap()), vec!["y".to_string()]);
        let is_bug = ListFilter(vec![ListCondition::IsType { r#type: RelativeId("Bug".into()), exact: false }]);
        assert_eq!(ids(s.list(&is_bug, Page::default()).await.unwrap().value.unwrap()), vec!["y".to_string()]);
        let limited = s.list(&ListFilter::default(), Page { limit: Some(1), ..Default::default() }).await.unwrap().value.unwrap();
        assert_eq!(limited.len(), 1);
    }

    // --- walk: edges-backed traversal (forward/reverse/transitive) ---

    fn sorted_ids(mut v: Vec<ResourceId>) -> Vec<String> {
        v.sort_by(|a, b| a.id.0.cmp(&b.id.0));
        v.iter().map(|r| r.id.0.to_string()).collect()
    }

    #[tokio::test]
    async fn walk_forward_reverse_and_depth() {
        let s = scope().await;
        // chain a -> b -> c -> d (each dependsOn the next)
        for (id, to) in [("a", "b"), ("b", "c"), ("c", "d")] {
            s.put(ResourceId::head(Scope::This, Id(id.into())), dep(to)).await.unwrap();
        }
        s.put(ResourceId::head(Scope::This, Id("d".into())), body("Task", "{}")).await.unwrap();
        let a = ResourceId::head(Scope::This, Id("a".into()));
        let d = ResourceId::head(Scope::This, Id("d".into()));
        // forward transitive closure from a -> b, c, d
        let f = s.walk(&a, Some("dependsOn"), None, Direction::Forward, None).await.unwrap();
        assert_eq!(sorted_ids(f), vec!["b", "c", "d"]);
        // forward depth 1 from a -> b only
        let f1 = s.walk(&a, Some("dependsOn"), None, Direction::Forward, Some(1)).await.unwrap();
        assert_eq!(sorted_ids(f1), vec!["b"]);
        // reverse from d (what leads to d) -> a, b, c
        let r = s.walk(&d, Some("dependsOn"), None, Direction::Reverse, None).await.unwrap();
        assert_eq!(sorted_ids(r), vec!["a", "b", "c"]);
    }

    #[tokio::test]
    async fn walk_cost_on_a_long_chain() {
        let s = scope().await;
        let n = 500usize;
        for i in 0..n {
            s.put(ResourceId::head(Scope::This, Id(format!("n{i}").into())), dep(&format!("n{}", i + 1)))
                .await
                .unwrap();
        }
        s.put(ResourceId::head(Scope::This, Id(format!("n{n}").into())), body("Task", "{}")).await.unwrap();
        let t = std::time::Instant::now();
        let reached = s
            .walk(&ResourceId::head(Scope::This, Id("n0".into())), Some("dependsOn"), None, Direction::Forward, None)
            .await
            .unwrap();
        let elapsed = t.elapsed();
        assert_eq!(reached.len(), n, "closure over a {n}-deep chain reaches n1..n{n}");
        println!("walk: forward transitive closure over a {n}-deep chain = {} nodes in {elapsed:?}", reached.len());
    }

    // --- changes: the changefeed (the append-log tailed by a cursor) ---

    #[tokio::test]
    async fn changes_reads_the_append_log() {
        let s = scope().await;
        s.put(ResourceId::head(Scope::This, Id("x".into())), body("Task", r#"{"n":1}"#)).await.unwrap(); // create
        s.put(ResourceId::head(Scope::This, Id("x".into())), body("Task", r#"{"n":2}"#)).await.unwrap(); // update
        s.put(ResourceId::head(Scope::This, Id("y".into())), body("Task", "{}")).await.unwrap(); // create
        s.delete(ResourceId::head(Scope::This, Id("y".into())), None).await.unwrap(); // delete

        let res = s.changes(Page::default(), None, None).await.unwrap();
        let events = res.value.unwrap();
        assert_eq!(events.len(), 4);
        let ops: Vec<ChangeOp> = events.iter().map(|e| e.op).collect();
        assert_eq!(ops, vec![ChangeOp::Create, ChangeOp::Update, ChangeOp::Create, ChangeOp::Delete]);
        // create carries a full post-image; delete carries top-level provenance, no body
        assert!(matches!(events[0].content, Some(ChangeContent::Full { .. })));
        let del = events.last().unwrap();
        assert!(del.content.is_none() && del.provenance.is_some());
        // cursor + head, and resuming after the cursor yields nothing new
        assert!(res.protocol.cursor.is_some() && res.protocol.head == Some(true));
        let resumed = s.changes(Page { after: res.protocol.cursor.clone(), ..Default::default() }, None, None).await.unwrap();
        assert!(resumed.value.unwrap().is_empty());
    }
}
