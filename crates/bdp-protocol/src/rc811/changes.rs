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
    versioned: bool,
) -> Result<Answer, String> {
    let response = http
        .get(q.url(base)?)
        .header("BDP-Version", VERSION)
        .header("Accept", "application/jsonl")
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if response.status() != 200 {
        return checked(response, false).await;
    }
    let one = |key: &str| {
        let mut values = response.headers().get_all(key).iter();
        let value = values.next()?.to_str().ok()?;
        values.next().is_none().then_some(value.to_owned())
    };
    let epoch = one("bdp-change-epoch")
        .filter(|s| valid_epoch(s))
        .ok_or("missing or invalid epoch")?;
    if q.epoch.as_ref().is_some_and(|v| v != &epoch)
        || one("bdp-version").as_deref() != Some(VERSION)
        || !one("content-type").is_some_and(|v| {
            v.split(';')
                .next()
                .unwrap()
                .trim()
                .eq_ignore_ascii_case("application/jsonl")
        })
    {
        return Err("wrong Changes response".into());
    }
    if response.version() == reqwest::Version::HTTP_11
        || response.version() == reqwest::Version::HTTP_10
    {
        let length = one("content-length")
            .and_then(|s| s.parse::<u64>().ok())
            .is_some();
        let chunked = one("transfer-encoding").is_some_and(|s| s.eq_ignore_ascii_case("chunked"));
        if length == chunked {
            return Err("ambiguous or missing Changes framing".into());
        }
    }
    let bytes = response.bytes().await.map_err(|e| e.to_string())?.to_vec();
    let mut previous = q.after.unwrap_or_default();
    for (index, line) in bytes.split_inclusive(|b| *b == b'\n').enumerate() {
        if !line.ends_with(b"\n")
            || q.limit.is_some_and(|n| index as u64 >= n.get())
            || !crate::server::operation::unique_names(line)
        {
            return Err("invalid Changes record framing".into());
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
        previous = ordinal;
    }
    Ok(Answer {
        status: 200,
        bytes,
        links: vec![],
    })
}
