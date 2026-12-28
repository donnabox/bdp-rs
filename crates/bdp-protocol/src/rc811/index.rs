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
    Page,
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
            IndexMedia::Page => super::PAGE,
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
            IndexMedia::Json | IndexMedia::Page => {
                let answer = checked(response, media == IndexMedia::Page).await?;
                if answer.status == 200 {
                    if !unique_names(&answer.bytes) {
                        return Err("ambiguous index".into());
                    }
                    let value = answer.json()?;
                    let rows = if media == IndexMedia::Page {
                        page_rows(&value, base, caps)?
                    } else {
                        value.as_array().ok_or("expected index array")?
                    };
                    for row in rows {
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

fn page_rows<'a>(value: &'a Value, base: &Url, caps: &Value) -> Result<&'a [Value], String> {
    let items = value["items"].as_array().ok_or("missing index items")?;
    if value
        .as_object()
        .is_none_or(|v| v.keys().any(|k| k != "items" && k != "next"))
        || caps["pages"]["maxPageSize"]
            .as_u64()
            .is_some_and(|max| items.len() as u64 > max)
    {
        return Err("invalid index page".into());
    }
    if let Some(next) = value.get("next") {
        super::continuation(base, next.as_str().ok_or("invalid index next")?)?;
    }
    Ok(items)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn index_pages_allow_empty_intermediate_but_require_a_local_position() {
        for root in ["https://example.org/", "https://example.org/v-bdp/"] {
            let base = Url::parse(root).unwrap();
            let caps = json!({"pages":{"maxPageSize":1}});
            let next = format!("{root}-/pages/opaque%2520position");
            for value in [
                json!({"items":[]}),
                json!({"items":[],"next":next}),
                json!({"items":[{}]}),
            ] {
                assert!(page_rows(&value, &base, &caps).is_ok());
            }
            for value in [
                json!([]),
                json!({}),
                json!({"items":{}}),
                json!({"items":[{},{}]}),
                json!({"items":[],"next":null}),
                json!({"items":[],"extra":0}),
                json!({"items":[],"next":"https://elsewhere.example.org/-/pages/p"}),
                json!({"items":[],"next":"https://example.org/other/-/pages/p"}),
                json!({"items":[],"next":format!("{root}-/pages/")}),
            ] {
                assert!(page_rows(&value, &base, &caps).is_err(), "{value}");
            }
        }
    }
}
