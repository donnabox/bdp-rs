//! Replay an uncompacted resource-only graph journal. Validate one
//! transaction at a time, including forward references. Keep computed
//! bodies exclusively in the returned presentation copy.
use super::*;
use bdp_postgres::history::{Journal, Revision};
use bdp_protocol::rc811::catalog::graph::{Graph, state::Image};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Default)]
pub struct Snapshot {
    pub heads: BTreeMap<String, Value>,
    pins: BTreeSet<(String, String)>,
}
impl Snapshot {
    pub fn prospective(
        &self,
        graph: &Graph,
        after: &BTreeMap<String, Value>,
    ) -> Result<Image, FailureAt> {
        use bdp_protocol::rc811::catalog::graph::state::GraphError;
        graph
            .image(&self.heads, after, |id, pin| {
                self.pins.contains(&(id.to_owned(), pin.to_owned()))
            })
            .map_err(|e| match e {
                GraphError::Invalid => Fault(400, "validation-failed"),
                GraphError::MissingEndpoint => Fault(409, "referential-integrity"),
            })
    }
}

fn image(row: &mut Revision, view: &Image) -> Result<(), FailureAt> {
    if row.id.starts_with("sys/") || row.operation == "delete" {
        return Ok(());
    }
    let mut doc: Value = serde_json::from_str(&row.representation).map_err(|_| Unavailable)?;
    doc["body"] = view
        .project(&row.id, &doc["body"])
        .map_err(|_| Unavailable)?;
    row.representation = doc.to_string();
    Ok(())
}

pub enum At {
    Current,
    Commit,
}

/// Input is the verified PG installation and a private read cut. For
/// Changes freeze each image at its commit. Point reads (even pinned)
/// use the current inverse with the observed owner's original links.
pub fn present(c: &Installation, mut cut: Journal, at: At) -> Result<Journal, FailureAt> {
    let Some(g) = c.graph() else { return Ok(cut) };
    let mut state = Snapshot::default();
    let mut seen = BTreeSet::new();
    let mut known = BTreeSet::new();
    let mut revisions = BTreeSet::new();
    for group in cut
        .revisions
        .chunk_by_mut(|a, b| a.transaction == b.transaction)
    {
        if !seen.insert(group[0].transaction.clone()) {
            return Err(Unavailable);
        }
        let mut next = state.heads.clone();
        let mut ids = BTreeSet::new();
        for row in group.iter() {
            if !ids.insert(&row.id) {
                return Err(Unavailable);
            }
            if row.id.starts_with("sys/") {
                continue;
            }
            let mut value: Value =
                serde_json::from_str(&row.representation).map_err(|_| Unavailable)?;
            if !revisions.insert((row.id.clone(), row.rev.clone()))
                || row.id == "sys"
                || value["type"] != c.member()
                || value["authority"] != c.authority()
                || value["id"] != json!({"id":row.id,"rev":row.rev})
                || row.rev.is_empty()
                || value.get("metadata").is_some_and(|m| !m.is_object())
            {
                return Err(Unavailable);
            }
            let present = state.heads.contains_key(&row.id);
            let fresh = known.insert(row.id.clone());
            if !matches!(
                (row.operation.as_str(), fresh, present),
                ("create", true, false)
                    | ("update" | "delete", false, true)
                    | ("revive", false, false)
            ) {
                return Err(Unavailable);
            }
            match row.operation.as_str() {
                "delete"
                    if value["retired"] == true
                        && value.get("body").is_some_and(Value::is_null) =>
                {
                    next.remove(&row.id).ok_or(Unavailable)?;
                }
                "create" | "revive" | "update" if value.get("retired").is_none() => {
                    let body = value["body"].take();
                    if body[&g.names().2[4]] != format!("seed-{}", row.id) {
                        return Err(Unavailable);
                    }
                    next.insert(row.id.clone(), body);
                }
                _ => return Err(Unavailable),
            }
        }
        let projection = state.prospective(g, &next).map_err(|_| Unavailable)?;
        state.heads = next;
        for row in group {
            if !row.id.starts_with("sys/")
                && row.operation != "delete"
                && !state.pins.insert((row.id.clone(), row.rev.clone()))
            {
                return Err(Unavailable);
            }
            if matches!(at, At::Commit) {
                image(row, &projection)?
            }
        }
    }
    if matches!(at, At::Current) {
        let projection = state
            .prospective(g, &state.heads)
            .map_err(|_| Unavailable)?;
        for row in &mut cut.revisions {
            image(row, &projection)?
        }
    }
    Ok(cut)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "requires separate operator graph documents and pins"]
    fn transaction_images() {
        let c = super::super::open::checked_documents(
            std::path::Path::new(&std::env::var("BDP_DOCUMENTS").unwrap()),
            &std::env::var("BDP_DOCUMENT_SHA256").unwrap(),
            Some(&std::env::var("BDP_CATALOG_SHA256").unwrap()),
        )
        .unwrap();
        let [text, cite, link, _, stamp, back] = c.graph().unwrap().names().2;
        let journal = |batch: bool| {
            let mut revisions = Vec::new();
            let mut push = |id: &str, rev: &str, op: &str, txn: &str, link_to: Option<&str>| {
                let mut body = json!({(text):id,(stamp):format!("seed-{id}")});
                if let Some(target) = link_to {
                    body[link] = json!({"id":target});
                }
                if id == "x" {
                    body[cite] = json!({"id":"x"});
                }
                let doc = json!({"id":{"id":id,"rev":rev},"type":c.member(),"authority":c.authority(),"body":body});
                revisions.push(Revision {
                    id: id.into(),
                    rev: rev.into(),
                    operation: op.into(),
                    transaction: txn.into(),
                    ordinal: revisions.len() as i64 + 1,
                    representation: doc.to_string(),
                });
            };
            push("y", "first", "create", "one", Some("x"));
            push(
                "x",
                "target",
                "create",
                if batch { "one" } else { "two" },
                None,
            );
            push("y", "later", "update", "three", None);
            Journal {
                trace: Default::default(),
                epoch: "epoch".into(),
                revisions,
            }
        };
        assert!(present(&c, journal(false), At::Commit).is_err());
        let mut duplicate = journal(true);
        duplicate.revisions[2].rev = "first".into();
        duplicate.revisions[2].representation = duplicate.revisions[2]
            .representation
            .replace("later", "first");
        assert!(present(&c, duplicate, At::Current).is_err());
        let mut bad = journal(true);
        bad.revisions[2].operation = "revive".into();
        assert!(present(&c, bad, At::Current).is_err());
        let read = |at| {
            present(&c, journal(true), at)
                .unwrap()
                .revisions
                .into_iter()
                .map(|r| serde_json::from_str::<Value>(&r.representation).unwrap())
                .collect::<Vec<_>>()
        };
        let frozen = read(At::Commit);
        let now = read(At::Current);
        assert_eq!(frozen[1]["body"][back], json!([{"id":"y"}]));
        assert_eq!(now[1]["body"][back], json!([]));
        assert_eq!(now[0]["body"][link], json!({"id":"x"}));
        assert_eq!(now[0]["id"]["rev"], "first");
        assert!(now[2]["body"].get(link).is_none());
    }
}

