//! One atomic current-state file, sent verbatim once (Protocol §6.3).
use super::{checked, create::compile, transfer, Answer, JSON, VERSION};
use crate::server::operation::unique_names;
use serde_json::Value;
use std::sync::OnceLock;

pub struct Upload {
    bytes: Vec<u8>,
    ids: Vec<String>,
    packages: Option<usize>,
    policy: Option<String>,
    preview: Option<bool>,
}

impl Upload {
    pub fn new(
        bytes: Vec<u8>,
        policy: Option<String>,
        preview: Option<bool>,
    ) -> Result<Self, String> {
        if !matches!(policy.as_deref(), None | Some("skip" | "replace" | "fail")) {
            return Err("invalid conflict policy".into());
        }
        let (rows, packages) = transfer::decode(&bytes, true).map_err(|_| "invalid current backup")?;
        let ids = rows
            .into_iter()
            .map(|v| v["id"]["id"].as_str().unwrap().to_owned())
            .collect();
        Ok(Self {
            bytes,
            ids,
            packages,
            policy,
            preview,
        })
    }

    pub fn data_only(&self) -> bool {
        self.packages.is_some()
    }

    fn complete(&self, doc: &Value) -> bool {
        static REPORT: OnceLock<jsonschema::Validator> = OnceLock::new();
        if !REPORT.get_or_init(|| compile("ImportReport")).is_valid(doc)
            || ["acceptedThrough", "identities", "revisions"]
                .iter()
                .any(|k| doc.get(k).is_some())
        {
            return false;
        }
        let n = self.ids.len() as u64;
        let [Some(created), Some(updated), Some(unchanged), Some(skipped), Some(imported)] =
            ["created", "updated", "unchanged", "skipped", "imported"]
                .map(|k| doc[k].as_u64().filter(|&x| x <= n))
        else {
            return false;
        };
        if imported != created + updated + unchanged {
            return false;
        }
        let conflicts = doc["conflicts"].as_array().unwrap();
        let mut seen = std::collections::BTreeSet::new();
        for conflict in conflicts {
            let Some(index) = conflict["ordinal"]
                .as_u64()
                .filter(|&i| i > 0 && i <= n && seen.insert(i))
            else {
                return false;
            };
            if conflict
                .get("id")
                .is_some_and(|v| v["id"] != self.ids[index as usize - 1])
            {
                return false;
            }
        }
        let count = conflicts.len() as u64;
        match self.policy.as_deref() {
            Some("replace") => count == updated && skipped == 0 && imported == n,
            Some("skip") => count == skipped && updated == 0 && imported + skipped == n,
            _ => {
                skipped == 0
                    && updated == 0
                    && ((count == 0 && imported == n) || (count == 1 && imported == 0))
            }
        }
    }

    pub(super) fn offered(&self, caps: &Value) -> bool {
        let offer = &caps["intrinsics"]["import"];
        let fits = |key: &str, size: usize| {
            offer
                .get(key)
                .is_none_or(|v| v.as_u64().is_some_and(|n| n > 0 && n >= size as u64))
        };
        self.packages.is_none_or(|n| transfer::data_fits(offer, n, self.ids.len(), self.bytes.len()))
            && offer["atomic"] == true
            && offer["history"].is_boolean()
            && fits("maxBytes", self.bytes.len())
            && fits("maxRecords", self.ids.len())
            && offer
                .get("segmented")
                .is_none_or(|s| s["minLifetimeSeconds"].as_u64().is_some_and(|n| n > 0))
    }

    pub(super) async fn send(
        &self,
        http: &reqwest::Client,
        base: &url::Url,
        caps: &Value,
        fields: reqwest::header::HeaderMap,
    ) -> Result<Answer, String> {
        if !self.offered(caps) {
            return Err("atomic current Import unavailable for this file".into());
        }
        let mut url = base.join("-/import").unwrap();
        if let Some(policy) = &self.policy {
            url.query_pairs_mut().append_pair("conflict", policy);
        }
        if let Some(preview) = self.preview {
            url.query_pairs_mut()
                .append_pair("dryRun", if preview { "true" } else { "false" });
        }
        let unknown = if self.preview == Some(true) {
            "Import preview outcome unknown"
        } else {
            "Import outcome unknown"
        };
        let response = http
            .post(url)
            .headers(fields)
            .header("BDP-Version", VERSION)
            .header("Accept", JSON)
            .header("Content-Type", "application/jsonl")
            .body(self.bytes.clone())
            .send()
            .await
            .map_err(|_| unknown)?;
        let answer = checked(response, false).await.map_err(|_| unknown)?;
        if !unique_names(&answer.bytes)
            || (answer.status == 200 && !self.complete(&answer.json().map_err(|_| unknown)?))
        {
            return Err(unknown.into());
        }
        Ok(answer)
    }
}

#[test]
fn require_atomic_accounting() {
    use serde_json::json;
    let upload = Upload {
        bytes: vec![],
        packages: None,
        ids: vec!["a".into(), "b".into()],
        policy: Some("replace".into()),
        preview: Some(true),
    };
    let good = json!({"imported":2,"created":0,"updated":2,"unchanged":0,"skipped":0,
        "conflicts":[{"ordinal":2,"id":{"id":"b"},"reason":"different"},{"ordinal":1,"reason":"retired"}]});
    assert!(upload.complete(&good));
    for (pointer, value) in [
        ("/created", json!(1)),
        ("/skipped", json!(1)),
        ("/unchanged", Value::Null),
        ("/imported", json!(1)),
        ("/conflicts/0/id/id", json!("a")),
        ("/conflicts/1/ordinal", json!(2)),
        ("/conflicts/1/ordinal", json!(0)),
        ("/conflicts/1/ordinal", json!(3)),
    ] {
        let mut invalid = good.clone();
        *invalid.pointer_mut(pointer).unwrap() = value;
        assert!(!upload.complete(&invalid), "{pointer}");
    }
}

#[test]
fn only_data_import_offer_allows_an_unchanged_data_file() {
    use serde_json::json;
    let bytes = concat!(
        r#"{"kind":"data-export-begin","cursor":"cut","scope":"https://example.org/","requirements":[]}"#, "\n",
        r#"{"id":{"id":"item"},"type":"Note","body":{"memo": "text", "amount":1.00}}"#, "\n",
        r#"{"kind": "export-end", "count": 1}"#, "\n"
    ).as_bytes();
    for preview in [Some(false), Some(true), None] {
        let upload = Upload::new(bytes.to_vec(), None, preview).unwrap();
        assert!(upload.data_only());
        assert_eq!(upload.bytes, bytes);
        let mut caps = json!({"intrinsics":{"export":{"dataOnly":true},
            "import":{"history":false,"atomic":true}}});
        assert!(!upload.offered(&caps));
        caps["intrinsics"]["import"]["dataOnly"] = json!(false);
        assert!(!upload.offered(&caps));
        caps["intrinsics"]["import"]["dataOnly"] = json!(true);
        assert!(upload.offered(&caps));
        caps["intrinsics"]["import"]["dataOnlyLimits"] = json!({"maxBytes":bytes.len()-1});
        assert!(!upload.offered(&caps));
    }
    assert!(Upload::new(bytes[..bytes.len() - 1].to_vec(), None, None).is_err());
}
