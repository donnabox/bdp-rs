//! bdp-dolt — a FOURTH `BdpScope` backend, on **Dolt** (git-for-data: a MySQL-compatible SQL
//! database with native git-like versioning — commits, branches, diffs, merges on the data).
//!
//! ## The research answer this crate exists to find
//! **Dolt backs the BDP revision model AND the changefeed on its NATIVE versioning** (like
//! terminus/fs), NOT on the hand-rolled append-only log postgres uses — and one better than
//! terminus: the commit-metadata gap Tara hit on embedded terminus-store (layers carry no
//! committer/date/message) is CLOSED, because `dolt_log` carries that natively, so provenance
//! rides for free.
//!
//! ### The mapping (every piece prototyped against a real dolt repo)
//! - **Source of truth** is ONE mutable `beads` table (plain upsert/delete). There is **no**
//!   append-only revision log; Dolt's own commit DAG IS the history.
//! - **`Rev` = the Dolt commit hash.** One commit per `apply`, shared by every resource written in
//!   that write-set (exactly as terminus shares one layer name across an apply). Opaque /
//!   equality-only; `(scope,id,rev)` stays unique because the ids differ.
//! - **pinned-rev `get` / time-travel** = `SELECT … FROM beads AS OF '<commit>' WHERE id=?` — native.
//! - **`apply` atomicity** = `START TRANSACTION; <mutations>; COMMIT; CALL DOLT_COMMIT('-Am',msg)`
//!   in ONE `dolt sql` session: a failed statement aborts the whole invocation (clean working tree,
//!   no commit minted), so the write-set is all-or-nothing, and the one commit = one changefeed txn.
//! - **changefeed** = `dolt_diff_beads` (diff_type added/modified/removed → Create/Update/Delete)
//!   joined to `dolt_log` for ordinal + native provenance; the post-image rides inline in the diff's
//!   `to_*` columns, so no second read.
//! - **Erased vs NotFound** — Dolt's current table loses the tombstone on delete, but HISTORY keeps
//!   it: on a HEAD-`get` miss we consult the id's newest diff — `removed` ⇒ `Erased(at)`, none ⇒
//!   `NotFound`. The versioned distinction is recovered from native history with no tombstone row.
//!
//! ## Driver
//! The backend shells out to the `dolt` CLI (`dolt sql -r json`). Rationale: a dependency-free,
//! offline build (no MySQL/sqlx driver is vendored in the cleanroom) that exercises Dolt's native
//! versioning verbs directly. Writes serialize behind a write-mutex. **Honest limitation:** per-op
//! process spawn and single-writer; the production path is `dolt sql-server` + a MySQL driver running
//! the IDENTICAL SQL — the versioning model is unchanged. Nothing advertised here depends on the CLI
//! shape.

#![allow(async_fn_in_trait)]

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use serde_json::Value;
use tokio::process::Command;
use tokio::sync::Mutex;
use uuid::Uuid;

use bdp_primitives::*;

// =============================================================================
// DoltScope
// =============================================================================

/// A `BdpScope` backed by a local Dolt data repository (a directory). One repo = one scope.
pub struct DoltScope {
    /// Absolute path to the dolt repository directory.
    dir: PathBuf,
    /// The `dolt` binary (PATH name or absolute path).
    bin: String,
    /// Logical scope name this repo serves (reported on returned refs' `Named` scope is avoided;
    /// we preserve the caller's `Scope::This`, like terminus).
    #[allow(dead_code)]
    scope_name: String,
    /// Serializes writes so the read-validate-then-commit sequence of an `apply` is not interleaved
    /// (single-writer; the prod sql-server path would use real SQL isolation instead).
    write_lock: Mutex<()>,
}

fn be<E: std::fmt::Display>(e: E) -> BdpError {
    BdpError::Backend(e.to_string())
}

impl DoltScope {
    /// Open (creating + `dolt init` if needed) a repo at `dir`, bound to `scope_name`, and ensure
    /// the `beads` table exists (committed as its own schema commit on first open).
    pub async fn open(dir: impl Into<PathBuf>, scope_name: impl Into<String>) -> Result<Self, BdpError> {
        let dir = dir.into();
        let bin = std::env::var("DOLT_BIN").unwrap_or_else(|_| "dolt".to_string());
        std::fs::create_dir_all(&dir).map_err(be)?;
        let s = Self { dir, bin, scope_name: scope_name.into(), write_lock: Mutex::new(()) };
        s.ensure_repo().await?;
        Ok(s)
    }

    async fn ensure_repo(&self) -> Result<(), BdpError> {
        // `dolt init` is a no-op error ("already initialized") if the repo exists; tolerate it.
        if !self.dir.join(".dolt").exists() {
            let out = Command::new(&self.bin)
                .arg("init")
                .current_dir(&self.dir)
                .output()
                .await
                .map_err(|e| BdpError::Backend(format!("spawn `dolt init`: {e}")))?;
            if !out.status.success() {
                let err = String::from_utf8_lossy(&out.stderr);
                if !err.contains("already") {
                    return Err(BdpError::Backend(format!("dolt init: {err}")));
                }
            }
        }
        // Create the current-state table + commit the schema (idempotent).
        let exists = self
            .sql_rows(
                "SELECT table_name FROM information_schema.tables \
                 WHERE table_schema = DATABASE() AND table_name = 'beads'",
            )
            .await?;
        if exists.is_empty() {
            // Two tables: the current-state `beads`, and `edges` — the derived projection of every
            // ref-property, re-derived inside each `apply` commit (model §5) and the substrate for
            // the acyclicity check (§6) + `walk`. Single repo ⇒ edges carry no `scope` column.
            self.sql_script(
                "CREATE TABLE beads (\
                    id VARCHAR(255) PRIMARY KEY, \
                    kind VARCHAR(255) NOT NULL, \
                    type_scope VARCHAR(255) NULL, \
                    type_id VARCHAR(255) NULL, \
                    props JSON NOT NULL, \
                    metadata JSON NOT NULL, \
                    created_at VARCHAR(64) NOT NULL); \
                 CREATE TABLE edges (\
                    from_id VARCHAR(255) NOT NULL, \
                    fromprop VARCHAR(255) NOT NULL, \
                    to_scope VARCHAR(255) NULL, \
                    to_id VARCHAR(255) NOT NULL, \
                    idx INT NULL, \
                    family VARCHAR(255) NOT NULL, \
                    PRIMARY KEY (from_id, fromprop, to_id)); \
                 CALL DOLT_COMMIT('-A', '-m', 'bdp: init beads + edges schema');",
            )
            .await?;
        }
        Ok(())
    }