impl Snapshot {
    /// Only after open-time validation of a dedicated uncompacted store.
    pub(super) fn read(c: &Installation, cut: &Journal) -> Result<Self, FailureAt> {
        let mut state = Self::default();
        for r in &cut.revisions {
            if r.id.starts_with("sys/") {
                continue;
            }
            let mut v: Value = serde_json::from_str(&r.representation).map_err(|_| Unavailable)?;
            if v["authority"] != c.authority()
                || v["type"] != c.member()
                || v["id"] != json!({"id":r.id,"rev":r.rev})
            {
                return Err(Unavailable);
            }
            if r.operation == "delete" {
                state.heads.remove(&r.id);
            } else {
                state.pins.insert((r.id.clone(), r.rev.clone()));
                state.heads.insert(r.id.clone(), v["body"].take());
            }
        }
        Ok(state)
    }
}

/// Under the exclusive service writer lock, screen refusals which must
/// precede CallEnter. Never reuse a speculative plan for execution.
pub fn before_dispatch(
    c: &Installation,
    m: Member,
    a: &Value,
    cut: &Journal,
) -> Result<(), FailureAt> {
    if cut.trace.pending().is_some() {
        return Err(Unavailable);
    }
    match mutation(c, c.graph().ok_or(Unavailable)?, m, a, cut) {
        Ok(_) | Err(Fault(..)) => Ok(()),
        Err(e) => Err(e),
    }
}

