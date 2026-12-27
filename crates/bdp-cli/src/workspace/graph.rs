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