    // ---- dolt CLI plumbing --------------------------------------------------

    /// Run a read query and return its rows (`dolt sql -r json`, parsing `{"rows":[...]}`).
    async fn sql_rows(&self, query: &str) -> Result<Vec<Value>, BdpError> {
        let out = Command::new(&self.bin)
            .args(["sql", "-r", "json", "-q", query])
            .current_dir(&self.dir)
            .stdin(Stdio::null())
            .output()
            .await
            .map_err(|e| BdpError::Backend(format!("spawn `dolt sql`: {e}")))?;
        if !out.status.success() {
            return Err(BdpError::Backend(format!("dolt sql: {}", String::from_utf8_lossy(&out.stderr).trim())));
        }
        let text = String::from_utf8_lossy(&out.stdout);
        let text = text.trim();
        if text.is_empty() {
            return Ok(Vec::new());
        }
        let v: Value = serde_json::from_str(text)
            .map_err(|e| BdpError::Backend(format!("dolt json parse: {e}: {text}")))?;
        match v.get("rows") {
            Some(Value::Array(rows)) => Ok(rows.clone()),
            _ => Ok(Vec::new()),
        }
    }

    /// Run a multi-statement write script (no structured output needed); map failure to `Backend`.
    async fn sql_script(&self, script: &str) -> Result<(), BdpError> {
        let out = Command::new(&self.bin)
            .args(["sql", "-q", script])
            .current_dir(&self.dir)
            .stdin(Stdio::null())
            .output()
            .await
            .map_err(|e| BdpError::Backend(format!("spawn `dolt sql`: {e}")))?;
        if !out.status.success() {
            return Err(BdpError::Backend(format!("dolt sql: {}", String::from_utf8_lossy(&out.stderr).trim())));
        }
        Ok(())
    }

