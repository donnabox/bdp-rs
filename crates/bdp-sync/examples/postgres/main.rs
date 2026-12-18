//! Local, single-principal Issue installation. Core and sync share the same transaction store.
use bdp_primitives::*;
use bdp_sync::{contract, resources};
use serde_json::{json, Value};
use tokio::sync::Mutex;
use tokio_postgres::{Client, Config, NoTls, Transaction};

const PREFIX: &str = "sys/local/issues/";
// Preserve the installed sync limits pinned by existing bridge journals.
const FIELDS: [&str; 4] = ["title", "description", "status", "blocked"];
type Result<T> = std::result::Result<T, BdpError>;
struct Installation {
    scope: String,
    db: Mutex<Client>,
}

fn db(e: tokio_postgres::Error) -> BdpError {
    BdpError::Backend(e.to_string())
}
fn invalid() -> BdpError {
    BdpError::InvalidParameter {
        param: "arguments".into(),
        detail: "invalid Issue request".into(),
    }
}
fn unsupported() -> BdpError {
    BdpError::Upstream {
        status: 501,
        code: "capability-not-supported",
        title: "unsupported Issue input".into(),
        detail: None,
        extensions: RawJson("{}".into()),
    }
}
fn resource(n: i64) -> ResourceId {
    ResourceId::head(Scope::This, Id(n.to_string().into()))
}
fn number(target: &Value) -> Result<i64> {
    let id = target["id"].as_str().ok_or_else(invalid)?;
    id.parse()
        .ok()
        .filter(|n: &i64| *n > 0 && n.to_string() == id)
        .ok_or_else(invalid)
}
fn validate(name: &str, a: &Value) -> Result<()> {
    if !contract::valid(name, a)
        || a.get("since")
            .is_some_and(|v| !contract::utc_second(v.as_str().unwrap()))
    {
        return Err(invalid());
    }
    let target = a.get("target").map(number).transpose()?;
    let mut count = 0;
    for key in ["dependencies", "addDependencies", "removeDependencies"] {
        for edge in a[key].as_array().into_iter().flatten() {
            let peer = number(&edge["peer"])?;
            if target == Some(peer) {
                return Err(invalid());
            }
            if edge["kind"] != "Blocks" && edge["kind"] != "ParentChild" {
                return Err(unsupported());
            }
            count += 1;
        }
    }
    if name == "updateIssue" && count == 0 && a.get("fields").is_none() {
        return Err(invalid());
    }
    if count > 1
        || count > 0 && a.get("fields").is_some()
        || a["fields"]
            .as_object()
            .is_some_and(|o| o.keys().any(|k| !FIELDS.contains(&k.as_str())))
    {
        return Err(unsupported());
    }
    Ok(())
}

