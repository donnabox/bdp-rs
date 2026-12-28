//! Check a complete finite Changes window before exposing any of it.
use super::*;
use std::{num::NonZeroU64, sync::OnceLock};

pub struct Checkpoint {
    pub epoch: Option<String>,
    pub after: Option<u64>,
    pub limit: Option<NonZeroU64>,
}

fn valid_epoch(s: &str) -> bool {
    (1..=128).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}
impl Checkpoint {
    pub fn valid(&self) -> bool {
        self.epoch.as_deref().is_none_or(valid_epoch)
            && (self.after.unwrap_or_default() == 0 || self.epoch.is_some())
    }

    fn url(&self, base: &Url) -> Result<Url, String> {
        if !self.valid() {
            return Err("invalid checkpoint".into());
        }
        let mut url = base.join("-/changes").unwrap();
        if let Some(e) = &self.epoch {
            url.query_pairs_mut().append_pair("epoch", e);
        }
        if let Some(n) = self.after {
            url.query_pairs_mut().append_pair("after", &n.to_string());
        }
        if let Some(n) = self.limit {
            url.query_pairs_mut().append_pair("limit", &n.to_string());
        }
        Ok(url)
    }
}

pub(super) async fn catch_up(
    http: &reqwest::Client,
    base: &Url,
    q: &Checkpoint,
    caps: &Value,
    fields: reqwest::header::HeaderMap,
) -> Result<Answer, String> {
    let response = http
        .get(q.url(base)?)
        .headers(fields)
        .header("BDP-Version", VERSION)
        .header("Accept", "application/jsonl")
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if response.status() != 200 {
        return checked(response, false).await;
    }
    metadata::reply(caps, response.headers())?;
    let versioned = caps["scope"]["revisionModel"] == "versioned";
    finite_headers(&response)?;
    let epoch = checked_epoch(&response, q)?;
    let bytes = response.bytes().await.map_err(|e| e.to_string())?.to_vec();
    let mut previous = q.after.unwrap_or_default();
    for (index, line) in bytes.split_inclusive(|b| *b == b'\n').enumerate() {
        if !line.ends_with(b"\n") || q.limit.is_some_and(|n| index as u64 >= n.get()) {
            return Err("invalid Changes record framing".into());
        }
        previous = validate(base, versioned, &epoch, previous, line)?;
    }
    Ok(Answer {
        status: 200,
        bytes,
        terminal_fault: None,
        links: vec![],
    })
}

fn validate(
    base: &Url,
    versioned: bool,
    epoch: &str,
    previous: u64,
    line: &[u8],
) -> Result<u64, String> {
    if !crate::server::operation::unique_names(line) {
        return Err("ambiguous change event".into());
    }
    let value: Value = serde_json::from_slice(line).map_err(|e| e.to_string())?;
    static EVENT: OnceLock<jsonschema::Validator> = OnceLock::new();
    let ordinal = value["ordinal"].as_u64().ok_or("invalid ordinal")?;
    if ordinal <= previous
        || value["epoch"] != epoch
        || !EVENT
            .get_or_init(|| create::compile("ChangeEvent"))
            .is_valid(&value)
    {
        return Err("invalid or inconsistent change event".into());
    }
    if let Some(subject) = value.get("subject") {
        let pin = subject.get("rev");
        if !local_identity(base, subject)
            || id_path(subject["id"].as_str().ok_or("missing ID")?).is_err()
            || (versioned && !pin.and_then(Value::as_str).is_some_and(|s| !s.is_empty()))
            || (!versioned && pin.is_some())
        {
            return Err("invalid change subject".into());
        }
        if let Some(image) = value
            .get("representation")
            .or_else(|| value["content"].get("representation"))
        {
            if !local_identity(base, &image["id"])
                || image["id"]["id"] != subject["id"]
                || image["id"].get("rev") != pin
                || image["body"].is_null()
                || image["retired"] == true
            {
                return Err("inconsistent change image".into());
            }
        }
    }
    Ok(ordinal)
}
fn checked_epoch(response: &reqwest::Response, q: &Checkpoint) -> Result<String, String> {
    let mut epochs = response.headers().get_all("bdp-change-epoch").iter();
    let epoch = epochs
        .next()
        .and_then(|v| v.to_str().ok())
        .filter(|s| valid_epoch(s))
        .ok_or("missing or invalid epoch")?
        .to_owned();
    if epochs.next().is_some() || q.epoch.as_ref().is_some_and(|v| v != &epoch) {
        return Err("inconsistent Changes epoch".into());
    }
    Ok(epoch)
}

pub type Sink = fn(&[u8]) -> std::io::Result<()>;

