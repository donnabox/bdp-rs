//! Postgres-backed BDP scope — the event-sourced store (Shelly, charter priority #1).
//!
//! The `resources` append-only revision log is the source of truth; `edges` is a materialized
//! projection of every ref-property; a transaction = an atomic log-append + projection update;
//! the changefeed IS the log tailed by a cursor. See `migrations/0001_init.sql`.
//!
//! Wired so far: `get` (point read), `create` / `put` / `delete` / `apply` (the write path over
//! the append-log, atomic per `apply`). `patch`, `list`, `changes`, edge re-derivation and the
//! acyclicity check are the next increment.

use bdp_primitives::*;
use bytes::Bytes;
use tokio_postgres::{Client, NoTls};
use uuid::Uuid;

fn be<E: std::fmt::Display>(e: E) -> BdpError {
    BdpError::Backend(e.to_string())
}

/// An opened, postgres-backed BDP scope, bound to one scope name.
pub struct PgScope {
    client: Client,
    scope_name: String,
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
    async fn commit(&self, writes: &[Write]) -> Result<Vec<WriteResult>, BdpError> {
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

    async fn apply_one(&self, w: &Write, txn: &str) -> Result<WriteResult, BdpError> {
        match w {
            Write::Create { id, body } => {
                let scope = self.scope_name.clone();
                let id_s = id.clone().map(|i| i.0.to_string()).unwrap_or_else(|| Uuid::new_v4().to_string());
                if id.is_some() && self.head(&scope, &id_s).await?.is_some() {
                    return Err(BdpError::Unprocessable(format!("create: id '{id_s}' already exists")));
                }
                let rev = Uuid::new_v4().to_string();
                let (ts, ti) = ref_parts(&body.r#type);
                let prov = prov_json("create", None);
                let (props, meta) = (json_str(&body.properties), json_str(&body.metadata));
                self.insert(&scope, &id_s, &rev, body.kind.0.as_ref(), ts.as_deref(), ti.as_deref(),
                    Some(&props), Some(&meta), "create", &prov, None, txn, None).await?;
                Ok(WriteResult {
                    reference: ResourceId::pinned(Scope::Named(ScopeName(scope.into())), Id(id_s.into()), Rev(rev.into())),
                    created: true,
                    op: ChangeOp::Create,
                })
            }
            Write::Put { target, body } => {
                let scope = self.scope_str(&target.scope);
                let id_s = target.id.0.to_string();
                let head = self.head(&scope, &id_s).await?;
                let (op, created, prev, created_at) = match &head {
                    None => ("create", true, None, None),
                    Some(h) if h.op == "delete" => ("create", true, None, None),
                    Some(h) => ("update", false, Some(h.rev.clone()), Some(h.created_at.clone())),
                };
                let rev = Uuid::new_v4().to_string();
                let (ts, ti) = ref_parts(&body.r#type);
                let prov = prov_json(op, prev.as_deref());
                let (props, meta) = (json_str(&body.properties), json_str(&body.metadata));
                self.insert(&scope, &id_s, &rev, body.kind.0.as_ref(), ts.as_deref(), ti.as_deref(),
                    Some(&props), Some(&meta), op, &prov, prev.as_deref(), txn, created_at.as_deref()).await?;
                Ok(WriteResult {
                    reference: ResourceId::pinned(target.scope.clone(), target.id.clone(), Rev(rev.into())),
                    created,
                    op: if created { ChangeOp::Create } else { ChangeOp::Update },
                })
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
                Ok(WriteResult {
                    reference: ResourceId::pinned(target.scope.clone(), target.id.clone(), Rev(rev.into())),
                    created: false,
                    op: ChangeOp::Delete,
                })
            }
            Write::Patch { .. } => Err(BdpError::Unprocessable("patch not wired yet".into())),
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

fn json_str(r: &RawJson) -> String {
    if r.0.is_empty() {
        "{}".to_string()
    } else {
        String::from_utf8_lossy(&r.0).to_string()
    }
}

fn prov_json(inception: &str, prev: Option<&str>) -> String {
    serde_json::json!({ "principals": [], "inception": inception, "previousRevision": prev }).to_string()
}

fn one(r: WriteResult) -> BdpResult<WriteResult> {
    let rev = r.reference.rev.clone();
    BdpResult::ok(r).with_protocol(ProtocolMeta { rev, ..Default::default() })
}

impl BdpScope for PgScope {
    fn capabilities(&self) -> Vec<PrimitiveCapabilities> {
        vec![
            PrimitiveCapabilities::Get(GetCaps { selector: false }),
            PrimitiveCapabilities::Create(CreateCaps { server_allocates_id: true, client_proposed_id: true }),
            PrimitiveCapabilities::Put(PutCaps {}),
            PrimitiveCapabilities::Delete(DeleteCaps { if_match: true }),
            PrimitiveCapabilities::Apply(ApplyCaps { max_writes: None, acyclicity: false }),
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
        let kind: String = row.get(2);
        let type_scope: Option<String> = row.get(3);
        let type_id: Option<String> = row.get(4);
        let properties: String = row.get(5);
        let metadata: String = row.get(6);
        let created_at: String = row.get(7);
        let committed_at: String = row.get(8);
        let prev: Option<String> = row.get(9);
        let rep = Representation::Bead {
            id: ResourceId::pinned(r.scope.clone(), r.id.clone(), Rev(rev.clone().into())),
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
        };
        Ok(BdpResult::ok(rep).with_protocol(ProtocolMeta { rev: Some(Rev(rev.into())), ..Default::default() }))
    }

    async fn create(&self, id: Option<Id>, body: CreateBody) -> Result<BdpResult<WriteResult>, BdpError> {
        let r = self.commit(&[Write::Create { id, body }]).await?.pop().unwrap();
        Ok(one(r))
    }

    async fn put(&self, target: ResourceId, body: CreateBody) -> Result<BdpResult<WriteResult>, BdpError> {
        let r = self.commit(&[Write::Put { target, body }]).await?.pop().unwrap();
        Ok(one(r))
    }

    async fn delete(&self, target: ResourceId, if_rev: Option<Rev>) -> Result<BdpResult<WriteResult>, BdpError> {
        let r = self.commit(&[Write::Delete { target, if_rev }]).await?.pop().unwrap();
        Ok(one(r))
    }

    async fn apply(&self, writes: &[Write]) -> Result<BdpResult<Vec<WriteResult>>, BdpError> {
        let rs = self.commit(writes).await?;
        Ok(BdpResult::ok(rs))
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
        let reference = w.value.unwrap().reference;
        // server allocated a non-empty id
        assert!(!reference.id.0.is_empty());
        let got = s.get(&ResourceId::head(Scope::This, reference.id.clone()), None).await.unwrap();
        assert!(matches!(got.value, Some(Representation::Bead { .. })));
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
    async fn apply_is_atomic() {
        let s = scope().await;
        let good = Id("a-good".into());
        // a write-set whose second write fails (patch unwired) must leave the first unwritten
        let writes = vec![
            Write::Put { target: ResourceId::head(Scope::This, good.clone()), body: body("Task", "{}") },
            Write::Patch { target: ResourceId::head(Scope::This, Id("a-bad".into())), patch: JsonPatch(RawJson::default()), if_rev: None },
        ];
        let r = s.apply(&writes).await;
        assert!(r.is_err(), "apply should fail");
        let got = s.get(&ResourceId::head(Scope::This, good.clone()), None).await;
        assert!(matches!(got, Err(BdpError::NotFound(_))), "rolled back; got {got:?}");
    }
}
