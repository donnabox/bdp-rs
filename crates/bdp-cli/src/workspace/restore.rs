//! Atomic, single-file current restore for a dedicated leaf installation.
//! Caller holds the same workspace exclusion as ordinary mutations.
use super::*;
use bdp_postgres::restore::CurrentRow;
use bdp_primitives::Timestamp;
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
    for row in &input {
        let id = row["id"]["id"].as_str().ok_or_else(invalid)?;
        if id == "sys" || id.starts_with("sys/") {
            return Err(invalid());
        }
        c.resolve_write(row, false)
            .map_err(|e| Error::Record(resolved(e)))?;
        let when = row.get("createdAt").and_then(Value::as_str);
        if let Some(s) = when {
            time::OffsetDateTime::parse(s, &time::format_description::well_known::Rfc3339)
                .map_err(|_| invalid())?;
        }
        plan.push(CurrentRow {
            id: Id(id.to_owned().into()),
            expected: None,
            body: record(c, &row["body"], row.get("metadata")).map_err(Error::Record)?,
            created_at: when.map(|s| Timestamp(s.to_owned().into())),
            source_provenance: row.get("provenance").map(raw),
        });
    }
    let cut = store
        .journal()
        .await
        .map_err(|_| Error::Record(Unavailable))?;
    let heads: BTreeMap<_, _> = cut.revisions.iter().map(|r| (r.id.as_str(), r)).collect();
    let mut changed = Vec::new();
    let mut conflicts = Vec::new();
    let (mut created, mut updated, mut unchanged, mut skipped) = (0, 0, 0, 0);
    let empty = json!({});
    for (i, mut candidate) in plan.into_iter().enumerate() {
        let id = candidate.id.0.as_ref();
        if let Some(head) = heads.get(id) {
            let local: Value = serde_json::from_str(&head.representation)
                .map_err(|_| Error::Record(Unavailable))?;
            let retired = head.operation == "delete";
            if !retired
                && local["authority"] == c.authority()
                && local["type"] == c.member()
                && same_state(&local["body"], &input[i]["body"])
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
                    )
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
