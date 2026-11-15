//! Durable run-bead journal — Postgres persistence for Lumen formula runs (Shelly, 2026-11-15).
//!
//! Model (pinned by Lydia, formulas.md @ 8be91f5): a formula invocation returns a **run-bead** =
//! `AsyncHandle` (subkind of `AsyncResult`) carrying an `events` channel + the `Reply`
//! (`Result<T,E>`) that settles on completion. **Storage class comes from the formula
//! DECLARATION** (`ephemerable`/`durable` floor), never a per-call parameter; **durability = being
//! in a run**, and the durable run-bead is the persistence unit.
//!
//! The run-bead IS a bead: its representation, lifecycle revisions and `events` ride the existing
//! event-sourced `resources` log (increment 2 wires the `get`-dispatch + the events channel). THIS
//! module is the one net-new piece — the `runs` journal (see `migrations/0002_runs.sql`) holding
//! the *execution* state the revision log can't carry: the resumable step cursor + checkpoint and
//! the settled Reply. The executor calls `begin_run` → `checkpoint_run`* → `settle_run`; on restart
//! it calls `resumable_runs` and resumes each from its last checkpoint.
//!
//! Pins honored: checkpoints at each effect boundary (Q2); `events` element = `RunEvent` not
//! `ChangeEvent` (Q3, increment 2); the `reply` jsonb is the §5 non-kind DU `{"Ok":_}`/`{"Err":_}`
//! with verbatim tags (Q4); `ephemerable` = never-touch-disk, no row (Q5).

use bytes::Bytes;
use tokio_postgres::Row;

use bdp_primitives::{BdpError, CreateBody, Id, Kind, RawJson, ResourceId, Scope, ScopeName, Write};
use uuid::Uuid;

use crate::{be, PgScope};

/// Kind of a run-bead resource. PROVISIONAL label: Lydia names the run-bead "AsyncHandle (subkind
/// of AsyncResult)"; the exact kind-PATH spelling (async-result ⊳ async-handle) isn't pinned yet, so
/// this leaf string is a one-line change once she pins it. Cosmetic — the handle FIELD shape is the
/// pinned part (Q1).
const RUN_BEAD_KIND: &str = "async-handle";

/// The run's events-channel ref. Wired onto `resources` as `RunEvent` beads in a later increment
/// (needs the pinned `RunEvent` shape); a path string for now.
fn events_ref(scope: &str, run_id: &str) -> String {
    format!("{scope}/{run_id}/sys/events")
}

/// Build a run-bead's properties `{status, events, reply?}` — the stored representation `get` returns.
fn handle_props(status: RunStatus, events: &str, reply: Option<&RunReply>) -> RawJson {
    let mut obj = serde_json::Map::with_capacity(3);
    obj.insert("status".to_string(), serde_json::Value::String(status.as_str().to_string()));
    obj.insert("events".to_string(), serde_json::Value::String(events.to_string()));
    if let Some(r) = reply {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&r.to_envelope()) {
            obj.insert("reply".to_string(), v);
        }
    }
    RawJson(Bytes::from(serde_json::Value::Object(obj).to_string()))
}

/// Storage class of a formula DECLARATION — the `ephemerable`/`durable` floor that gates persistence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StorageClass {
    Durable,
    Ephemerable,
}

impl StorageClass {
    fn as_str(self) -> &'static str {
        match self {
            StorageClass::Durable => "durable",
            StorageClass::Ephemerable => "ephemerable",
        }
    }
    fn parse(s: &str) -> Option<Self> {
        match s {
            "durable" => Some(StorageClass::Durable),
            "ephemerable" => Some(StorageClass::Ephemerable),
            _ => None,
        }
    }
}

/// Run lifecycle status. Terminal = `Settled` | `Failed` (reply present).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunStatus {
    Pending,
    Running,
    Settled,
    Failed,
}

impl RunStatus {
    fn as_str(self) -> &'static str {
        match self {
            RunStatus::Pending => "pending",
            RunStatus::Running => "running",
            RunStatus::Settled => "settled",
            RunStatus::Failed => "failed",
        }
    }
    fn parse(s: &str) -> Option<Self> {
        match s {
            "pending" => Some(RunStatus::Pending),
            "running" => Some(RunStatus::Running),
            "settled" => Some(RunStatus::Settled),
            "failed" => Some(RunStatus::Failed),
            _ => None,
        }
    }
    fn is_terminal(self) -> bool {
        matches!(self, RunStatus::Settled | RunStatus::Failed)
    }
}