#[derive(Default)]
struct Frame {
    id: Option<String>,
    data: Vec<u8>,
    line: Vec<u8>,
    cr: bool,
}

impl Frame {
    fn push(&mut self, byte: u8) -> Result<Option<(String, Vec<u8>)>, String> {
        let skip = self.cr && byte == b'\n';
        self.cr = byte == b'\r';
        if skip {
            return Ok(None);
        }
        if !matches!(byte, b'\r' | b'\n') {
            self.line.push(byte);
            return Ok(None);
        }
        let line = std::str::from_utf8(&self.line).map_err(|_| "invalid SSE text")?;
        if line.is_empty() {
            if self.data.is_empty() && self.id.is_none() {
                return Ok(None);
            }
            let id = self.id.take().ok_or("missing change ID")?;
            return Ok(Some((id, std::mem::take(&mut self.data))));
        }
        let (field, value) = line.split_once(':').unwrap_or((line, ""));
        let value = value.strip_prefix(' ').unwrap_or(value);
        match field {
            "id" => {
                if self.id.replace(value.into()).is_some() {
                    return Err("duplicate change ID".into());
                }
            }
            "data" => {
                self.data.extend_from_slice(value.as_bytes());
                self.data.push(b'\n');
            }
            _ => {}
        }
        self.line.clear();
        Ok(None)
    }
}

pub(super) async fn follow(
    base: &Url,
    q: &Checkpoint,
    caps: &Value,
    fields: reqwest::header::HeaderMap,
    sink: Sink,
) -> Result<Answer, String> {
    // A live log can wait indefinitely between commits. Do not inherit the
    // finite discovery timeout, reconnect or advance a checkpoint implicitly.
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .no_proxy()
        .connect_timeout(std::time::Duration::from_secs(15))
        .build()
        .map_err(|e| e.to_string())?;
    let mut response = client
        .get(q.url(base)?)
        .headers(fields)
        .header("BDP-Version", VERSION)
        .header("Accept", "text/event-stream")
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if response.status() != 200 {
        return checked(response, false).await;
    }
    metadata::reply(caps, response.headers())?;
    let versioned = caps["scope"]["revisionModel"] == "versioned";
    let headers = response.headers();
    if headers.get_all("bdp-version").iter().count() != 1
        || headers["bdp-version"] != VERSION
        || headers.get_all("content-type").iter().count() != 1
        || !headers["content-type"].to_str().is_ok_and(|s| {
            s.split(';')
                .next()
                .unwrap()
                .trim()
                .eq_ignore_ascii_case("text/event-stream")
        })
    {
        return Err("invalid Changes stream headers".into());
    }
    let epoch = checked_epoch(&response, q)?;
    let mut previous = q.after.unwrap_or_default();
    let mut frame = Frame::default();
    let mut delivered = 0;
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| "interrupted Changes stream")?
    {
        for &byte in &chunk {
            if let Some((id, data)) = frame.push(byte)? {
                let ordinal = validate(base, versioned, &epoch, previous, &data)?;
                if id != format!("{epoch}:{ordinal}") {
                    return Err("inconsistent change ID".into());
                }
                let mut out = format!("id: {id}\n");
                for line in std::str::from_utf8(&data).unwrap().split_terminator('\n') {
                    out.push_str("data: ");
                    out.push_str(line);
                    out.push('\n');
                }
                out.push('\n');
                sink(out.as_bytes()).map_err(|e| e.to_string())?;
                previous = ordinal;
                delivered += 1;
                if q.limit.is_some_and(|n| delivered == n.get()) {
                    return Ok(Answer {
                        status: 200,
                        bytes: vec![],
                        terminal_fault: None,
                        links: vec![],
                    });
                }
            }
        }
    }
    Err("interrupted Changes stream".into())
}

#[test]
fn frame_boundaries() {
    fn parse(data: &[u8]) -> Result<Vec<(String, Vec<u8>)>, String> {
        let mut f = Frame::default();
        data.iter().filter_map(|b| f.push(*b).transpose()).collect()
    }
    for sep in ["\n", "\r\n", "\r"] {
        let text = [": comment", "", "id: a:2", "data: {", "data: }", "", ""].join(sep);
        assert_eq!(
            parse(text.as_bytes()).unwrap(),
            vec![("a:2".into(), b"{\n}\n".to_vec())]
        );
    }
    assert!(parse(b"id:a:2\ndata: {}\n").unwrap().is_empty());
    assert!(parse(b"data:{}\n\n").is_err());
    assert!(parse(b"id:a:2\nid:a:2\ndata:{}\n\n").is_err());
}