/// The planner and readback renderer run inside write_one. Validate
/// preview against the same prospective state without issuing a write.
pub(super) fn mutation(
    c: &Installation,
    g: &Graph,
    m: Member,
    a: &Value,
    cut: &Journal,
) -> Result<(Decision<ResultRow>, Image), FailureAt> {
    use Member::*;
    let bad = || Fault(400, "validation-failed");
    if c.member() == "rel" {
        return Err(Before(Failure::Unsupported));
    }
    let state = Snapshot::read(c, cut)?;
    let mut next = state.heads.clone();
    let id = match m {
        Create => {
            c.resolve_write(a, false).map_err(resolved)?;
            let mint = || uuid::Uuid::new_v4().to_string();
            let req = &a["requestedId"];
            match req["value"].as_str() {
                None => mint(),
                Some(v) if req["kind"] == "prefix" => RequestedId::under(v, &mint()).0.to_string(),
                Some(v) => v.to_owned(),
            }
        }
        Update | Delete => a["target"]["id"]
            .as_str()
            .ok_or(Before(Failure::Invalid))?
            .to_owned(),
        _ => return Err(Before(Failure::Method)),
    };
    if id == "sys" || id.starts_with("sys/") {
        return Err(Before(Failure::Invalid));
    }
    let last = cut.revisions.iter().rev().find(|r| r.id == id);
    if m == Create && last.is_some() {
        return Err(Fault(409, "identity-taken"));
    }
    if a["ifRevision"]
        .as_str()
        .is_some_and(|p| last.is_none_or(|r| r.rev != p))
    {
        return Err(Fault(412, "revision-mismatch"));
    }
    let mut guards = last.map_or_else(Guards::if_absent, |r| {
        Guards::if_revision(Rev(r.rev.clone().into()))
    });
    let live = last.filter(|r| r.operation != "delete");
    if live.is_none() && m != Create && a["upsert"] != true {
        return Err(if last.is_some() {
            Fault(410, "resource-erased")
        } else {
            Fault(404, "resource-not-found")
        });
    }
    let target = reference(&id);
    let decision = if m == Delete {
        next.remove(&id).ok_or(Unavailable)?;
        if a["dryRun"] == true {
            Decision::Preview(ResultRow {
                value: json!({"dryRun":true,"cascadeRequired":false,"affected":[{"id":id}]}),
                transaction: None,
            })
        } else {
            Decision::Application(Write::Delete { target, guards })
        }
    } else {
        let (body, meta) = if let Some(r) = live {
            let old = serde_json::from_str(&r.representation).map_err(|_| Unavailable)?;
            c.edit_values(&old, a).map_err(resolved)?
        } else {
            c.resolve_write(a, false).map_err(resolved)?;
            guards.revive = last.is_some();
            let (v, meta) = if m == Create {
                (a["body"].clone(), a.get("metadata").cloned())
            } else {
                (
                    fresh(a.get("body"))?.ok_or_else(bad)?,
                    fresh(a.get("metadata"))?,
                )
            };
            (g.create_body(&id, v).map_err(|_| bad())?, meta)
        };
        if meta.as_ref().is_some_and(|v| !v.is_object()) {
            return Err(bad());
        }
        let record = payload(c, &body, meta.as_ref());
        next.insert(id.clone(), body);
        Decision::Application(if m == Create {
            Write::Create {
                requested: Some(RequestedId::Exact(Id(id.into()))),
                body: record,
            }
        } else {
            Write::Put {
                target,
                guards,
                body: record,
            }
        })
    };
    Ok((decision, state.prospective(g, &next)?))
}

#[cfg(test)]
#[tokio::test]
#[ignore = "requires an isolated graph installation and disposable BDP_PG"]
async fn locked_graph_mutations() {
    use Member::*;
    let c = open::checked_documents(
        std::path::Path::new(&std::env::var("BDP_DOCUMENTS").unwrap()),
        &std::env::var("BDP_DOCUMENT_SHA256").unwrap(),
        Some(&std::env::var("BDP_CATALOG_SHA256").unwrap()),
    )
    .unwrap();
    let [text, cite, link, _, stamp, back] = c.graph().unwrap().names().2;
    let conn = std::env::var("BDP_PG").unwrap();
    let s = PgScope::connect(&conn, uuid::Uuid::new_v4().to_string())
        .await
        .unwrap();
    let s = open::admit(s, &c, true).await.unwrap();
    let base = "http://127.0.0.1/";
    let create = |id: &str| json!({"type":c.member(),"authority":c.authority(),"requestedId":{"kind":"exact","value":id},"body":{(text):id}});
    let a = mutate(&s, &c, base, Create, &create("a"))
        .await
        .unwrap()
        .value;
    assert_eq!(a["body"][stamp], "seed-a");
    let mut owner = create("b");
    owner["body"][link] = json!({"id":"a"});
    owner["body"][cite] = a["id"].clone();
    mutate(&s, &c, base, Create, &owner).await.unwrap();
    let target = json!({"target":{"id":"a"},"ifRevision":a["id"]["rev"]});
    for preview in [true, false] {
        let mut del = target.clone();
        del["dryRun"] = json!(preview);
        assert!(matches!(
            mutate(&s, &c, base, Delete, &del).await,
            Err(Fault(409, "referential-integrity"))
        ));
    }
    let mut update = target.clone();
    update["body"] = json!({"kind":"merge","value":{(text):"edited"}});
    let saved = mutate(&s, &c, base, Update, &update).await.unwrap().value;
    assert_eq!(saved["body"][back], json!([{"id":"b"}]));
    assert!(matches!(
        mutate(&s, &c, base, Update, &update).await,
        Err(Fault(412, "revision-mismatch"))
    ));
    let cut = s.journal().await.unwrap();
    assert_eq!(cut.revisions.len(), 9);
    let raw: Value = serde_json::from_str(&cut.revisions[8].representation).unwrap();
    assert!(raw["body"].get(back).is_none());
    assert_eq!(raw["id"], saved["id"]);
    present(&c, cut, At::Commit).unwrap();
}
