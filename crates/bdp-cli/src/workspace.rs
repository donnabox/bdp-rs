//! Single-writer, relationship-free PG development workspace. The caller
//! owns exclusive access, verifies the complete installation at startup,
//! and serializes mutations (including restore) through response capture.
//! Storage rechecks exact revision guards at commit.
pub mod graph;
pub mod open;
pub mod restore;
pub mod view;
use bdp_postgres::{
    history::{Decision, Journal},
    PgScope,
};
use bdp_primitives::{
    BdpError, CreateBody, Guards, Id, Kind, RawJson, RequestedId, ResourceId, Rev, Scope, Write,
};
use bdp_protocol::rc811::{
    binding::{Failure, Member},
    catalog::leaf::{write::Refusal, Installation},
};
use serde_json::{json, Value};

#[derive(Debug, PartialEq)]
pub enum FailureAt {
    Before(Failure),
    Fault(u16, &'static str),
    Unavailable,
    Unknown,
}
use FailureAt::*;

#[derive(Debug)]
pub struct ResultRow {
    pub value: Value,
    pub transaction: Option<String>,
}

fn resolved(e: Refusal) -> FailureAt {
    match e {
        Refusal::InvalidType => Before(Failure::Invalid),
        Refusal::Unsupported => Before(Failure::Unsupported),
        Refusal::InvalidState => Fault(400, "validation-failed"),
    }
}

fn reference(s: &str) -> ResourceId {
    ResourceId::head(Scope::This, Id(s.to_owned().into()))
}
fn raw(v: &Value) -> RawJson {
    RawJson(v.to_string().into())
}
fn record(
    c: &Installation,
    body: &Value,
    metadata: Option<&Value>,
) -> Result<CreateBody, FailureAt> {
    if !c.accepts(body) || metadata.is_some_and(|m| !m.is_object()) {
        return Err(Fault(400, "validation-failed"));
    }
    Ok(payload(c, body, metadata))
}

fn payload(c: &Installation, body: &Value, metadata: Option<&Value>) -> CreateBody {
    CreateBody {
        authority: Some(reference(c.authority())),
        r#type: Kind(c.member().to_owned().into()),
        body: raw(body),
        metadata: metadata.map(raw),
    }
}

fn fresh(delta: Option<&Value>) -> Result<Option<Value>, FailureAt> {
    let Some(edit) = delta else {
        return Ok(None);
    };
    match edit["kind"].as_str() {
        Some("merge" | "replace") => Ok(Some(edit["value"].clone())),
        _ => Err(Fault(400, "validation-failed")),
    }
}

/// Execute a resolved write for one verified anonymous installation.
/// No retries. A lost acknowledgement or readback is never a clean refusal.
pub async fn mutate(
    store: &PgScope,
    c: &Installation,
    base: &str,
    m: Member,
    a: &Value,
) -> Result<ResultRow, FailureAt> {
    mutate_attributed(store, c, base, m, a, None).await
}

/// Only the already validated caller bag enters storage, never Request
/// metadata, arguments or a principal used for authorization.
pub async fn mutate_attributed(
    store: &PgScope,
    c: &Installation,
    base: &str,
    m: Member,
    a: &Value,
    evidence: Option<&bdp_postgres::history::WriterEvidence>,
) -> Result<ResultRow, FailureAt> {
    m.validate(base, a).map_err(Before)?;
    let projected = std::sync::OnceLock::new();
    let render = |row: &bdp_postgres::history::Revision, transaction| {
        let value = if m == Member::Delete {
            json!({"dryRun":false,"cascadeRequired":false,"affected":[{"id":row.id,"rev":row.rev}]})
        } else {
            let mut v: Value = serde_json::from_str(&row.representation).map_err(|_| Unknown)?;
            if c.graph_only() {
                let view: &bdp_protocol::rc811::catalog::graph::state::Image =
                    projected.get().ok_or(Unknown)?;
                v["body"] = view.project(&row.id, &v["body"]).map_err(|_| Unknown)?;
            }
            v
        };
        Ok(ResultRow { value, transaction })
    };
    store
        .write_attributed(
            evidence,
            |cut| match c.graph() {
                None => plan(c, m, a, cut),
                Some(g) => {
                    let (decision, image) = graph::mutation(c, g, m, a, cut)?;
                    projected.set(image).map_err(|_| Unknown)?;
                    Ok(decision)
                }
            },
            render,
        )
        .await
}

impl From<BdpError> for FailureAt {
    fn from(error: BdpError) -> Self {
        match error {
            BdpError::IdentityTaken(_) => Fault(409, "identity-taken"),
            BdpError::RevisionMismatch { .. } => Fault(412, "revision-mismatch"),
            _ => Unknown,
        }
    }
}

// Core write guards. Both planners call this on the locked target head
// after admission (predicate guards are unsupported in this profile).
fn check_target(
    head: Option<&bdp_postgres::history::Revision>,
    args: &Value,
) -> Result<(), FailureAt> {
    let expected = args["ifRevision"].as_str();
    let upsert = args["upsert"] == true;
    let Some(head) = head else {
        return if upsert && expected.is_none() {
            Ok(())
        } else {
            Err(Fault(404, "resource-not-found"))
        };
    };
    // A revision-only upsert may compare the current tombstone.
    if head.operation == "delete" && !upsert {
        return Err(Fault(410, "resource-retired"));
    }
    if expected.is_some_and(|rev| rev != head.rev) {
        return Err(Fault(412, "revision-mismatch"));
    }
    Ok(())
}

#[test]
fn guard_on_locked_head() {
    let mut head = bdp_postgres::history::Revision {
        id: "a".into(),
        rev: "r".into(),
        ordinal: 1,
        transaction: "tx".into(),
        operation: "delete".into(),
        representation: String::new(),
    };
    let missing = Err(Fault(404, "resource-not-found"));
    for upsert in [false, true] {
        let plain = json!({"upsert":upsert});
        assert_eq!(
            check_target(None, &plain),
            if upsert {
                Ok(())
            } else {
                Err(Fault(404, "resource-not-found"))
            }
        );
        for rev in ["r", "old"] {
            let args = json!({"ifRevision":rev,"upsert":upsert});
            assert_eq!(check_target(None, &args), missing);
            head.operation = "delete".into();
            let comparison = if rev == "r" {
                Ok(())
            } else {
                Err(Fault(412, "revision-mismatch"))
            };
            if upsert {
                assert_eq!(check_target(Some(&head), &args), comparison);
            } else {
                assert_eq!(
                    check_target(Some(&head), &args),
                    Err(Fault(410, "resource-retired"))
                );
            }
            head.operation = "update".into();
            assert_eq!(check_target(Some(&head), &args), comparison);
        }
    }
}

fn plan(
    c: &Installation,
    m: Member,
    a: &Value,
    cut: &Journal,
) -> Result<Decision<ResultRow>, FailureAt> {
    let write = match m {
        Member::Create => {
            c.resolve_write(a, false).map_err(resolved)?;
            let requested = a.get("requestedId").map(|id| {
                let s = id["value"].as_str().unwrap().to_owned();
                if id["kind"] == "prefix" {
                    RequestedId::Prefix(s.into())
                } else {
                    RequestedId::Exact(Id(s.into()))
                }
            });
            let body = record(c, a.get("body").unwrap_or(&json!({})), a.get("metadata"))?;
            Write::Create { requested, body }
        }
        Member::Update | Member::Delete => {
            let id = a["target"]["id"].as_str().unwrap();
            if id == "sys" || id.starts_with("sys/") {
                return Err(Before(Failure::Invalid));
            }
            let old = cut.revisions.iter().rev().find(|r| r.id == id);
            let retired = old.is_some_and(|r| r.operation == "delete");
            check_target(old, a)?;
            let target = reference(id);
            let mut guards = old.map_or_else(Guards::if_absent, |r| {
                Guards::if_revision(Rev(r.rev.clone().into()))
            });
            if old.is_none() || retired {
                c.resolve_write(a, false).map_err(resolved)?;
                guards.revive = retired;
                let b = fresh(a.get("body"))?.unwrap_or_else(|| json!({}));
                let meta = fresh(a.get("metadata"))?;
                Write::Put {
                    target,
                    guards,
                    body: record(c, &b, meta.as_ref())?,
                }
            } else if m == Member::Delete {
                if a["dryRun"] == true {
                    return Ok(Decision::Preview(ResultRow {
                        value: json!({"dryRun":true,"cascadeRequired":false,"affected":[{"id":id}]}),
                        transaction: None,
                    }));
                }
                Write::Delete { target, guards }
            } else {
                let live =
                    serde_json::from_str(&old.unwrap().representation).map_err(|_| Unknown)?;
                let (b, meta) = c.edit_values(&live, a).map_err(resolved)?;
                Write::Put {
                    target,
                    guards,
                    body: record(c, &b, meta.as_ref())?,
                }
            }
        }
        _ => return Err(Before(Failure::Method)),
    };
    Ok(Decision::Apply(write))
}

#[cfg(test)]
mod tests {
    use bdp_primitives::BdpScope;
    use super::*;
    use Member::*;
    pub(super) const DOC: &str = "---
package: warehouse
version: 1.0.0
authority: urn:example:warehouse
imports:
  model:
    authority: urn:bdp:rc7:7073a5cac4917afd3ac9159e5b7e446cd20b090255fadf7e09dcd03b17060bf4:model
    version: 0.2.3
beadTypes:
  Bin:
    refines: model.Bead
    properties:
      rack:
        type: string
      capacity:
        type: model.integer
        optional: true
---
# Bin
";
    #[tokio::test]
    #[ignore = "requires BDP_DOCUMENTS and a disposable BDP_PG"]
    async fn competing_plans_and_failed_render() {
        let c = install();
        let conn = std::env::var("BDP_PG").unwrap();
        let scope = uuid::Uuid::new_v4().to_string();
        let mut a = PgScope::connect(&conn, scope.clone()).await.unwrap();
        a.bind_installation(c.fingerprint(), true).await.unwrap();
        let b = PgScope::connect(&conn, scope).await.unwrap();
        let base = "http://127.0.0.1/";
        let create =
            json!({"type":"Bin","requestedId":{"kind":"exact","value":"x"},"body":{"rack":"A"}});
        let first = mutate(&a, &c, base, Create, &create).await.unwrap().value;
        let edit = |rack: &str| json!({"target":{"id":"x"},"ifRevision":first["id"]["rev"],"body":{"kind":"replace","value":{"rack":rack}}});
        let left = edit("B");
        let right = edit("C");
        let mut staged = false;
        let evidence = bdp_postgres::history::WriterEvidence::from_caller(
            json!({"message":"rolled back"}),
        ).unwrap();
        let failed = a
            .write_attributed(
                Some(&evidence),
                |cut| plan(&c, Update, &left, cut),
                |r, tx| {
                    staged = true;
                    let value: Value = serde_json::from_str(&r.representation).unwrap();
                    assert_eq!(value["provenance"]["message"], "rolled back");
                    assert_eq!(
                        serde_json::from_str::<Value>(&r.representation).unwrap()["body"]["rack"],
                        "B"
                    );
                    assert!(tx.is_some());
                    Err(Unknown)
                },
            )
            .await;
        assert!(staged);
        assert_eq!(failed.unwrap_err(), Unknown);
        assert_eq!(b.journal().await.unwrap().revisions.len(), 1);
        let (l, r) = tokio::join!(
            mutate(&a, &c, base, Update, &left),
            mutate(&b, &c, base, Update, &right)
        );
        let won = match (l, r) {
            (Ok(w), Err(Fault(412, "revision-mismatch")))
            | (Err(Fault(412, "revision-mismatch")), Ok(w)) => w,
            outcomes => panic!("unexpected concurrent results {outcomes:?}"),
        };
        let mut later = edit("D");
        later["ifRevision"] = won.value["id"]["rev"].clone();
        let preview = json!({"target":{"id":"x"},"dryRun":true,"ifRevision":later["ifRevision"]});
        assert!(mutate(&b, &c, base, Delete, &preview)
            .await
            .unwrap()
            .transaction
            .is_none());
        assert_eq!(a.journal().await.unwrap().revisions.len(), 2);
        let last = mutate(&b, &c, base, Update, &later).await.unwrap();
        let rows = a.journal().await.unwrap().revisions;
        assert_eq!(rows.len(), 3);
        for (receipt, row) in [(won, &rows[1]), (last, &rows[2])] {
            assert_eq!(receipt.transaction.as_ref(), Some(&row.transaction));
            assert_eq!(
                receipt.value,
                serde_json::from_str::<Value>(&row.representation).unwrap()
            );
        }
    }

