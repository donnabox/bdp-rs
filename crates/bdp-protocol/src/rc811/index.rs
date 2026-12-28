//! Whole inventories (Protocol §§4.6–4.7). No authorization is inferred.
use super::{Answer, Url, VERSION, Value, checked, finite_headers, markdown, metadata, whole};
use crate::server::operation::unique_names;
use std::collections::HashSet;

#[derive(Clone, Copy)]
pub enum Index {
    Types,
    Operations,
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum IndexMedia {
    Json,
    Jsonl,
    Markdown,
}

impl Index {
    pub(super) async fn read(
        self,
        http: &reqwest::Client,
        base: &Url,
        media: IndexMedia,
        caps: &Value,
    ) -> Result<Answer, String> {
        self.request(http, base, media, caps, Default::default())
            .await
    }

    pub(super) async fn request(
        self,
        http: &reqwest::Client,
        base: &Url,
        media: IndexMedia,
        caps: &Value,
        fields: reqwest::header::HeaderMap,
    ) -> Result<Answer, String> {
        let path = match self {
            Self::Types => "-/types",
            Self::Operations => "-/operations",
        };
        let url = base.join(path).map_err(|e| e.to_string())?;
        let accept = match media {
            IndexMedia::Json => super::JSON,
            IndexMedia::Jsonl => "application/jsonl",
            IndexMedia::Markdown => "text/markdown",
        };
        let response = http
            .get(url)
            .headers(fields)
            .header("BDP-Version", VERSION)
            .header("Accept", accept)
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if response.status() != 200 {
            return checked(response, false).await;
        }
        metadata::reply(caps, response.headers())?;
        let mut ids = HashSet::new();
        let mut check = |row: &Value| {
            let kind = match self {
                Self::Types => {
                    matches!(row["type"].as_str(), Some("BeadType" | "RelationshipType"))
                }
                Self::Operations => row["type"] == "Operation",
            };
            if !kind
                || !whole(base, caps, row)
                || !row["body"].is_object()
                || row["retired"] == true
                || !ids.insert(row["id"]["id"].as_str().unwrap().to_owned())
            {
                return Err("invalid or duplicate installed descriptor".to_string());
            }
            Ok(())
        };
        match media {
            IndexMedia::Markdown => markdown::receive(response).await,
            IndexMedia::Json => {
                let answer = checked(response, false).await?;
                if answer.status == 200 {
                    if !unique_names(&answer.bytes) {
                        return Err("ambiguous index".into());
                    }
                    let rows = answer.json()?;
                    for row in rows.as_array().ok_or("expected index array")? {
                        check(row)?;
                    }
                }
                Ok(answer)
            }
            IndexMedia::Jsonl => {
                finite_headers(&response)?;
                let bytes = response.bytes().await.map_err(|e| e.to_string())?.to_vec();
                for line in bytes.split_inclusive(|b| *b == b'\n') {
                    if !line.ends_with(b"\n") || !unique_names(line) {
                        return Err("incomplete or ambiguous index row".into());
                    }
                    check(&serde_json::from_slice(line).map_err(|e| e.to_string())?)?;
                }
                Ok(Answer {
                    status: 200,
                    bytes,
                    links: vec![],
                    terminal_fault: None,
                })
            }
        }
    }
}
