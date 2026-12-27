//! Revision windows refer to a resource and its immutable starting cut.
//! Anonymous single-scope development server only, Protocol §4.4.
use super::*;

#[derive(Default)]
pub(super) struct History(std::sync::Mutex<BTreeMap<String, Position>>);
struct Position {
    id: String,
    rows: Arc<Vec<String>>,
    start: usize,
    successors: BTreeMap<usize, String>,
}
impl Local {
    pub(super) async fn revisions(
        &self,
        id: &str,
        q: &BTreeMap<String, String>,
        format: Format,
    ) -> Result<Answer, Answer> {
        let limit = match q.get("limit") {
            Some(v)
                if !v.is_empty()
                    && v.bytes().all(|b| b.is_ascii_digit())
                    && v.bytes().any(|b| b != b'0') =>
            {
                v.parse().unwrap_or(usize::MAX)
            }
            Some(_) => return Err(invalid()),
            None => usize::MAX,
        };
        let after = q.get("after");
        let (rows, start) = if let Some(token) = after {
            let positions = self.history.0.lock().unwrap();
            let p = positions
                .get(token)
                .filter(|p| p.id == id)
                .ok_or_else(invalid)?;
            (p.rows.clone(), p.start)
        } else {
            let cut = self
                .store
                .journal()
                .await
                .map_err(|_| problem(503, "temporarily-unavailable"))?;
            let rows: Vec<_> = cut
                .revisions
                .into_iter()
                .filter(|row| row.id == id)
                .map(|row| row.representation)
                .collect();
            if rows.is_empty() {
                return Err(missing());
            }
            (Arc::new(rows), 0)
        };
        let end = start.saturating_add(limit).min(rows.len());
        let mut response = self.collection(rows[start..end].to_vec(), format, None, None)?;
        if end < rows.len() {
            let mut positions = self.history.0.lock().unwrap();
            let allocate = || uuid::Uuid::new_v4().to_string();
            let token = match after {
                Some(key) => positions
                    .get_mut(key)
                    .unwrap()
                    .successors
                    .entry(end)
                    .or_insert_with(allocate)
                    .clone(),
                None => allocate(),
            };
            positions.entry(token.clone()).or_insert_with(|| Position {
                id: id.into(),
                rows,
                start: end,
                successors: BTreeMap::new(),
            });
            let path = id
                .split('/')
                .map(bdp_protocol::http::pct_encode)
                .collect::<Vec<_>>()
                .join("/");
            let preference = q
                .get("bdp-format")
                .map_or_else(String::new, |v| format!("&bdp-format={v}"));
            let link = format!(
                "<{}/{path}/-/revisions?after={token}&limit={}{preference}>; rel=\"next\"",
                self.base, q["limit"]
            );
            response.headers_mut().insert(
                header::LINK,
                header::HeaderValue::from_str(&link).map_err(|_| invalid())?,
            );
        }
        Ok(response)
    }
}