    #[tokio::test]
    #[ignore = "requires BDP_DOCUMENTS and a disposable BDP_PG"]
    async fn journal_writes() {
        let c = install();
        let conn = std::env::var("BDP_PG").unwrap();
        let name = uuid::Uuid::new_v4().to_string();
        let mut s = PgScope::connect(&conn, name.clone()).await.unwrap();
        s.bind_installation(c.fingerprint(), true).await.unwrap();
        let base = "http://127.0.0.1/v-bdp/";
        let create =
            json!({"type":"Bin","requestedId":{"kind":"exact","value":"a"},"body":{"rack":"A"}});
        assert_eq!(
            mutate(&s, &c, base, Create, &json!({})).await.unwrap_err(),
            Before(Failure::Invalid)
        );
        for bad in [
            Value::Null,
            json!({}),
            json!({"rack":0}),
            json!({"rack":"A","capacity":null}),
            json!({"rack":"A","capacity":1.5}),
            json!({"rack":"A","extra":1}),
        ] {
            let mut a = create.clone();
            a["body"] = bad;
            assert_eq!(
                mutate(&s, &c, base, Create, &a).await.unwrap_err(),
                Fault(400, "validation-failed")
            );
        }
        assert!(s.journal().await.unwrap().revisions.is_empty());
        let claim = bdp_postgres::history::WriterEvidence::from_caller(json!({
            "message":"first", "metadata":{"note":null},
            "principals":[{"id":"urn:example:writer","displayName":"A","roles":["author"]}]
        })).unwrap();
        let a = mutate_attributed(&s, &c, base, Create, &create, Some(&claim)).await.unwrap();
        let creation = &a.value["provenance"]["creation"];
        assert_eq!(creation["message"], "first");
        assert_eq!(creation["metadata"], json!({"note":null}));
        assert_eq!(creation["principals"][0]["basis"], "writer-supplied");
        assert_eq!(a.value["body"], create["body"]);
        assert_eq!(a.value["authority"], c.authority());
        assert!(a.transaction.is_some());
        assert_eq!(
            mutate(&s, &c, base, Create, &create).await.unwrap_err(),
            Fault(409, "identity-taken")
        );
        let mut args = json!({"target":{"id":"a"},"ifRevision":a.value["id"]["rev"],"body":{"kind":"merge","value":{"rack":"B"}}});
        let b = mutate(&s, &c, base, Update, &args).await.unwrap().value;
        assert_eq!(b["body"]["rack"], "B");
        assert_eq!(&b["provenance"]["creation"], creation);
        assert!(b["provenance"].get("message").is_none());
        assert_eq!(b["provenance"]["principals"], json!([]));
        assert_eq!(
            mutate(&s, &c, base, Update, &args).await.unwrap_err(),
            Fault(412, "revision-mismatch")
        );
        args["ifRevision"] = b["id"]["rev"].clone();
        assert!(mutate(&s, &c, base, Update, &args)
            .await
            .unwrap()
            .transaction
            .is_none());
        let mut del = json!({"target":{"id":"a"},"ifRevision":a.value["id"]["rev"],"dryRun":true});
        assert_eq!(
            mutate(&s, &c, base, Delete, &del).await.unwrap_err(),
            Fault(412, "revision-mismatch")
        );
        del["ifRevision"] = b["id"]["rev"].clone();
        let preview = mutate(&s, &c, base, Delete, &del).await.unwrap();
        assert_eq!(preview.value["affected"], json!([{"id":"a"}]));
        assert!(preview.transaction.is_none());
        assert_eq!(s.journal().await.unwrap().revisions.len(), 2);
        del.as_object_mut().unwrap().remove("dryRun");
        let tomb = mutate(&s, &c, base, Delete, &del).await.unwrap().value;
        args["upsert"] = json!(true);
        args["type"] = json!("Bin");
        assert_eq!(
            mutate(&s, &c, base, Update, &args).await.unwrap_err(),
            Fault(412, "revision-mismatch")
        );
        args["ifRevision"] = tomb["affected"][0]["rev"].clone();
        let revived = mutate(&s, &c, base, Update, &args).await.unwrap().value;
        assert_eq!(revived["createdAt"], a.value["createdAt"]);
        assert_eq!(revived["provenance"]["inception"], "revive");
        drop(s);
        let mut s = PgScope::connect(&conn, name).await.unwrap();
        s.bind_installation(c.fingerprint(), false).await.unwrap();
        let cut = s.journal().await.unwrap();
        assert_eq!(cut.revisions.len(), 4);
        assert_eq!(cut.revisions[2].rev, args["ifRevision"]);
        let prior: Value = serde_json::from_str(&cut.revisions[2].representation).unwrap();
        assert_eq!(prior["authority"], c.authority());
        assert!(prior["body"].is_null() && prior["retired"] == true);
    }
    pub(super) fn install() -> Installation {
        let d = std::path::PathBuf::from(std::env::var("BDP_DOCUMENTS").unwrap());
        let model = std::fs::read_to_string(d.join("model.md")).unwrap();
        let core = std::fs::read_to_string(d.join("core.md")).unwrap();
        Installation::bind(
            &model,
            &core,
            DOC,
            "40b9fd053a8f6b827120a3e470c12d34267ca744b187dd327127fecb57e9682c",
        )
        .unwrap()
    }
    #[tokio::test]
    #[ignore = "requires BDP_DOCUMENTS and a disposable BDP_PG"]
    async fn atomic_current_file() {
        use restore::{restore, Error, Policy::*};
        let c = install();
        let conn = std::env::var("BDP_PG").unwrap();
        let mut store = PgScope::connect(&conn, uuid::Uuid::new_v4().to_string())
            .await
            .unwrap();
        store
            .bind_installation(c.fingerprint(), true)
            .await
            .unwrap();
        let file = |ids: [&str; 3], count: i32, label: &str| {
            let mut s=json!({"kind":"export-begin","scope":"http://127.0.0.1/","cursor":"cut","changeEpoch":"e","changeOrdinal":10,"metadata":{"extra":null}}).to_string();
            for id in ids {
                let body = if id == "c" { label } else { id };
                let row = json!({"id":{"id":id,"rev":"source"},"type":"Bin","authority":c.authority(),"body":{"rack":body},"createdAt":"2000-01-01T00:00:00Z"});
                s.push_str(&format!("\n{row}"));
            }
            if count >= 0 {
                s.push_str(&format!("\n{}", json!({"kind":"export-end","count":count})));
            }
            s.push('\n');
            s.into_bytes()
        };
        let ids = ["a", "b", "c"];
        let valid = file(ids, 3, "C");
        for dry in [true, false] {
            for (bytes, code) in [
                (file(ids, 7, "C"), "malformed-request"),
                (file(ids, -1, "C"), "malformed-request"),
                (file(["a", "b", "a"], 3, "C"), "invalid-parameter"),
            ] {
                for policy in [Fail, Skip, Replace] {
                    let Err(Error::File(r)) = restore(&store, &c, &bytes, policy, dry).await else {
                        panic!("accepted invalid file")
                    };
                    assert_eq!(r.status, 400);
                    let p: Value = serde_json::from_slice(&r.body).unwrap();
                    assert_eq!(p["code"], code);
                    if code == "invalid-parameter" {
                        assert!(p["detail"].as_str().unwrap().contains("1 and 3"));
                    }
                }
            }
            assert!(store.journal().await.unwrap().revisions.is_empty());
            let r = restore(&store, &c, &valid, Fail, dry).await.unwrap();
            assert_eq!(r["created"], 3);
        }
        let initial = store.journal().await.unwrap();
        assert_eq!(initial.revisions.len(), 3);
        for retired in [false, true] {
            if retired {
                store
                    .delete(reference("c"), Guards::default())
                    .await
                    .unwrap();
            }
            let data = if retired {
                valid.clone()
            } else {
                file(ids, 3, "changed")
            };
            for dry in [true, false] {
                for (policy, n) in [(Fail, 0), (Skip, 2), (Replace, 3)] {
                    let before = store.journal().await.unwrap().revisions.len();
                    let r = restore(&store, &c, &data, policy, dry).await.unwrap();
                    assert_eq!(r["conflicts"][0]["ordinal"], 3);
                    assert_eq!(r["imported"], n);
                    assert_eq!(r["updated"], i32::from(n == 3));
                    assert_eq!(r["skipped"], i32::from(n == 2));
                    assert_eq!(
                        store.journal().await.unwrap().revisions.len(),
                        before + usize::from(!dry && n == 3)
                    );
                }
            }
            let repeat = restore(&store, &c, &data, Fail, false).await.unwrap();
            assert_eq!(repeat["unchanged"], 3);
            assert_eq!(repeat["conflicts"], json!([]));
        }
    }
}
