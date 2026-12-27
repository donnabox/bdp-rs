//! Resource-only Changes for the dedicated local journal (Protocol §4.5).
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

#[derive(Default)]
struct Batch {
    bytes: String,
    count: u64,
    last: u64,
}

fn events(cut: &Journal, after: u64, limit: u64, sse: bool) -> Result<Batch, Answer> {
    let unavailable = || problem(503, "temporarily-unavailable");
    let mut output = Batch::default();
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
        output.count += 1;
        output.last = row.ordinal as u64;
        if sse {
            output
                .bytes
                .push_str(&format!("id: {}:{}\ndata: ", cut.epoch, row.ordinal));
        }
        output
            .bytes
            .push_str(&serde_json::to_string(&event).map_err(|_| unavailable())?);
        output.bytes.push_str(if sse { "\n\n" } else { "\n" });
    }
    Ok(output)
}

impl Local {
    pub(super) async fn changes(
        &self,
        q: &BTreeMap<String, String>,
        format: Format,
        headers: &hyper::HeaderMap,
    ) -> Result<Answer, Answer> {
        let limit = q
            .get("limit")
            .map(|v| decimal(v))
            .transpose()?
            .unwrap_or(u64::MAX);
        let sse = format == Format::Events;
        let mut ids = headers.get_all("last-event-id").iter();
        let (epoch, after) = match (sse, ids.next()) {
            (true, Some(id)) => {
                if ids.next().is_some() {
                    return Err(invalid());
                }
                let (e, pos) = id
                    .to_str()
                    .ok()
                    .and_then(|v| v.split_once(':'))
                    .ok_or_else(invalid)?;
                (Some(e), decimal(pos)?)
            }
            _ => (
                q.get("epoch").map(String::as_str),
                q.get("after").map(|v| decimal(v)).transpose()?.unwrap_or(0),
            ),
        };
        if limit == 0 || (after > 0 && epoch.is_none()) || epoch.is_some_and(|v| !epoch_valid(v)) {
            return Err(invalid());
        }
        let cut = projected_cut(&self.store, self.catalog.as_deref(), At::Commit).await?;
        if !epoch_valid(&cut.epoch) {
            return Err(problem(503, "temporarily-unavailable"));
        }
        if epoch.is_some_and(|v| v != cut.epoch) {
            return Err(problem(410, "cursor-expired"));
        }
        if after > cut.revisions.last().map_or(0, |r| r.ordinal as u64) {
            return Err(invalid());
        }
        let batch = events(&cut, after, limit, sse)?;
        let mut answer = if sse {
            follow(
                self.store.clone(),
                self.catalog.clone(),
                cut.epoch.clone(),
                batch,
                after,
                limit,
            )
        } else {
            Format::Lines.response(batch.bytes)
        };
        answer.headers_mut().insert(
            "bdp-change-epoch",
            header::HeaderValue::from_str(&cut.epoch).unwrap(),
        );
        Ok(answer)
    }
}

// Poll only while the HTTP body is being consumed. There is no detached
// reader. Dropping the connection drops the pending stream. A fault after
// headers must break framing rather than deliver a clean end of stream.
fn follow(
    store: Arc<PgScope>,
    catalog: Option<Arc<Installation>>,
    epoch: String,
    first: Batch,
    after: u64,
    limit: u64,
) -> Answer {
    use http_body_util::StreamBody;
    use hyper::body::Frame;
    use std::io::Error;
    let state = (store, catalog, epoch, Some(first), after, limit);
    let stream = futures_util::stream::try_unfold(
        state,
        |(store, catalog, epoch, mut pending, after, remaining)| async move {
            if remaining == 0 {
                return Ok::<_, Error>(None);
            }
            loop {
                let batch = if let Some(batch) = pending.take() {
                    batch
                } else {
                    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
                    let cut = projected_cut(&store, catalog.as_deref(), At::Commit)
                        .await
                        .map_err(|_| Error::other("journal unavailable"))?;
                    if cut.epoch != epoch
                        || cut.revisions.last().map_or(0, |r| r.ordinal as u64) < after
                    {
                        return Err(Error::other("journal replaced"));
                    }
                    events(&cut, after, remaining, true)
                        .map_err(|_| Error::other("invalid journal"))?
                };
                if batch.count != 0 {
                    let frame = Frame::data(Bytes::from(batch.bytes));
                    return Ok(Some((
                        frame,
                        (
                            store,
                            catalog,
                            epoch,
                            None,
                            batch.last,
                            remaining - batch.count,
                        ),
                    )));
                }
            }
        },
    );
    Response::builder()
        .header(header::CONTENT_TYPE, "text/event-stream")
        .body(StreamBody::new(stream).boxed_unsync())
        .unwrap()
}