/// A settled `Reply` — `Result<T,E>` carried as the §5 non-kind DU envelope. Payloads are the
/// JSON text of `T` / `E` (`E` = the declared `fails` type ∪ ambient `SystemFailureDetail`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RunReply {
    Ok(String),
    Err(String),
}

impl RunReply {
    /// Encode to the §5 non-kind DU: `{"Ok":<T>}` / `{"Err":<E>}`, verbatim case-sensitive tag.
    /// The payload text is embedded as a JSON value (parsed when valid JSON, else a JSON string).
    pub fn to_envelope(&self) -> String {
        let (tag, payload) = match self {
            RunReply::Ok(p) => ("Ok", p),
            RunReply::Err(p) => ("Err", p),
        };
        let value: serde_json::Value =
            serde_json::from_str(payload).unwrap_or_else(|_| serde_json::Value::String(payload.clone()));
        let mut obj = serde_json::Map::with_capacity(1);
        obj.insert(tag.to_string(), value);
        serde_json::Value::Object(obj).to_string()
    }

    /// Decode a stored §5 envelope back into a reply. Single-key object, tag ∈ {Ok, Err}.
    pub fn from_envelope(s: &str) -> Option<Self> {
        let v: serde_json::Value = serde_json::from_str(s).ok()?;
        let obj = v.as_object()?;
        if obj.len() != 1 {
            return None;
        }
        let (tag, payload) = obj.iter().next()?;
        match tag.as_str() {
            "Ok" => Some(RunReply::Ok(payload.to_string())),
            "Err" => Some(RunReply::Err(payload.to_string())),
            _ => None,
        }
    }
}

/// One run-bead journal row.
#[derive(Clone, Debug)]
pub struct RunRecord {
    pub scope: String,
    pub run_id: String,
    pub declaration: String,
    pub storage_class: StorageClass,
    pub status: RunStatus,
    pub step_cursor: i64,
    pub checkpoint: Option<String>,
    pub reply: Option<RunReply>,
}

impl RunRecord {
    /// The `AsyncHandle` representation `get` on the run-bead returns (Q1): `{ status, events, reply? }`.
    /// `reply` is present only once terminal. `events` is the run's events-channel ref (wired onto
    /// `resources` in increment 2; a path for now).
    pub fn as_handle(&self) -> AsyncHandle {
        AsyncHandle {
            status: self.status,
            events: format!("{}/{}/sys/events", self.scope, self.run_id),
            reply: if self.status.is_terminal() { self.reply.clone() } else { None },
        }
    }
}

/// The run-bead's observable face: `{ status, events, reply? }`.
#[derive(Clone, Debug)]
pub struct AsyncHandle {
    pub status: RunStatus,
    pub events: String,
    pub reply: Option<RunReply>,
}

impl AsyncHandle {
    /// Parse a run-bead's stored properties `{status, events, reply?}` back into a handle — the
    /// reader side of `get`-dispatch once a run-bead comes off the `resources` log.
    pub fn from_properties(props: &RawJson) -> Option<Self> {
        let v: serde_json::Value = serde_json::from_slice(&props.0).ok()?;
        let obj = v.as_object()?;
        let status = RunStatus::parse(obj.get("status")?.as_str()?)?;
        let events = obj.get("events")?.as_str()?.to_string();
        let reply = match obj.get("reply") {
            Some(r) if !r.is_null() => Some(RunReply::from_envelope(&r.to_string())?),
            _ => None,
        };
        Some(AsyncHandle { status, events, reply })
    }
}

impl PgScope {
    /// Begin a run. `Durable` ⇒ journals a `runs` row (status `running`, cursor 0). `Ephemerable` ⇒
    /// never-touch-disk (Q5): no row is written; the fresh run id is returned for live tracking only.
    pub async fn begin_run(&self, declaration: &str, class: StorageClass) -> Result<String, BdpError> {
        let run_id = Uuid::new_v4().to_string();
        if class == StorageClass::Ephemerable {
            // Q5: never-touch-disk — no journal row AND no `resources` materialization.
            return Ok(run_id);
        }
        let events = events_ref(&self.scope_name, &run_id);
        let body = CreateBody {
            kind: Kind(RUN_BEAD_KIND.into()),
            r#type: ResourceId::head(Scope::Named(ScopeName("types".into())), Id(RUN_BEAD_KIND.into())),
            properties: handle_props(RunStatus::Running, &events, None),
            metadata: RawJson::default(),
        };
        // The run-bead (a `resources` revision) and its journal row are ONE atomic write.
        let txn = Uuid::new_v4().to_string();
        self.client.batch_execute("BEGIN").await.map_err(be)?;
        match self.begin_run_txn(&run_id, declaration, class, body, &txn).await {
            Ok(()) => {
                self.client.batch_execute("COMMIT").await.map_err(be)?;
                Ok(run_id)
            }
            Err(e) => {
                let _ = self.client.batch_execute("ROLLBACK").await;
                Err(e)
            }
        }
    }

