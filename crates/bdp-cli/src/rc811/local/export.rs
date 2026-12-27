//! Complete current backups for the dedicated local resource-only log.
//! The anonymous development principal can see every durable record.
use super::*;
use bdp_postgres::history::Journal;

fn current(base: &str, cut: Journal) -> String {
    // Retirements advance the log, but do not contribute a live file row.
    let ordinal = cut.revisions.last().map_or(0, |r| r.ordinal);
    let mut live = BTreeMap::new();
    for row in cut.revisions {
        if row.operation == "delete" {
            live.remove(&row.id);
        } else {
            live.insert(row.id, row.representation);
        }
    }
    let mut data = json!({"kind":"export-begin","scope":format!("{base}/"),
        "cursor":uuid::Uuid::new_v4().to_string(),"changeEpoch":cut.epoch,
        "changeOrdinal":ordinal,"history":false})
    .to_string();
    data.push('\n');
    for row in live.values() {
        data.push_str(row);
        data.push('\n');
    }
    data.push_str(&json!({"kind":"export-end","count":live.len()}).to_string());
    data.push('\n');
    data
}

impl Local {
    pub(super) async fn export(&self, q: &BTreeMap<String, String>) -> Result<Answer, Answer> {
        match q.get("history").map(String::as_str) {
            Some("true") => return Err(problem(501, "capability-not-supported")),
            Some("false") | None => {}
            _ => return Err(invalid()),
        }
        let cut = self
            .store
            .journal()
            .await
            .map_err(|_| problem(503, "temporarily-unavailable"))?;
        let body = current(&self.base, cut);
        let proof = self
            .evidence
            .as_ref()
            .map(|_| evidence::Export(evidence::digest(body.as_bytes()), body.len()));
        let mut response = Format::Lines.response(body);
        if let Some(p) = proof {
            response.extensions_mut().insert(p);
        }
        Ok(response)
    }
}