async fn missing(tx: &Transaction<'_>, id: i64) -> Result<BdpError> {
    Ok(
        match tx
            .query_opt("SELECT rev::text FROM retired_issue WHERE id=$1", &[&id])
            .await
            .map_err(db)?
        {
            Some(r) => BdpError::Erased {
                id: resource(id),
                at: Rev(r.get::<_, String>(0).into()),
            },
            None => BdpError::NotFound(resource(id)),
        },
    )
}
async fn execute(tx: &Transaction<'_>, name: &str, a: &Value) -> Result<Value> {
    let decode = |r: tokio_postgres::Row| {
        serde_json::from_str::<Value>(r.get(0)).map_err(|e| BdpError::Backend(e.to_string()))
    };
    if name == "fetchIssues" {
        let rows=tx.query("SELECT body FROM observation WHERE $1::text IS NULL OR modified >= $1::text::timestamptz",&[&a["since"].as_str()]).await.map_err(db)?;
        return rows
            .into_iter()
            .map(decode)
            .collect::<Result<Vec<_>>>()
            .map(Value::Array);
    }
    let id = if name == "createIssue" {
        tx.query_one(r#"INSERT INTO issue(fields) VALUES ('{"description":null,"status":"open","blocked":false}'::jsonb || $1::text::jsonb) RETURNING id"#,&[&a["fields"].to_string()]).await.map_err(db)?.get(0)
    } else {
        number(&a["target"])?
    };
    if name == "updateIssue" {
        let Some(current) = tx
            .query_opt("SELECT rev::text FROM issue WHERE id=$1 FOR UPDATE", &[&id])
            .await
            .map_err(db)?
        else {
            return Err(missing(tx, id).await?);
        };
        let rev: String = current.get(0);
        if a.get("ifRevision").is_some_and(|v| v != &rev) {
            return Err(BdpError::PreconditionFailed {
                id: resource(id),
                detail: "revision changed".into(),
            });
        }
        if let Some(fields) = a.get("fields") {
            tx.execute("UPDATE issue SET fields=fields || $2::text::jsonb, rev=rev+1, modified=clock_timestamp() WHERE id=$1",&[&id,&fields.to_string()]).await.map_err(db)?;
        } else {
            let add = !a["addDependencies"][0].is_null();
            let edge = if add {
                &a["addDependencies"][0]
            } else {
                &a["removeDependencies"][0]
            };
            let peer = number(&edge["peer"])?;
            if tx
                .query_opt("SELECT id FROM issue WHERE id=$1", &[&peer])
                .await
                .map_err(db)?
                .is_none()
            {
                return Err(BdpError::NotFound(resource(peer)));
            }
            let (src, dst) = if edge["direction"] == "incoming" {
                (peer, id)
            } else {
                (id, peer)
            };
            let sql = if add {
                "INSERT INTO link VALUES ($1,$2,$3) ON CONFLICT (src,dst,kind) DO NOTHING"
            } else {
                "DELETE FROM link WHERE src=$1 AND dst=$2 AND kind=$3"
            };
            tx.execute(sql, &[&src, &dst, &edge["kind"].as_str().unwrap()])
                .await
                .map_err(|e| {
                    if e.code() == Some(&tokio_postgres::error::SqlState::UNIQUE_VIOLATION) {
                        BdpError::PreconditionFailed {
                            id: resource(dst),
                            detail: "different parent".into(),
                        }
                    } else {
                        db(e)
                    }
                })?;
        }
    }
    match tx
        .query_opt("SELECT body FROM observation WHERE id=$1", &[&id])
        .await
        .map_err(db)?
    {
        Some(row) => decode(row),
        None => Err(missing(tx, id).await?),
    }
}

impl BdpScope for Installation {
    fn discovery_identity(&self) -> Option<String> {
        Some(self.scope.clone())
    }
    fn reserve_externally(&self, operation: &str) -> bool {
        operation.starts_with(PREFIX) || resources::core_mutation(operation)
    }
    fn capabilities(&self) -> Vec<PrimitiveCapabilities> {
        resources::capabilities(true)
    }
    fn primary_resource_type(&self) -> Option<&'static str> {
        Some(resources::KIND)
    }
    fn types(&self) -> Vec<TypeDecl> {
        resources::types()
    }
    fn supports_core_write(&self) -> bool {
        true
    }
    fn scope_capabilities(&self) -> ScopeCapabilities {
        ScopeCapabilities {
            storage_classes: vec![StorageClass::Durable],
            revision_model: RevisionModel::Versioned,
            id_model: IdModel::Permanent,
            aliases: None,
            body_form_spill: false,
        }
    }
    async fn get(&self, id: &ResourceId, sel: Option<&Selector>) -> Result<BdpResult<Resource>> {
        reject_unsupported_selector(SelectorSite::Get, sel, &self.capabilities())?;
        if id.scope != Scope::This {
            return Err(invalid());
        }
        let mut client = self.db.lock().await;
        let tx = client.transaction().await.map_err(db)?;
        let target = json!({"id":id.id.0.as_ref()});
        let row = if let Some(rev) = &id.rev {
            let n = number(&target)?;
            let r = rev
                .0
                .parse::<i64>()
                .ok()
                .filter(|n| *n > 0 && n.to_string() == rev.0.as_ref())
                .ok_or_else(invalid)?;
            let found=tx.query_opt("SELECT fields::text FROM issue WHERE id=$1 AND rev=$2 UNION ALL SELECT fields::text FROM issue_history WHERE id=$1 AND rev=$2",&[&n,&r]).await.map_err(db)?.ok_or_else(||BdpError::NotFound(id.clone()))?;
            let fields: Value =
                serde_json::from_str(found.get(0)).map_err(|e| BdpError::Backend(e.to_string()))?;
            json!({"ref":{"id":id.id.0.as_ref(),"rev":rev.0.as_ref()},"fields":fields})
        } else {
            execute(&tx, "fetchIssue", &json!({"target":target})).await?
        };
        tx.commit().await.map_err(db)?;
        Ok(BdpResult::ok(resources::resource(&row)))
    }
    async fn list(
        &self,
        f: &Filter,
        sel: Option<&Selector>,
        page: Page,
    ) -> Result<BdpResult<Vec<Resource>>> {
        let mut client = self.db.lock().await;
        let tx = client.transaction().await.map_err(db)?;
        let rows = execute(&tx, "fetchIssues", &json!({})).await?;
        tx.commit().await.map_err(db)?;
        resources::list(rows, f, sel, page)
    }
    async fn create(
        &self,
        requested: Option<RequestedId>,
        body: CreateBody,
    ) -> Result<BdpResult<ResourceId>> {
        let (id, _) = self
            .core_write(None, false, false, &Guards::default(), |_| {
                Ok(Write::Create { requested, body })
            })
            .await?;
        Ok(BdpResult::ok(id))
    }
    async fn patch(
        &self,
        target: ResourceId,
        patch: JsonPatch,
        guards: Guards,
    ) -> Result<BdpResult<ResourceId>> {
        let (id, _) = self
            .core_write(Some(&target), false, false, &guards, |old| {
                resources::patched(old, target.clone(), patch, guards.clone())
            })
            .await?;
        Ok(BdpResult::ok(id))
    }
    async fn delete(&self, target: ResourceId, guards: Guards) -> Result<BdpResult<ResourceId>> {
        let (id, _) = self
            .core_write(Some(&target), false, false, &guards, |_| {
                Ok(Write::Delete {
                    target: target.clone(),
                    guards: guards.clone(),
                })
            })
            .await?;
        Ok(BdpResult::ok(id))
    }
    async fn core_write(
        &self,
        target: Option<&ResourceId>,
        preview: bool,
        _allow_missing: bool,
        guards: &Guards,
        plan: impl FnOnce(Option<&Resource>) -> Result<Write> + Send,
    ) -> Result<(ResourceId, Option<Resource>)> {
        let mut client = self.db.lock().await;
        let tx = client.transaction().await.map_err(db)?;
        let mut old = None;
        if let Some(t) = target {
            let address = json!({"id":t.id.0.as_ref()});
            let n = number(&address)?;
            if tx
                .query_opt("SELECT id FROM issue WHERE id=$1 FOR UPDATE", &[&n])
                .await
                .map_err(db)?
                .is_none()
            {
                return Err(missing(&tx, n).await?);
            }
            let row = execute(&tx, "fetchIssue", &json!({"target":address})).await?;
            resources::guard(&row, guards)?;
            old = Some(row);
        }
        let write = plan(old.as_ref().map(resources::resource).as_ref())?;
        if preview && !matches!(write, Write::Delete { .. }) {
            return Err(invalid());
        }
        let row = match write {
            Write::Create {
                requested: None,
                body,
            } => {
                execute(
                    &tx,
                    "createIssue",
                    &json!({"fields":resources::fields(body)?}),
                )
                .await?
            }
            Write::Put {
                target: t, body, ..
            } if target == Some(&t) => {
                let addr = json!({"id":t.id.0.as_ref()});
                let n = number(&addr)?;
                let fields = resources::fields(body)?;
                tx.execute("UPDATE issue SET fields=$2::text::jsonb, rev=rev+1, modified=clock_timestamp() WHERE id=$1",&[&n,&fields.to_string()]).await.map_err(db)?;
                execute(&tx, "fetchIssue", &json!({"target":addr})).await?
            }
            Write::Delete { target: t, .. } if target == Some(&t) => {
                let previous = old.ok_or_else(invalid)?;
                resources::deletable(&previous)?;
                let n = number(&previous["ref"])?;
                let mut receipt = resources::resource(&previous).id;
                if !preview {
                    let deleted = tx
                        .query_one(
                            "DELETE FROM issue WHERE id=$1 RETURNING (rev+1)::text",
                            &[&n],
                        )
                        .await
                        .map_err(db)?;
                    receipt.rev = Some(Rev(deleted.get::<_, String>(0).into()));
                }
                tx.commit().await.map_err(db)?;
                return Ok((receipt, None));
            }
            _ => return Err(unsupported()),
        };
        let rep = resources::resource(&row);
        tx.commit().await.map_err(db)?;
        Ok((rep.id.clone(), Some(rep)))
    }
    fn operations(&self) -> Vec<OperationDecl> {
        contract::operations(PREFIX, |name| {
            let mut l = json!({"fields":FIELDS,"dependencyKinds":["Blocks","ParentChild"]});
            match name {
                "fetchIssues" => l["since"] = json!(true),
                "createIssue" => {
                    l["dependencyKinds"] = json!([]);
                    l["maxDependencyEdits"] = json!(0);
                }
                "updateIssue" => {
                    l["maxDependencyEdits"] = json!(1);
                    l["mixedEdits"] = json!(false);
                    l["ifRevision"] = json!(true);
                }
                _ => {}
            }
            l
        })
    }
    async fn reserve_external(
        &self,
        key: &[u8; 32],
        fingerprint: &[u8; 32],
        op: &str,
        a: &Value,
    ) -> Result<CallReservation> {
        if !resources::core_mutation(op) {
            validate(op.strip_prefix(PREFIX).ok_or_else(unsupported)?, a)?;
        }
        let c = self.db.lock().await;
        if c.execute(
            "INSERT INTO intent(key,fingerprint) VALUES ($1,$2) ON CONFLICT DO NOTHING",
            &[&&key[..], &&fingerprint[..]],
        )
        .await
        .map_err(db)?
            == 1
        {
            return Ok(CallReservation::Reserved);
        }
        let row = c
            .query_one(
                "SELECT fingerprint,receipt FROM intent WHERE key=$1",
                &[&&key[..]],
            )
            .await
            .map_err(db)?;
        if row.get::<_, Vec<u8>>(0) != fingerprint[..] {
            return Err(invalid());
        }
        Ok(CallReservation::Existing(
            row.get::<_, Option<Vec<u8>>>(1).map(|b| RawJson(b.into())),
        ))
    }
    async fn finish_call(&self, key: &[u8; 32], record: RawJson) -> Result<()> {
        if self
            .db
            .lock()
            .await
            .execute(
                "UPDATE intent SET receipt=$2 WHERE key=$1 AND receipt IS NULL",
                &[&&key[..], &&record.0[..]],
            )
            .await
            .map_err(db)?
            != 1
        {
            return Err(BdpError::Backend("lost reservation".into()));
        }
        Ok(())
    }
    async fn call(&self, op: &ResourceId, request: Request) -> Result<BdpResult<CallReply>> {
        let name = op.id.0.strip_prefix(PREFIX).ok_or_else(unsupported)?;
        let a = Value::Object(named_arguments(&request.0 .0)?);
        validate(name, &a)?;
        let mut client = self.db.lock().await;
        let tx = client.transaction().await.map_err(db)?;
        let outcome = match execute(&tx, name, &a).await {
            Ok(v) => {
                tx.commit().await.map_err(db)?;
                bdp_protocol::stdlib::success(&v)
            }
            Err(e) => Outcome::Fault(e),
        };
        Ok(BdpResult::ok(CallReply::bare(outcome)))
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let socket = std::fs::canonicalize(
        std::env::args_os()
            .nth(1)
            .expect("private Unix socket directory"),
    )?;
    let (client, driver) = Config::new()
        .host_path(socket)
        .user("fixture")
        .dbname("postgres")
        .connect(NoTls)
        .await?;
    tokio::spawn(driver);
    if std::env::args().nth(2).as_deref() == Some("--init") {
        client.batch_execute(include_str!("init.sql")).await?;
    }
    client.batch_execute(include_str!("history.sql")).await?;
    let scope: String = client
        .query_one("SELECT scope FROM sync_identity", &[])
        .await?
        .get(0);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}", listener.local_addr()?);
    println!("{url} {scope}");
    bdp_protocol::Server::new(Installation {
        scope,
        db: Mutex::new(client),
    })
    .with_rc51(true).with_rc6(std::env::var("BDP_RC6").as_deref()==Ok("1"))
    .with_public_base(url)
    .serve(listener)
    .await?;
    Ok(())
}
