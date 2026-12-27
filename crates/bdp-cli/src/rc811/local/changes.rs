//! Finite resource-only Changes for the dedicated local journal (Protocol §4.5).
use super::*;
use bdp_postgres::history::Journal;
use serde_json::value::RawValue;

fn decimal(value: &str) -> Result<u64, Answer> {
    if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
        return Err(invalid());
    }
    Ok(value.parse().unwrap_or(u64::MAX))
}

fn epoch_valid(value: &str) -> bool {
    (1..=128).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct Event<'a> {
    epoch: &'a str,
    ordinal: i64,
    at: &'a str,
    transaction: &'a str,
    last_in_transaction: bool,
    subject: &'a RawValue,
    #[serde(flatten)]
    payload: Payload<'a>,
}

#[derive(serde::Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
enum Payload<'a> {
    Created { representation: &'a RawValue },
    Updated { content: Content<'a> },
    Deleted { provenance: &'a RawValue },
}
#[derive(serde::Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
enum Content<'a> {
    Full { representation: &'a RawValue },
}

fn events(cut: &Journal, after: u64, limit: u64) -> Result<String, Answer> {
    let unavailable = || problem(503, "temporarily-unavailable");
    let mut output = String::new();
    for (index, row) in cut
        .revisions
        .iter()
        .enumerate()
        .filter(|(_, r)| r.ordinal as u64 > after)
        .take(limit.try_into().unwrap_or(usize::MAX))
    {
        // Compare with the next row in the complete snapshot, even when
        // this window ends in the middle of a multi-resource transaction.
        let last = cut
            .revisions
            .get(index + 1)
            .is_none_or(|r| r.transaction != row.transaction);
        let fields: BTreeMap<String, &RawValue> =
            serde_json::from_str(&row.representation).map_err(|_| unavailable())?;
        let provenance = fields.get("provenance").ok_or_else(unavailable)?.get();
        let facts: BTreeMap<String, &RawValue> =
            serde_json::from_str(provenance).map_err(|_| unavailable())?;
        let at: &str =
            serde_json::from_str(facts.get("committedAt").ok_or_else(unavailable)?.get())
                .map_err(|_| unavailable())?;
        // Borrow original JSON to avoid rounding numbers in post-images.
        let representation =
            serde_json::from_str::<&RawValue>(&row.representation).map_err(|_| unavailable())?;
        let payload = match row.operation.as_str() {
            "create" | "revive" => Payload::Created { representation },
            "update" => Payload::Updated {
                content: Content::Full { representation },
            },
            "delete" => Payload::Deleted {
                provenance: fields["provenance"],
            },
            _ => return Err(unavailable()),
        };
        let event = Event {
            epoch: &cut.epoch,
            ordinal: row.ordinal,
            at,
            transaction: &row.transaction,
            last_in_transaction: last,
            subject: fields.get("id").ok_or_else(unavailable)?,
            payload,
        };
        output.push_str(&serde_json::to_string(&event).map_err(|_| unavailable())?);
        output.push('\n');
    }
    Ok(output)
}

impl Local {
    pub(super) async fn changes(&self, q: &BTreeMap<String, String>) -> Result<Answer, Answer> {
        let limit = q
            .get("limit")
            .map(|v| decimal(v))
            .transpose()?
            .unwrap_or(u64::MAX);
        let after = q.get("after").map(|v| decimal(v)).transpose()?.unwrap_or(0);
        let epoch = q.get("epoch");
        if limit == 0 || (after > 0 && epoch.is_none()) || epoch.is_some_and(|v| !epoch_valid(v)) {
            return Err(invalid());
        }
        let cut = self
            .store
            .journal()
            .await
            .map_err(|_| problem(503, "temporarily-unavailable"))?;
        if !epoch_valid(&cut.epoch) {
            return Err(problem(503, "temporarily-unavailable"));
        }
        if epoch.is_some_and(|v| *v != cut.epoch) {
            return Err(problem(410, "cursor-expired"));
        }
        if after > cut.revisions.last().map_or(0, |r| r.ordinal as u64) {
            return Err(invalid());
        }
        let mut answer = Format::Lines.response(events(&cut, after, limit)?);
        answer.headers_mut().insert(
            "bdp-change-epoch",
            header::HeaderValue::from_str(&cut.epoch).unwrap(),
        );
        Ok(answer)
    }
}