    async fn head_hash(&self) -> Result<String, BdpError> {
        let rows = self.sql_rows("SELECT hashof('HEAD') AS h").await?;
        rows.first()
            .and_then(|r| r.get("h"))
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| BdpError::Backend("could not read HEAD hash".into()))
    }

    /// The commit that last modified `id` (its "current revision"), or `None` if it has no history.
    /// This is what a HEAD `get` reports and what `if_rev` compares against — consistent with the
    /// commit hash a write returns (shared across an apply, like terminus's layer name).
    async fn last_rev_of(&self, id: &str) -> Result<Option<String>, BdpError> {
        let q = format!(
            "SELECT to_commit AS c FROM dolt_diff_beads WHERE to_id = {id} OR from_id = {id} \
             ORDER BY to_commit_date DESC LIMIT 1",
            id = sql_str(id)
        );
        let rows = self.sql_rows(&q).await?;
        Ok(rows.first().and_then(|r| r.get("c")).and_then(Value::as_str).map(str::to_string))
    }

    /// The newest diff `diff_type` for `id` ("added"/"modified"/"removed"), with the commit it
    /// happened at. Used to recover Erased-vs-NotFound when the current table has no row.
    async fn last_diff_of(&self, id: &str) -> Result<Option<(String, String)>, BdpError> {
        let q = format!(
            "SELECT diff_type AS d, to_commit AS c FROM dolt_diff_beads \
             WHERE to_id = {id} OR from_id = {id} ORDER BY to_commit_date DESC LIMIT 1",
            id = sql_str(id)
        );
        let rows = self.sql_rows(&q).await?;
        Ok(rows.first().map(|r| {
            let d = r.get("d").and_then(Value::as_str).unwrap_or("").to_string();
            let c = r.get("c").and_then(Value::as_str).unwrap_or("").to_string();
            (d, c)
        }))
    }

    /// Read a bead's current committed state (overlay-free) from HEAD or a pinned commit.
    async fn read_state(&self, id: &str, rev: Option<&str>) -> Result<Option<RowState>, BdpError> {
        let as_of = match rev {
            Some(r) => format!(" AS OF {}", sql_str(r)),
            None => String::new(),
        };
        let q = format!(
            "SELECT kind, type_scope, type_id, props, metadata, created_at \
             FROM beads{as_of} WHERE id = {id}",
            id = sql_str(id)
        );
        let rows = self.sql_rows(&q).await?;
        Ok(rows.into_iter().next().map(|r| RowState {
            kind: jget_str(&r, "kind"),
            type_scope: r.get("type_scope").and_then(Value::as_str).map(str::to_string),
            type_id: r.get("type_id").and_then(Value::as_str).map(str::to_string),
            props: json_field_text(&r, "props"),
            metadata: json_field_text(&r, "metadata"),
            created_at: jget_str(&r, "created_at"),
        }))
    }

    // ---- the atomic write-set ----------------------------------------------

    /// Apply a write-set as ONE dolt commit. Validates every write against committed state plus an
    /// in-set overlay (so create-then-patch within a set sees the earlier write), builds one SQL
    /// script, runs it all-or-nothing, then returns the new commit hash as the pinned rev for each.
    async fn commit(&self, writes: &[Write]) -> Result<Vec<ResourceId>, BdpError> {
        let _guard = self.write_lock.lock().await;

        let mut stmts: Vec<String> = Vec::new();
        let mut ids: Vec<(Scope, Id)> = Vec::with_capacity(writes.len());
        // (holder, family) pairs to test for a cycle once the edges are staged.
        let mut checks: Vec<(String, String)> = Vec::new();
        // Overlay of in-set effects, keyed by id string: Some(state) = present, None = deleted.
        let mut overlay: HashMap<String, Option<RowState>> = HashMap::new();

        for w in writes {
            let planned = self.plan_write(w, &mut overlay).await?;
            stmts.extend(planned.stmts);
            checks.extend(planned.checks);
            ids.push((planned.scope, planned.id));
        }

        // Phase 1 — stage the bead mutations + re-derived edges into the WORKING SET (SQL-atomic,
        // but NOT yet a dolt commit). Dolt's working-set/commit split is what lets us check the
        // projection before sealing history. A failed statement aborts the whole invocation, leaving
        // the tree clean (verified), so nothing is staged on error.
        let stage = format!("START TRANSACTION;\n{}\nCOMMIT;", stmts.join("\n"));
        self.sql_script(&stage).await?;

        // Phase 2 — acyclicity on write (model §6): for each touched (holder, family), does the
        // holder reach itself? A recursive CTE over the staged edges. If so, DISCARD the working set
        // (`DOLT_RESET --hard`) and report the cycle — the whole write-set rolls back, no commit.
        for (holder, family) in &checks {
            if self.reaches_self(holder, family).await? {
                let _ = self.sql_script("CALL DOLT_RESET('--hard');").await;
                let node = ResourceId::head(Scope::This, Id(holder.clone().into()));
                return Err(BdpError::Conflict(ConstraintViolation::Cycle {
                    family: family.clone(),
                    from: node.clone(),
                    to: node,
                }));
            }
        }

        // Phase 3 — seal the staged working set as ONE dolt commit (= one changefeed transaction).
        // `--allow-empty` so every apply mints a rev even when the diff is empty (an idempotent
        // delete, an identical put) — matching pg's "every write is a new revision".
        let msg = format!("bdp: apply {} write(s)", writes.len());
        self.sql_script(&format!("CALL DOLT_COMMIT('-A', '--allow-empty', '-m', {});", sql_str(&msg)))
            .await?;

        let rev = self.head_hash().await?;
        Ok(ids
            .into_iter()
            .map(|(scope, id)| ResourceId::pinned(scope, id, Rev(rev.clone().into())))
            .collect())
    }

    /// Family-scoped reachability: can `holder` reach itself following `family` edges? (A cycle.)
    /// One recursive CTE over the (staged) `edges` projection — the MySQL-8 port of pg's check.
    async fn reaches_self(&self, holder: &str, family: &str) -> Result<bool, BdpError> {
        let q = format!(
            "WITH RECURSIVE reach(node) AS ( \
                SELECT to_id FROM edges WHERE from_id = {h} AND family = {f} \
                UNION \
                SELECT e.to_id FROM edges e JOIN reach r ON e.from_id = r.node WHERE e.family = {f} \
             ) SELECT 1 AS hit FROM reach WHERE node = {h} LIMIT 1",
            h = sql_str(holder),
            f = sql_str(family)
        );
        Ok(!self.sql_rows(&q).await?.is_empty())
    }

    /// walk — the edges-backed traversal (the BDPAst walk-op lowering target). From `from`, follow
    /// the relationship (filtered by `prop` and/or `family`) in `direction`, up to `depth` hops
    /// (None = full transitive closure), returning the reachable ids. One recursive CTE; forward
    /// pivots from→to, reverse to→from. Mirrors pg's `walk` (single-repo ⇒ no scope filter).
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
        let from_id = from.id.0.to_string();
        let prop_s = prop.unwrap_or("");
        let fam_s = family.unwrap_or("");
        let (seed_key, seed_val, step_join, step_val) = match direction {
            Direction::Forward => ("from_id", "to_id", "e.from_id = r.node", "e.to_id"),
            Direction::Reverse => ("to_id", "from_id", "e.to_id = r.node", "e.from_id"),
        };
        // An empty prop/family literal disables that side of the filter; the recursive step re-applies
        // the same relationship filter so a walk stays within one relationship family.
        let (pf, ff) = (sql_str(prop_s), sql_str(fam_s));
        let depth_clause = match depth {
            Some(d) => format!(" AND r.d < {d}"),
            None => String::new(),
        };
        let q = format!(
            "WITH RECURSIVE reach(node, d) AS ( \
                SELECT {seed_val}, 1 FROM edges \
                  WHERE {seed_key} = {from} AND ({pf} = '' OR fromprop = {pf}) AND ({ff} = '' OR family = {ff}) \
                UNION \
                SELECT {step_val}, r.d + 1 FROM edges e JOIN reach r ON {step_join} \
                  WHERE ({pf} = '' OR e.fromprop = {pf}) AND ({ff} = '' OR e.family = {ff}){depth_clause} \
             ) SELECT DISTINCT node FROM reach",
            from = sql_str(&from_id)
        );
        let rows = self.sql_rows(&q).await?;
        Ok(rows
            .iter()
            .filter_map(|r| r.get("node").and_then(Value::as_str))
            .map(|id| ResourceId::head(Scope::This, Id(id.into())))
            .collect())
    }

    /// Test/inspection hook: the current derived edges for a holder as (fromprop, to_id, family).
    #[doc(hidden)]
    pub async fn edges_from(&self, id: &str) -> Result<Vec<(String, String, String)>, BdpError> {
        let q = format!(
            "SELECT fromprop, to_id, family FROM edges WHERE from_id = {} ORDER BY fromprop, to_id",
            sql_str(id)
        );
        let rows = self.sql_rows(&q).await?;
        Ok(rows
            .iter()
            .map(|r| (jget_str(r, "fromprop"), jget_str(r, "to_id"), jget_str(r, "family")))
            .collect())
    }

    /// Validate one write and return its plan (returned-scope, id, the SQL statements, and the
    /// (holder, family) cycle-checks its new edges imply), updating the in-set overlay so subsequent
    /// writes in the same set see its effect. Create/put/patch re-derive the holder's edges; delete
    /// drops them.
    async fn plan_write(
        &self,
        w: &Write,
        overlay: &mut HashMap<String, Option<RowState>>,
    ) -> Result<Planned, BdpError> {
        match w {
            Write::Create { id, body } => {
                let id_s = id.clone().map(|i| i.0.to_string()).unwrap_or_else(|| Uuid::new_v4().to_string());
                // Create-of-an-existing-id is an EXISTENCE conflict (Lydia §72): a distinct 409
                // `already-exists`, NOT a payload error and NOT a declared-constraint violation.
                // Only a caller-supplied id can collide — a generated uuid is fresh (mirrors pg).
                if id.is_some() && self.state_in(&id_s, overlay).await?.is_some() {
                    return Err(BdpError::AlreadyExists(ResourceId::head(
                        Scope::This,
                        Id(id_s.clone().into()),
                    )));
                }
                let created_at = now_rfc3339();
                let st = RowState::from_body(body, &created_at);
                let (estmts, checks) = edge_plan(&id_s, &st.props);
                let mut stmts = vec![upsert_stmt(&id_s, &st)];
                stmts.extend(estmts);
                overlay.insert(id_s.clone(), Some(st));
                Ok(Planned { scope: Scope::This, id: Id(id_s.into()), stmts, checks })
            }
            Write::Put { target, body } => {
                let id_s = target.id.0.to_string();
                // Full-state upsert: preserve created_at if the resource currently exists.
                let created_at = match self.state_in(&id_s, overlay).await? {
                    Some(prev) => prev.created_at,
                    None => now_rfc3339(),
                };
                let st = RowState::from_body(body, &created_at);
                let (estmts, checks) = edge_plan(&id_s, &st.props);
                let mut stmts = vec![upsert_stmt(&id_s, &st)];
                stmts.extend(estmts);
                overlay.insert(id_s.clone(), Some(st));
                Ok(Planned { scope: target.scope.clone(), id: target.id.clone(), stmts, checks })
            }
            Write::Delete { target, if_rev } => {
                let id_s = target.id.0.to_string();
                if let Some(want) = if_rev {
                    self.check_if_rev(&id_s, want, overlay).await?;
                }
                // Idempotent tombstone: drop the row (no-op if absent) and its edges. The apply still
                // mints a rev via `--allow-empty` even when nothing changed.
                let stmts = vec![
                    format!("DELETE FROM beads WHERE id = {};", sql_str(&id_s)),
                    format!("DELETE FROM edges WHERE from_id = {};", sql_str(&id_s)),
                ];
                overlay.insert(id_s, None);
                Ok(Planned { scope: target.scope.clone(), id: target.id.clone(), stmts, checks: vec![] })
            }
            Write::Patch { target, patch, if_rev } => {
                let id_s = target.id.0.to_string();
                if let Some(want) = if_rev {
                    self.check_if_rev(&id_s, want, overlay).await?;
                }
                let cur = match self.state_in(&id_s, overlay).await? {
                    Some(st) => st,
                    None => {
                        // Distinguish erased (tombstoned) from never-existed, like pg.
                        return match self.last_diff_of(&id_s).await? {
                            Some((d, at)) if d == "removed" => {
                                Err(BdpError::Erased { id: target.clone(), at: Rev(at.into()) })
                            }
                            _ => Err(BdpError::NotFound(target.clone())),
                        };
                    }
                };
                // Apply the RFC 6902 delta over a PRE-0.2.3 {properties, metadata} doc. This is no
                // longer the shape pg/fs/inmem use — they moved to the root-addressed
                // {body, metadata, type, authority} and to apply_representation_patch, which
                // refuses the read-only envelope. This backend is pre-0.2.2 and out of the
                // conformance grid; porting it brings the 0.2.3 shape and that guard with it.
                let props_v: Value = serde_json::from_str(&cur.props)
                    .map_err(|e| BdpError::Unprocessable(format!("patch: current properties not json: {e}")))?;
                let meta_v: Value = serde_json::from_str(&cur.metadata)
                    .map_err(|e| BdpError::Unprocessable(format!("patch: current metadata not json: {e}")))?;
                let mut doc = serde_json::json!({ "properties": props_v, "metadata": meta_v });
                let patch_v: Value = serde_json::from_slice(patch.0 .0.as_ref())
                    .map_err(|e| BdpError::Unprocessable(format!("patch: patch document not json: {e}")))?;
                bdp_jsonpatch::apply_patch(&mut doc, &patch_v).map_err(BdpError::Unprocessable)?;
                let props_s = serde_json::to_string(doc.get("properties").unwrap_or(&Value::Null))
                    .map_err(|e| BdpError::Unprocessable(e.to_string()))?;
                let meta_s = serde_json::to_string(doc.get("metadata").unwrap_or(&Value::Null))
                    .map_err(|e| BdpError::Unprocessable(e.to_string()))?;
                let st = RowState {
                    kind: cur.kind,
                    type_scope: cur.type_scope,
                    type_id: cur.type_id,
                    props: props_s,
                    metadata: meta_s,
                    created_at: cur.created_at,
                };
                let (estmts, checks) = edge_plan(&id_s, &st.props);
                let mut stmts = vec![upsert_stmt(&id_s, &st)];
                stmts.extend(estmts);
                overlay.insert(id_s, Some(st));
                Ok(Planned { scope: target.scope.clone(), id: target.id.clone(), stmts, checks })
            }
        }
    }

    /// Current state for `id`, consulting the in-set overlay first (so writes within one apply are
    /// visible to later writes), then committed HEAD.
    async fn state_in(
        &self,
        id: &str,
        overlay: &HashMap<String, Option<RowState>>,
    ) -> Result<Option<RowState>, BdpError> {
        if let Some(entry) = overlay.get(id) {
            return Ok(entry.clone());
        }
        self.read_state(id, None).await
    }

    /// `if_rev` precondition: the resource's current revision (its last-modifying commit) must equal
    /// `want`, else `RevisionMismatch`. A resource touched earlier in THIS set has no committed rev
    /// yet, so the guard is evaluated against pre-apply committed state (documented limitation).
    async fn check_if_rev(
        &self,
        id: &str,
        want: &Rev,
        overlay: &HashMap<String, Option<RowState>>,
    ) -> Result<(), BdpError> {
        // If it was deleted earlier in this set, treat as gone.
        if matches!(overlay.get(id), Some(None)) {
            return Err(BdpError::RevisionMismatch {
                id: ResourceId::head(Scope::This, Id(id.into())),
                expected: want.clone(),
                found: None,
            });
        }
        let found = self.last_rev_of(id).await?;
        if found.as_deref() != Some(want.0.as_ref()) {
            return Err(BdpError::RevisionMismatch {
                id: ResourceId::head(Scope::This, Id(id.into())),
                expected: want.clone(),
                found: found.map(|f| Rev(f.into())),
            });
        }
        Ok(())
    }
}

