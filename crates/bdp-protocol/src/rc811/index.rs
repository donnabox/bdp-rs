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
    /// Consume the entire bounded Markdown index for local presentation.
    /// Returns a validated array, never the prose or a partial result.
    MarkdownPages,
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
        let accept = match media {
            IndexMedia::Json => super::JSON,
            IndexMedia::Page => super::PAGE,
            IndexMedia::Jsonl => "application/jsonl",
            IndexMedia::Markdown => "text/markdown",
            IndexMedia::MarkdownPages => {
                let size = caps["pages"]["maxPageSize"]
                    .as_u64()
                    .unwrap_or(100)
                    .clamp(1, 100);
                let mut url = url;
                url.set_query(Some(&format!("bdp-page-size={size}")));
                let mut seen = HashSet::new();
                let mut rows = Vec::new();
                loop {
                    let mut answer = super::target_get(
                        http,
                        url,
                        caps,
                        fields.clone(),
                        super::ReadMedia::Markdown,
                    )
                    .await?;
                    if answer.status != 200 {
                        return Ok(answer);
                    }
                    let doc = markdown::value(&answer.bytes, false)?;
                    let (items, successor) = page_rows(&doc, base, caps)?;
                    if items.len() as u64 > size {
                        return Err("oversized index page".into());
                    }
                    for row in items {
                        check(row)?;
                    }
                    rows.extend_from_slice(items);
                    // Empty intermediate pages are legal on either index.
                    let Some(next) = successor else {
                        answer.bytes = serde_json::to_vec(&rows).map_err(|e| e.to_string())?;
                        return Ok(answer);
                    };
                    url = next;
                    if !seen.insert(url.clone()) {
                        return Err("repeated index continuation".into());
                    }
                }
            }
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
        match media {
            IndexMedia::Markdown => {
                // Without a page request the front matter is the whole
                // inventory. Validate it before forwarding the original bytes.
                let answer = markdown::receive(response).await?;
                let doc = markdown::value(&answer.bytes, false)?;
                for row in doc.as_array().ok_or("expected index array")? {
                    check(row)?;
                }
                Ok(answer)
            }
            IndexMedia::MarkdownPages => {
                unreachable!("walk completed before single-response request")
            }
            IndexMedia::Json | IndexMedia::Page => {
                let answer = checked(response, media == IndexMedia::Page).await?;
                if answer.status == 200 {
                    if !unique_names(&answer.bytes) {
                        return Err("ambiguous index".into());
                    }
                    let value = answer.json()?;
                    let rows = if media == IndexMedia::Page {
                        page_rows(&value, base, caps)?.0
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

pub(super) fn page_rows<'a>(
    value: &'a Value,
    base: &Url,
    caps: &Value,
) -> Result<(&'a [Value], Option<Url>), String> {
    let items = value["items"].as_array().ok_or("missing page items")?;
    if value
        .as_object()
        .is_none_or(|v| v.keys().any(|k| k != "items" && k != "next"))
        || caps["pages"]["maxPageSize"]
            .as_u64()
            .is_some_and(|max| items.len() as u64 > max)
    {
        return Err("invalid page".into());
    }
    let next = value
        .get("next")
        .map(|v| super::continuation(base, v.as_str().ok_or("invalid page next")?))
        .transpose()?;
    Ok((items, next))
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
                json!({"items":[],"next":format!("{next}#fragment")}),
                json!({"items":[],"next":format!("{next}/extra")}),
                json!({"items":[],"next":next.replace("://","://me@")}),
            ] {
                assert!(page_rows(&value, &base, &caps).is_err(), "{value}");
            }
        }
    }

    #[tokio::test]
    async fn empty_markdown_index_page_preserves_target_and_context() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        for mount in ["/", "/v-bdp/"] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let root = format!("http://{}{mount}", listener.local_addr().unwrap());
            let (base, http) = super::super::endpoint(&root).unwrap();
            let suffix = "-/pages/a%2Bb?bdp-format=markdown";
            let descriptor = json!({"id":{"id":"x","rev":"r"},"type":"Operation","body":{}});
            let expected = json!([descriptor]);
            let server = tokio::spawn(async move {
                for (target, page) in [
                    (
                        "-/operations?bdp-page-size=2",
                        json!({"items":[],"next":format!("{root}{suffix}")}),
                    ),
                    (suffix, json!({"items":[descriptor]})),
                ] {
                    let (stream, _) = listener.accept().await.unwrap();
                    let mut stream = BufReader::new(stream);
                    let mut lines = (&mut stream).lines();
                    assert_eq!(
                        lines.next_line().await.unwrap().unwrap(),
                        format!("GET {mount}{target} HTTP/1.1")
                    );
                    let mut headers = Vec::new();
                    while let Some(line) = lines.next_line().await.unwrap() {
                        if line.is_empty() {
                            break;
                        }
                        headers.push(line.to_ascii_lowercase());
                    }
                    for h in [
                        "accept: text/markdown",
                        "bdp-request-metadata: {\"app\":false}",
                        &format!("bdp-version: {VERSION}"),
                    ] {
                        assert!(headers.iter().any(|v| v == h));
                    }
                    let body = match (mount, target) {
                        ("/", _) => format!("---\n{page}\n---\nignored summary"),
                        (_, t) if t == suffix => "---\n{items: [{id: {id: x, rev: r}, type: Operation, body: {}}]}\n---\n".to_owned(),
                        _ => format!("---\nitems: []\nnext: '{root}{suffix}'\n---\n"),
                    };
                    stream.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: text/markdown\r\nBDP-Version: {VERSION}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
                }
            });
            let mut fields = reqwest::header::HeaderMap::new();
            fields.insert("bdp-request-metadata", r#"{"app":false}"#.parse().unwrap());
            let caps = json!({"scope":{"revisionModel":"versioned"},"pages":{"maxPageSize":2}});
            let result = Index::Operations
                .request(&http, &base, IndexMedia::MarkdownPages, &caps, fields)
                .await
                .unwrap();
            assert_eq!(result.json().unwrap(), expected);
            server.await.unwrap();
        }
    }
    #[tokio::test]
    async fn redirected_indexes_validate_before_returning_source() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        for (index, kind) in [(Index::Types, "BeadType"), (Index::Operations, "Operation")] {
            let row = format!("{{id: {{id: a, rev: r}}, type: {kind}, body: {{n: 007}}}}");
            for (front, accepted) in [
                ("[]".to_owned(), true),
                (format!("- {row}"), true),
                (format!("[{row},{row}]"), false),
                (format!("[{}]", row.replace("007", "!!str 1")), false),
                ("items: []".to_owned(), false),
                (
                    format!("[{}]", row.replace("n: 007", r#"n: 1, "\u006e": 2"#)),
                    false,
                ),
            ] {
                let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                let root = format!("http://{}/v-bdp/", listener.local_addr().unwrap());
                let (base, http) = super::super::endpoint(&root).unwrap();
                let source = format!("---\n{front}\n---\n# Summary\r\n");
                let bytes = source.clone();
                let server = tokio::spawn(async move {
                    let (stream, _) = listener.accept().await.unwrap();
                    let mut stream = BufReader::new(stream);
                    let mut lines = (&mut stream).lines();
                    while let Some(line) = lines.next_line().await.unwrap() {
                        if line.is_empty() {
                            break;
                        }
                    }
                    stream.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: text/markdown\r\nBDP-Version: {VERSION}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{bytes}",bytes.len()).as_bytes()).await.unwrap();
                });
                let caps = json!({"scope":{"revisionModel":"versioned"}});
                let answer = index
                    .request(
                        &http,
                        &base,
                        IndexMedia::Markdown,
                        &caps,
                        Default::default(),
                    )
                    .await;
                server.await.unwrap();
                if accepted {
                    assert_eq!(answer.unwrap().bytes, source.as_bytes());
                } else {
                    assert!(answer.is_err(), "{front}");
                }
            }
        }
    }
}
