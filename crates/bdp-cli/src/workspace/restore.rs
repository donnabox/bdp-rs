//! Atomic, single-file current restore for a dedicated installation.
//! Caller holds the same workspace exclusion as ordinary mutations.
use super::*;
use bdp_postgres::restore::CurrentRow;
use bdp_primitives::Timestamp;
use bdp_protocol::rc811::catalog::protected::{Context, matches_record, protected};
use bdp_protocol::{
    http::HttpResponse,
    rc811::transfer::{resources, same_state},
};
use std::collections::BTreeMap;

#[derive(Clone, Copy, PartialEq)]
pub enum Policy {
    Fail,
    Skip,
    Replace,
}

#[derive(Debug)]
pub enum Error {
    File(HttpResponse),
    Record(FailureAt),
}

/// Admit the entire file first. A preview exercises the same storage
/// transaction, but returns no speculative IDs. Protocol §6.3.
pub async fn restore(
    store: &PgScope,
    c: &Installation,
    data: &[u8],
    policy: Policy,
    preview: bool,
) -> Result<Value, Error> {
    let input = resources(data).map_err(Error::File)?;
    let invalid = || Error::Record(Before(Failure::Invalid));
    let mut plan = Vec::new();
    let mut installed = Vec::new();
    let mut normalized = BTreeMap::new();
    for row in &input {
        let id = row["id"]["id"].as_str().ok_or_else(invalid)?;
        if id == "sys" || id.starts_with("sys/") {
            // Authorization precedes conflict policy. Never turn an upload
            // into an installation, replacement or ordinary leaf write.
            let forbidden = || Error::Record(Fault(403, "forbidden"));
            let template = c
                .points()
                .get(id)
                .filter(|t| protected(t))
                .ok_or_else(forbidden)?;
            if !matches_record(template, row, Context::Current) {
                return Err(forbidden());
            }
            installed.push((id, template));
            plan.push(None);
            continue;
        }
        c.resolve_write(row, false)
            .map_err(|e| Error::Record(resolved(e)))?;
        let data = if let Some(graph) = c.graph() {
            if c.member() == "rel" || row.get("metadata").is_some_and(|m| !m.is_object()) {
                return Err(invalid());
            }
            let stored = graph
                .restore_body(id, row["body"].clone())
                .map_err(|_| Error::Record(Fault(400, "validation-failed")))?;
            let result = payload(c, &stored, row.get("metadata"));
            normalized.insert(id, stored);
            result
        } else {
            record(c, &row["body"], row.get("metadata")).map_err(Error::Record)?
        };
        let when = row.get("createdAt").and_then(Value::as_str);
        if let Some(s) = when {
            time::OffsetDateTime::parse(s, &time::format_description::well_known::Rfc3339)
                .map_err(|_| invalid())?;
        }
        plan.push(Some(CurrentRow {
            id: Id(id.to_owned().into()),
            expected: None,
            body: data,
            created_at: when.map(|s| Timestamp(s.to_owned().into())),
            source_provenance: row.get("provenance").map(raw),
        }));
    }
    // Standalone leaf restores remain valid. An installation-bearing
    // file must supply the complete protected closure, never fragments.
    if !installed.is_empty()
        && installed.len() != c.points().values().filter(|r| protected(r)).count()
    {
        return Err(invalid());
    }
    let cut = store
        .journal()
        .await
        .map_err(|_| Error::Record(Unavailable))?;
    let heads: BTreeMap<_, _> = cut.revisions.iter().map(|r| (r.id.as_str(), r)).collect();
    for (id, template) in installed {
        let failed = || Error::Record(Unavailable);
        let head = heads.get(id).ok_or_else(failed)?;
        let actual = serde_json::from_str(&head.representation).map_err(|_| failed())?;
        if !matches_record(template, &actual, Context::Point) {
            return Err(failed());
        }
    }
    let mut changed = Vec::new();
    let mut conflicts = Vec::new();
    let (mut created, mut updated, mut unchanged, mut skipped) = (0, 0, 0, 0);
    let empty = json!({});
    for (i, slot) in plan.into_iter().enumerate() {
        let Some(mut candidate) = slot else {
            unchanged += 1;
            continue;
        };
        let id = candidate.id.0.as_ref();
        if let Some(head) = heads.get(id) {
            let local: Value = serde_json::from_str(&head.representation)
                .map_err(|_| Error::Record(Unavailable))?;
            let retired = head.operation == "delete";
            if !retired
                && local["authority"] == c.authority()
                && local["type"] == c.member()
                && same_state(
                    &local["body"],
                    normalized.get(id).unwrap_or(&input[i]["body"]),
                )
                && same_state(
                    local.get("metadata").unwrap_or(&empty),
                    input[i].get("metadata").unwrap_or(&empty),
                )
            {
                unchanged += 1;
                continue;
            }
            conflicts.push(json!({"ordinal":i+1,"id":{"id":id},"reason":if retired{"retired"}else{"different"}}));
            match policy {
                Policy::Fail => {
                    return Ok(
                        json!({"created":0,"updated":0,"unchanged":0,"skipped":0,"imported":0,"conflicts":conflicts}),
                    );
                }
                Policy::Skip => {
                    skipped += 1;
                    continue;
                }
                Policy::Replace => {
                    updated += 1;
                    candidate.expected = Some(Rev(head.rev.clone().into()));
                }
            }
        } else {
            created += 1;
        }
        changed.push(candidate);
    }
    if !changed.is_empty() {
        if let Some(graph) = c.graph() {
            let state = super::graph::Snapshot::read(c, &cut).map_err(Error::Record)?;
            let mut after = state.heads.clone();
            for row in &changed {
                let id: &str = row.id.0.as_ref();
                after.insert(id.to_owned(), normalized.remove(id).ok_or_else(invalid)?);
            }
            state.prospective(graph, &after).map_err(Error::Record)?;
        }
        let applied = if policy == Policy::Replace {
            store.restore_replacing_current(&changed, preview).await
        } else {
            store.restore_current(&changed, preview).await
        };
        applied.map_err(|_| Error::Record(if preview { Unavailable } else { Unknown }))?;
    }
    Ok(
        json!({"created":created,"updated":updated,"unchanged":unchanged,"skipped":skipped,"imported":created+updated+unchanged,"conflicts":conflicts}),
    )
}