// =============================================================================
// Row state <-> bead
// =============================================================================

/// The current-table columns for one bead (JSON blobs held as text).
#[derive(Clone, Debug)]
struct RowState {
    kind: String,
    type_scope: Option<String>,
    type_id: Option<String>,
    props: String,
    metadata: String,
    created_at: String,
}

impl RowState {
    fn from_body(body: &CreateBody, created_at: &str) -> Self {
        let (type_scope, type_id) = ref_parts(&body.r#type);
        RowState {
            kind: body.kind.0.to_string(),
            type_scope,
            type_id,
            props: json_text(&body.properties),
            metadata: json_text(&body.metadata),
            created_at: created_at.to_string(),
        }
    }

    fn into_bead(self, id: &ResourceId, read_rev: &str) -> Representation {
        Representation::Bead {
            id: ResourceId::pinned(id.scope.clone(), id.id.clone(), Rev(read_rev.into())),
            kind: Kind(self.kind.into()),
            r#type: ResourceId {
                scope: scope_from_opt(self.type_scope),
                id: Id(self.type_id.unwrap_or_default().into()),
                rev: None,
            },
            created_at: Timestamp(self.created_at.into()),
            properties: RawJson(Bytes::from(self.props.into_bytes())),
            metadata: RawJson(Bytes::from(self.metadata.into_bytes())),
            provenance: Provenance {
                principals: vec![],
                inception: Inception::Unknown,
                committed_at: Timestamp(Arc::from("")),
                message: None,
                previous_revision: None,
            },
        }
    }
}