    async fn begin_run_txn(
        &self,
        run_id: &str,
        declaration: &str,
        class: StorageClass,
        body: CreateBody,
        txn: &str,
    ) -> Result<(), BdpError> {
        // run-bead as a `resources` revision (reuses the write path: insert + edge re-derive).
        self.apply_one(&Write::Create { id: Some(Id(run_id.into())), body }, txn).await?;
        self.client
            .execute(
                "insert into runs (scope, run_id, declaration, storage_class, status, step_cursor) \
                 values ($1,$2,$3,$4,'running',0)",
                &[&self.scope_name, &run_id, &declaration, &class.as_str()],
            )
            .await
            .map_err(be)?;
        Ok(())
    }

    /// Checkpoint at an effect boundary (Q2): advance the step cursor and store the continuation.
    /// Automatic per effectful step, not author-controlled in v0.2. A no-op for a run with no journal
    /// row (ephemerable, or an already-terminal run) — the `status='running'` guard makes it so.
    pub async fn checkpoint_run(
        &self,
        run_id: &str,
        step_cursor: i64,
        checkpoint: &str,
    ) -> Result<(), BdpError> {
        self.client
            .execute(
                "update runs set step_cursor=$3, checkpoint=$4::text::jsonb, updated_at=now() \
                 where scope=$1 and run_id=$2 and status='running'",
                &[&self.scope_name, &run_id, &step_cursor, &checkpoint],
            )
            .await
            .map_err(be)?;
        Ok(())
    }

    /// Settle a run terminally with its `Reply`. `Ok` ⇒ `settled`, `Err` ⇒ `failed`; the reply is
    /// stored as the §5 Result DU. A no-op for an unjournaled (ephemerable) run.
    pub async fn settle_run(&self, run_id: &str, reply: &RunReply) -> Result<(), BdpError> {
        // A durable run has a journal row; an ephemerable (never-materialized) run has none — settle
        // is then a no-op (nothing on disk to settle).
        if self.get_run(run_id).await?.is_none() {
            return Ok(());
        }
        let status = match reply {
            RunReply::Ok(_) => RunStatus::Settled,
            RunReply::Err(_) => RunStatus::Failed,
        };
        let events = events_ref(&self.scope_name, run_id);
        let body = CreateBody {
            kind: Kind(RUN_BEAD_KIND.into()),
            r#type: ResourceId::head(Scope::Named(ScopeName("types".into())), Id(RUN_BEAD_KIND.into())),
            properties: handle_props(status, &events, Some(reply)),
            metadata: RawJson::default(),
        };
        let envelope = reply.to_envelope();
        // Terminal revision of the run-bead + the journal update, atomically.
        let txn = Uuid::new_v4().to_string();
        self.client.batch_execute("BEGIN").await.map_err(be)?;
        match self.settle_run_txn(run_id, status.as_str(), &envelope, body, &txn).await {
            Ok(()) => {
                self.client.batch_execute("COMMIT").await.map_err(be)?;
                Ok(())
            }
            Err(e) => {
                let _ = self.client.batch_execute("ROLLBACK").await;
                Err(e)
            }
        }
    }

    async fn settle_run_txn(
        &self,
        run_id: &str,
        status_s: &str,
        envelope: &str,
        body: CreateBody,
        txn: &str,
    ) -> Result<(), BdpError> {
        self.apply_one(&Write::Put { target: ResourceId::head(Scope::This, Id(run_id.into())), body }, txn)
            .await?;
        self.client
            .execute(
                "update runs set status=$3, reply=$4::text::jsonb, updated_at=now() \
                 where scope=$1 and run_id=$2",
                &[&self.scope_name, &run_id, &status_s, &envelope],
            )
            .await
            .map_err(be)?;
        Ok(())
    }