/// The MySQL upsert for a full-state write (`INSERT … ON DUPLICATE KEY UPDATE …`).
fn upsert_stmt(id: &str, st: &RowState) -> String {
    format!(
        "INSERT INTO beads (id, kind, type_scope, type_id, props, metadata, created_at) \
         VALUES ({id}, {kind}, {ts}, {ti}, {props}, {meta}, {ca}) \
         ON DUPLICATE KEY UPDATE kind={kind}, type_scope={ts}, type_id={ti}, \
             props={props}, metadata={meta}, created_at={ca};",
        id = sql_str(id),
        kind = sql_str(&st.kind),
        ts = sql_opt(&st.type_scope),
        ti = sql_opt(&st.type_id),
        props = sql_str(&st.props),
        meta = sql_str(&st.metadata),
        ca = sql_str(&st.created_at),
    )
}

/// The plan for one write: where it lands, its SQL statements, and the (holder, family) cycle
/// checks its re-derived edges imply.
struct Planned {
    scope: Scope,
    id: Id,
    stmts: Vec<String>,
    checks: Vec<(String, String)>,
}

/// Traversal direction for `walk` — the SQL pivot: forward follows from→to, reverse to→from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Forward,
    Reverse,
}

/// A derived edge — the runtime form of one `edges` row.
struct Edge {
    fromprop: String,
    to_scope: Option<String>,
    to_id: String,
    idx: Option<i32>,
    family: String,
}

/// Build the edge-projection statements for a holder (delete-then-insert = the "current" projection)
/// plus the distinct (holder, family) pairs to cycle-check. `props` is the holder's new properties.
fn edge_plan(holder: &str, props: &str) -> (Vec<String>, Vec<(String, String)>) {
    let edges = derive_edges(props);
    let mut stmts = vec![format!("DELETE FROM edges WHERE from_id = {};", sql_str(holder))];
    let mut families: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for e in &edges {
        stmts.push(format!(
            "INSERT INTO edges (from_id, fromprop, to_scope, to_id, idx, family) \
             VALUES ({fi}, {fp}, {ts}, {ti}, {idx}, {fam});",
            fi = sql_str(holder),
            fp = sql_str(&e.fromprop),
            ts = sql_opt(&e.to_scope),
            ti = sql_str(&e.to_id),
            idx = e.idx.map(|i| i.to_string()).unwrap_or_else(|| "NULL".to_string()),
            fam = sql_str(&e.family),
        ));
        families.insert(e.family.clone());
    }
    let checks = families.into_iter().map(|f| (holder.to_string(), f)).collect();
    (stmts, checks)
}

/// Re-derive a bead's ref-property edges from its `properties`. A ref is a natural-JSON object with
/// a string `id` (optional `scope`). A top-level ref property → one edge; an array of refs → one
/// edge per element (carrying `idx`). `family` defaults to the property name. Deduped on
/// (fromprop, to_id). Mirrors pg's `derive_edges`.
fn derive_edges(props: &str) -> Vec<Edge> {
    let v: Value = serde_json::from_str(props).unwrap_or(Value::Null);
    let mut out: Vec<Edge> = Vec::new();
    let mut seen: std::collections::BTreeSet<(String, String)> = std::collections::BTreeSet::new();
    if let Value::Object(map) = v {
        for (k, val) in map {
            match &val {
                Value::Object(_) => {
                    if let Some(e) = as_ref(&k, &val, None) {
                        if seen.insert((e.fromprop.clone(), e.to_id.clone())) {
                            out.push(e);
                        }
                    }
                }
                Value::Array(arr) => {
                    for (i, el) in arr.iter().enumerate() {
                        if let Some(e) = as_ref(&k, el, Some(i as i32)) {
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

fn as_ref(prop: &str, val: &Value, idx: Option<i32>) -> Option<Edge> {
    let obj = val.as_object()?;
    let id = obj.get("id")?.as_str()?;
    let to_scope = obj.get("scope").and_then(|s| s.as_str()).map(str::to_string);
    Some(Edge { fromprop: prop.to_string(), to_scope, to_id: id.to_string(), idx, family: prop.to_string() })
}

// =============================================================================
// Helpers
// =============================================================================

/// MySQL string literal with backslash + quote escaping (Dolt treats `\` as an escape char).
fn sql_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\'' => out.push_str("\\'"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\0' => out.push_str("\\0"),
            _ => out.push(c),
        }
    }
    out.push('\'');
    out
}

fn sql_opt(s: &Option<String>) -> String {
    match s {
        Some(v) => sql_str(v),
        None => "NULL".to_string(),
    }
}

/// A `ResourceId` (a ref target) -> (scope, id) columns, mirroring pg's `ref_parts`.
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

/// Raw JSON bytes -> a storable JSON text (`{}` for empty), for a JSON column literal.
fn json_text(r: &RawJson) -> String {
    if r.0.is_empty() {
        "{}".to_string()
    } else {
        String::from_utf8_lossy(&r.0).to_string()
    }
}

/// A `dolt -r json` field that is itself JSON (object/array/scalar) -> its text form. `dolt`
/// returns JSON columns as nested JSON, so re-serialize; a string field is returned as-is.
fn json_field_text(row: &Value, key: &str) -> String {
    match row.get(key) {
        Some(Value::String(s)) => s.clone(),
        Some(v) => v.to_string(),
        None => "{}".to_string(),
    }
}

fn jget_str(row: &Value, key: &str) -> String {
    row.get(key).and_then(Value::as_str).unwrap_or("").to_string()
}

fn one(r: ResourceId) -> BdpResult<ResourceId> {
    let rev = r.rev.clone();
    BdpResult::ok(r).with_protocol(ProtocolMeta { rev, ..Default::default() })
}

/// A `FieldPath` -> (JSON column, MySQL JSON path). First segment selects the column
/// (`properties`/`metadata` → `props`/`metadata`); the rest is the JSON path, each segment quoted so
/// a dotted key stays one segment.
fn json_path(field: &FieldPath) -> (&'static str, String) {
    let segs = &field.0;
    let (col, rest): (&'static str, &[String]) = match segs.first().map(String::as_str) {
        Some("metadata") => ("metadata", &segs[1..]),
        Some("properties") => ("props", &segs[1..]),
        _ => ("props", &segs[..]),
    };
    let mut path = String::from("$");
    for seg in rest {
        path.push('.');
        path.push('"');
        path.push_str(&seg.replace('"', "\\\""));
        path.push('"');
    }
    (col, path)
}

/// A JSON value -> the unquoted scalar text `->>'$...'` yields (string stays unquoted).
fn json_scalar_text(v: &RawJson) -> String {
    match serde_json::from_slice::<Value>(&v.0) {
        Ok(Value::String(s)) => s,
        Ok(Value::Null) => String::new(),
        Ok(other) => other.to_string(),
        Err(_) => String::from_utf8_lossy(&v.0).to_string(),
    }
}

/// Lower one `ListCondition` to a MySQL predicate over the current `beads` row.
fn list_condition_sql(cond: &ListCondition) -> Result<String, BdpError> {
    Ok(match cond {
        ListCondition::Compare { field, op, value } => {
            let (col, path) = json_path(field);
            let sqlop = match op {
                CompareOp::Eq => "=",
                CompareOp::Ne => "<>",
                CompareOp::Lt => "<",
                CompareOp::Le => "<=",
                CompareOp::Gt => ">",
                CompareOp::Ge => ">=",
                CompareOp::In => return Err(BdpError::Unprocessable("list: `in` not wired".into())),
            };
            format!("({col}->>{path}) {sqlop} {v}", path = sql_str(&path), v = sql_str(&json_scalar_text(value)))
        }
        ListCondition::Matches { field, pattern, using } => {
            let (col, path) = json_path(field);
            match using {
                MatchKind::Substring => format!(
                    "({col}->>{path}) LIKE {pat}",
                    path = sql_str(&path),
                    pat = sql_str(&format!("%{pattern}%"))
                ),
                MatchKind::Regex => format!(
                    "({col}->>{path}) REGEXP {pat}",
                    path = sql_str(&path),
                    pat = sql_str(pattern)
                ),
                MatchKind::Glob => return Err(BdpError::Unprocessable("list: glob match not wired".into())),
            }
        }
        ListCondition::Has { field } => {
            let (col, path) = json_path(field);
            format!("({col}->>{path}) IS NOT NULL", path = sql_str(&path))
        }
        ListCondition::Missing { field } => {
            let (col, path) = json_path(field);
            format!("({col}->>{path}) IS NULL", path = sql_str(&path))
        }
        ListCondition::IsType { r#type, .. } => format!("kind = {}", sql_str(&r#type.0)),
        // An advertised `list` op given a condition KIND beyond its advertised set
        // (dolt advertises Compare/Matches/Has/Missing/IsType) is refused. Mirrors pg.
        //
        // In vocabulary and unsupported: `ListCaps.conditions` advertises the kind set, so a kind
        // outside it is an advertised-false OPTION, which #466 puts at `invalid-parameter` --
        // `malformed-request` is for an input the operation does not have. Not past a bound either,
        // so not 422 (ea2495c6 + ae703386, PR #460; PR #466 merged at `bf3b6b67`).
        other => return Err(BdpError::InvalidParameter {
            param: "where".into(),
            detail: format!("condition kind not in the advertised set: {other:?}. Omit the condition."),
        }),
    })
}

/// A valid RFC-3339 UTC timestamp, hand-rolled (no date dependency). (Lifted from terminus.)
fn now_rfc3339() -> String {
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    let days = secs.div_euclid(86_400);
    let tod = secs.rem_euclid(86_400);
    let (h, m, s) = (tod / 3600, (tod % 3600) / 60, tod % 60);
    let (y, mo, d) = civil_from_days(days);
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{m:02}:{s:02}Z")
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

// =============================================================================
// BdpScope impl
// =============================================================================

impl BdpScope for DoltScope {
    fn capabilities(&self) -> Vec<PrimitiveCapabilities> {
        // Versioned backend (NO Unversioned): native commit-hash revs, AS OF time-travel, and a
        // history-derived changefeed. Apply{acyclicity:true} — the `edges` projection is re-derived
        // inside each apply commit and a recursive-CTE cycle check gates the write (model §5/§6).
        vec![
            PrimitiveCapabilities::Get(GetCaps { selector: false }),
            PrimitiveCapabilities::Resolve(ResolveCaps { selector: false, max_batch: None }),
            PrimitiveCapabilities::Create(CreateCaps { server_allocates_id: true, client_proposed_id: true, idempotency_key: false }),
            PrimitiveCapabilities::Put(PutCaps {}),
            PrimitiveCapabilities::Patch(PatchCaps { if_match: true }),
            PrimitiveCapabilities::Delete(DeleteCaps { if_match: true }),
            PrimitiveCapabilities::Apply(ApplyCaps { max_writes: None, acyclicity: true }),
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
            PrimitiveCapabilities::Changes(ChangesCaps { sse: false, jsonl: false, filter: false, selector: false }),
        ]
    }

    async fn get(&self, r: &ResourceId, _selector: Option<&Selector>) -> Result<BdpResult<Representation>, BdpError> {
        let id = r.id.0.to_string();
        let rev = r.rev.as_ref().map(|v| v.0.to_string());
        match self.read_state(&id, rev.as_deref()).await? {
            Some(st) => {
                // HEAD read: report the resource's last-modifying commit (consistent with write
                // returns + if_rev). Pinned read: report the pinned commit it was read at.
                let read_rev = match &rev {
                    Some(c) => c.clone(),
                    None => self.last_rev_of(&id).await?.unwrap_or_else(|| "".to_string()),
                };
                let rep = st.into_bead(r, &read_rev);
                Ok(BdpResult::ok(rep).with_protocol(ProtocolMeta { rev: Some(Rev(read_rev.into())), ..Default::default() }))
            }
            None => {
                if rev.is_some() {
                    // Asked for a specific revision that has no such row.
                    return Err(BdpError::NotFound(r.clone()));
                }
                // No current row: recover Erased (tombstoned) vs NotFound from native history.
                match self.last_diff_of(&id).await? {
                    Some((d, at)) if d == "removed" => Err(BdpError::Erased { id: r.clone(), at: Rev(at.into()) }),
                    _ => Err(BdpError::NotFound(r.clone())),
                }
            }
        }
    }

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

    async fn apply(&self, writes: &[Write]) -> Result<BdpResult<Vec<ResourceId>>, BdpError> {
        let rs = self.commit(writes).await?;
        Ok(BdpResult::ok(rs))
    }

    /// list — current resources matching a flat `ListFilter`, as pinned refs (pinned to HEAD, the
    /// shared revision, like get/writes). Lowers each condition to a MySQL predicate over `beads`.
    async fn list(&self, filter: &ListFilter, page: Page) -> Result<BdpResult<Vec<ResourceId>>, BdpError> {
        let mut where_sql = String::new();
        for cond in &filter.0 {
            where_sql.push_str(" AND ");
            where_sql.push_str(&list_condition_sql(cond)?);
        }
        let limit_sql = page.limit.map(|n| format!(" LIMIT {n}")).unwrap_or_default();
        let q = format!("SELECT id FROM beads WHERE 1=1{where_sql} ORDER BY id{limit_sql}");
        let rows = self.sql_rows(&q).await?;
        let head = self.head_hash().await?;
        let out = rows
            .iter()
            .filter_map(|r| r.get("id").and_then(Value::as_str))
            .map(|id| ResourceId::pinned(Scope::This, Id(id.into()), Rev(head.clone().into())))
            .collect();
        Ok(BdpResult::ok(out))
    }

    /// changes — the changefeed, derived from Dolt's NATIVE history: `dolt_diff_beads` joined to
    /// `dolt_log`. Each diff row is one committed change (added/modified/removed →
    /// Create/Update/Delete); the post-image rides inline in the diff's `to_*` columns; provenance
    /// (committer/date/message) comes from `dolt_log`. Ordered by commit order; the cursor is a
    /// commit hash. NO append-only log is tailed — this is the "changefeed for free" result.
    async fn changes(
        &self,
        page: Page,
        _filter: Option<&ListFilter>,
        _selector: Option<&Selector>,
    ) -> Result<BdpResult<Vec<ChangeEvent>>, BdpError> {
        // Commit order (oldest→newest) + provenance, from the native log.
        let log = self
            .sql_rows("SELECT commit_hash, message, committer, date FROM dolt_log ORDER BY date ASC")
            .await?;
        let mut order: HashMap<String, usize> = HashMap::new();
        let mut prov_of: HashMap<String, (String, String)> = HashMap::new(); // hash -> (date, message)
        for (i, row) in log.iter().enumerate() {
            let h = jget_str(row, "commit_hash");
            order.insert(h.clone(), i);
            prov_of.insert(h, (jget_str(row, "date"), jget_str(row, "message")));
        }

        // Every row-level change across history, with its post-image inline.
        let diffs = self
            .sql_rows(
                "SELECT to_commit, to_id, from_id, diff_type, to_kind, to_type_scope, to_type_id, \
                        to_props, to_metadata, to_created_at \
                 FROM dolt_diff_beads",
            )
            .await?;

        // Sort into commit order, then by subject within a commit, and assign dense ordinals.
        let mut rows: Vec<&Value> = diffs.iter().collect();
        rows.sort_by(|a, b| {
            let ca = order.get(&jget_str(a, "to_commit")).copied().unwrap_or(usize::MAX);
            let cb = order.get(&jget_str(b, "to_commit")).copied().unwrap_or(usize::MAX);
            ca.cmp(&cb)
                .then_with(|| subj_of(a).cmp(&subj_of(b)))
        });

        let mut events: Vec<ChangeEvent> = Vec::with_capacity(rows.len());
        let mut cursors: Vec<String> = Vec::with_capacity(rows.len());
        let mut ordinal: u64 = 0;
        for row in rows {
            let commit = jget_str(row, "to_commit");
            let diff_type = jget_str(row, "diff_type");
            let (date, message) = prov_of.get(&commit).cloned().unwrap_or_default();
            let op = match diff_type.as_str() {
                "added" => ChangeOp::Create,
                "removed" => ChangeOp::Delete,
                _ => ChangeOp::Update,
            };
            let id_s = if op == ChangeOp::Delete { jget_str(row, "from_id") } else { jget_str(row, "to_id") };
            if id_s.is_empty() {
                continue;
            }
            ordinal += 1;
            let subject = ResourceId::pinned(Scope::This, Id(id_s.clone().into()), Rev(commit.clone().into()));
            let prov = Provenance {
                principals: vec![],
                inception: if op == ChangeOp::Create { Inception::Create } else { Inception::Unknown },
                committed_at: Timestamp(date.clone().into()),
                message: if message.is_empty() { None } else { Some(message.clone()) },
                previous_revision: None,
            };
            let (content, top_prov, subject_kind) = if op == ChangeOp::Delete {
                (None, Some(prov), None) // tombstone: provenance rides top-level, no post-image
            } else {
                let kind = jget_str(row, "to_kind");
                let st = RowState {
                    kind: kind.clone(),
                    type_scope: row.get("to_type_scope").and_then(Value::as_str).map(str::to_string),
                    type_id: row.get("to_type_id").and_then(Value::as_str).map(str::to_string),
                    props: json_field_text(row, "to_props"),
                    metadata: json_field_text(row, "to_metadata"),
                    created_at: jget_str(row, "to_created_at"),
                };
                let mut rep = st.into_bead(&subject, &commit);
                if let Representation::Bead { provenance, .. } = &mut rep {
                    *provenance = prov;
                }
                (Some(ChangeContent::Full { representation: rep }), None, Some(Kind(kind.into())))
            };
            events.push(ChangeEvent {
                ordinal: Ordinal(ordinal),
                at: Timestamp(date.into()),
                subject,
                subject_kind,
                op,
                content,
                transaction: Transaction(commit.clone().into()), // one dolt commit = one transaction
                cause: None,
                caused_by: None,
                provenance: top_prov,
            });
            cursors.push(commit);
        }

        // Windowing: resume `after` a commit cursor (exclusive of all its events) XOR `from` an
        // ordinal (inclusive), with `limit`. Mirrors terminus.
        let total = events.len();
        let start = match (&page.after, &page.from) {
            (Some(c), _) => {
                let want = std::str::from_utf8(&c.0).map_err(|_| BdpError::CursorExpired(c.clone()))?;
                match cursors.iter().rposition(|n| n == want) {
                    Some(pos) => pos + 1,
                    None => return Err(BdpError::CursorExpired(c.clone())),
                }
            }
            (None, Some(o)) => events.iter().position(|e| e.ordinal.0 >= o.0).unwrap_or(total),
            (None, None) => 0,
        };
        let limit = page.limit.unwrap_or(100) as usize;
        let end = start.saturating_add(limit).min(total);
        let windowed = events[start..end].to_vec();
        let reached_head = end == total;
        let last_cursor = if end > start {
            cursors[end - 1].clone()
        } else if let Some(c) = &page.after {
            std::str::from_utf8(&c.0).unwrap_or_default().to_string()
        } else {
            cursors.last().cloned().unwrap_or_default()
        };

        Ok(BdpResult::ok(windowed).with_protocol(ProtocolMeta {
            cursor: Some(Cursor(Bytes::from(last_cursor.into_bytes()))),
            head: Some(reached_head),
            ..Default::default()
        }))
    }
}

/// The subject id a diff row concerns (to_id for add/modify, from_id for remove).
fn subj_of(row: &Value) -> String {
    let to = jget_str(row, "to_id");
    if to.is_empty() {
        jget_str(row, "from_id")
    } else {
        to
    }
}