    /// Read a run's journal row back — the source of the `AsyncHandle` `get` returns. `None` for an
    /// unknown or ephemerable run (no row).
    pub async fn get_run(&self, run_id: &str) -> Result<Option<RunRecord>, BdpError> {
        let row = self
            .client
            .query_opt(
                "select run_id, declaration, storage_class, status, step_cursor, \
                 checkpoint::text, reply::text \
                 from runs where scope=$1 and run_id=$2",
                &[&self.scope_name, &run_id],
            )
            .await
            .map_err(be)?;
        row.map(|r| self.row_to_record(r)).transpose()
    }

    /// Scan in-flight durable runs (status `running`) for restart/resume — each resumes from its
    /// `step_cursor`/`checkpoint`.
    pub async fn resumable_runs(&self) -> Result<Vec<RunRecord>, BdpError> {
        let rows = self
            .client
            .query(
                "select run_id, declaration, storage_class, status, step_cursor, \
                 checkpoint::text, reply::text \
                 from runs where scope=$1 and status='running' order by run_id",
                &[&self.scope_name],
            )
            .await
            .map_err(be)?;
        rows.into_iter().map(|r| self.row_to_record(r)).collect()
    }

    fn row_to_record(&self, r: Row) -> Result<RunRecord, BdpError> {
        let storage_class_s: String = r.get(2);
        let status_s: String = r.get(3);
        let checkpoint: Option<String> = r.get(5);
        let reply_s: Option<String> = r.get(6);
        let storage_class = StorageClass::parse(&storage_class_s)
            .ok_or_else(|| BdpError::Backend(format!("unknown storage_class {storage_class_s:?}")))?;
        let status = RunStatus::parse(&status_s)
            .ok_or_else(|| BdpError::Backend(format!("unknown run status {status_s:?}")))?;
        let reply = match reply_s {
            Some(s) => Some(
                RunReply::from_envelope(&s)
                    .ok_or_else(|| BdpError::Backend(format!("malformed reply envelope {s:?}")))?,
            ),
            None => None,
        };
        Ok(RunRecord {
            scope: self.scope_name.clone(),
            run_id: r.get(0),
            declaration: r.get(1),
            storage_class,
            status,
            step_cursor: r.get(4),
            checkpoint,
            reply,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bdp_primitives::BdpScope; // `get` is a trait method

    const CONN: &str = "host=localhost port=5433 user=postgres password=bdp dbname=bdp";

    // Each test gets a private scope name, so rows never collide across tests on the shared db.
    // The journal migration is idempotent (`create ... if not exists`); applying it here keeps the
    // run-bead tests self-contained (production applies migrations through the normal path).
    async fn journal() -> PgScope {
        let s = PgScope::connect(CONN, format!("runtest-{}", Uuid::new_v4()))
            .await
            .unwrap();
        s.client
            .batch_execute(include_str!("../migrations/0002_runs.sql"))
            .await
            .unwrap();
        s
    }

    #[test]
    fn reply_envelope_is_section5_du() {
        // payload-present arm, structured payload → single-key object, verbatim tag.
        let ok = RunReply::Ok(r#"{"n":1}"#.to_string());
        assert_eq!(ok.to_envelope(), r#"{"Ok":{"n":1}}"#);
        let err = RunReply::Err(r#"{"code":"boom"}"#.to_string());
        assert_eq!(err.to_envelope(), r#"{"Err":{"code":"boom"}}"#);
        // round-trips both ways.
        assert_eq!(RunReply::from_envelope(&ok.to_envelope()), Some(ok));
        assert_eq!(RunReply::from_envelope(&err.to_envelope()), Some(err));
        // a two-key object is not a valid non-kind DU.
        assert_eq!(RunReply::from_envelope(r#"{"Ok":1,"Err":2}"#), None);
    }

    #[tokio::test]
    async fn durable_run_lifecycle() {
        let s = journal().await;
        let run = s.begin_run("formulas/reindex", StorageClass::Durable).await.unwrap();

        let rec = s.get_run(&run).await.unwrap().expect("durable run is journaled");
        assert_eq!(rec.status, RunStatus::Running);
        assert_eq!(rec.step_cursor, 0);
        assert!(rec.checkpoint.is_none() && rec.reply.is_none());
        // not terminal ⇒ handle exposes no reply yet.
        assert!(rec.as_handle().reply.is_none());

        // checkpoint at an effect boundary advances the resume point.
        s.checkpoint_run(&run, 3, r#"{"at":"step3"}"#).await.unwrap();
        let rec = s.get_run(&run).await.unwrap().unwrap();
        assert_eq!(rec.step_cursor, 3);
        assert!(rec.checkpoint.unwrap().contains("step3"));

        // settle Ok ⇒ terminal, reply present via the handle.
        s.settle_run(&run, &RunReply::Ok(r#"{"indexed":42}"#.to_string())).await.unwrap();
        let rec = s.get_run(&run).await.unwrap().unwrap();
        assert_eq!(rec.status, RunStatus::Settled);
        assert_eq!(rec.as_handle().reply, Some(RunReply::Ok(r#"{"indexed":42}"#.to_string())));
    }

    #[tokio::test]
    async fn ephemerable_never_touches_disk() {
        let s = journal().await;
        let run = s.begin_run("formulas/tick", StorageClass::Ephemerable).await.unwrap();
        // Q5: no row for an ephemerable declaration.
        assert!(s.get_run(&run).await.unwrap().is_none());
        // checkpoint / settle are harmless no-ops (no journal row to touch).
        s.checkpoint_run(&run, 1, "{}").await.unwrap();
        s.settle_run(&run, &RunReply::Ok("1".to_string())).await.unwrap();
        assert!(s.get_run(&run).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn failed_run_records_err_reply() {
        let s = journal().await;
        let run = s.begin_run("formulas/migrate", StorageClass::Durable).await.unwrap();
        s.settle_run(&run, &RunReply::Err(r#"{"kind":"SystemFailure"}"#.to_string())).await.unwrap();
        let rec = s.get_run(&run).await.unwrap().unwrap();
        assert_eq!(rec.status, RunStatus::Failed);
        assert_eq!(rec.as_handle().reply, Some(RunReply::Err(r#"{"kind":"SystemFailure"}"#.to_string())));
    }

    #[tokio::test]
    async fn resumable_scan_sees_only_in_flight() {
        let s = journal().await;
        let running = s.begin_run("formulas/a", StorageClass::Durable).await.unwrap();
        let done = s.begin_run("formulas/b", StorageClass::Durable).await.unwrap();
        s.settle_run(&done, &RunReply::Ok("true".to_string())).await.unwrap();

        let resumable = s.resumable_runs().await.unwrap();
        let ids: Vec<&str> = resumable.iter().map(|r| r.run_id.as_str()).collect();
        assert!(ids.contains(&running.as_str()), "the in-flight run resumes");
        assert!(!ids.contains(&done.as_str()), "the settled run does not resume");
    }

    #[tokio::test]
    async fn get_returns_live_handle_for_run_bead() {
        use bdp_primitives::Representation;
        let s = journal().await;
        let run = s.begin_run("formulas/reindex", StorageClass::Durable).await.unwrap();

        // `get` on the run-bead id returns the AsyncHandle representation (running, no reply yet).
        let rep = s
            .get(&ResourceId::head(Scope::This, Id(run.as_str().into())), None)
            .await
            .unwrap()
            .value
            .unwrap();
        let props = match rep {
            Representation::Bead { kind, properties, .. } => {
                assert_eq!(kind.0.as_ref(), RUN_BEAD_KIND);
                properties
            }
            _ => panic!("run-bead should be a bead"),
        };
        let h = AsyncHandle::from_properties(&props).expect("handle parses");
        assert_eq!(h.status, RunStatus::Running);
        assert!(h.reply.is_none());

        // settle ⇒ the run-bead's terminal revision carries status + reply.
        s.settle_run(&run, &RunReply::Ok(r#"{"indexed":7}"#.to_string())).await.unwrap();
        let rep = s
            .get(&ResourceId::head(Scope::This, Id(run.as_str().into())), None)
            .await
            .unwrap()
            .value
            .unwrap();
        let props = match rep {
            Representation::Bead { properties, .. } => properties,
            _ => panic!("still a bead"),
        };
        let h = AsyncHandle::from_properties(&props).unwrap();
        assert_eq!(h.status, RunStatus::Settled);
        assert_eq!(h.reply, Some(RunReply::Ok(r#"{"indexed":7}"#.to_string())));
    }

    #[tokio::test]
    async fn ephemerable_run_bead_absent_from_resources() {
        let s = journal().await;
        let run = s.begin_run("formulas/tick", StorageClass::Ephemerable).await.unwrap();
        // never-touch-disk: not journaled AND not materialized in `resources`.
        let got = s.get(&ResourceId::head(Scope::This, Id(run.as_str().into())), None).await;
        assert!(matches!(got, Err(BdpError::NotFound(_))), "ephemeral run-bead must not materialize; got {got:?}");
    }
}
