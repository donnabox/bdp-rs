//! Finite installed Call presentations. Validate before releasing the original
//! bytes. A non-success before presentation still uses normal settlement.
use super::*;
use crate::rc811::{PAGE, continuation, markdown};
use reqwest::header::HeaderMap;

#[derive(Copy, Clone, PartialEq)]
pub(super) enum Delivery {
    Json,
    Markdown,
    Page,
    Lines,
    Events,
}

impl Delivery {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Json => "json",
            Self::Markdown => "markdown",
            Self::Page => "page",
            Self::Lines => "jsonl",
            Self::Events => "sse",
        }
    }
    pub(super) fn mime(self) -> &'static str {
        match self {
            Self::Json => JSON,
            Self::Markdown => "text/markdown",
            Self::Page => PAGE,
            Self::Lines => "application/jsonl",
            Self::Events => "text/event-stream",
        }
    }
    pub(super) fn is_stream(self, h: &HeaderMap) -> bool {
        if !matches!(self, Self::Lines | Self::Events)
            || h.get_all("content-type").iter().count() != 1
        {
            return false;
        }
        let Ok(raw) = h["content-type"].to_str() else {
            return false;
        };
        let mut p = raw.split(';').map(str::trim);
        p.next().unwrap().eq_ignore_ascii_case(self.mime())
            && p.next()
                .is_none_or(|s| s.eq_ignore_ascii_case("charset=utf-8"))
            && p.next().is_none()
    }
    pub(super) fn accepts(
        self,
        expected: &Expected<'_>,
        status: u16,
        headers: &HeaderMap,
        bytes: &[u8],
        caps: &Value,
    ) -> bool {
        if self == Self::Json || status != 200 {
            return expected.accepts(caps, status, headers, bytes);
        }
        if expected.accepts(caps, status, headers, bytes) {
            // The only 200 JSON alternative to the requested representation.
            let Ok(doc) = serde_json::from_slice::<Value>(bytes) else {
                return false;
            };
            let outcome = if expected.get { &doc } else { &doc["outcome"] };
            return outcome["kind"] == "canceled";
        }
        if headers.get_all("content-type").iter().count() != 1 {
            return false;
        }
        let Ok(raw) = headers["content-type"].to_str() else {
            return false;
        };
        let mut parts = raw.split(';').map(str::trim);
        let ty = parts.next().unwrap();
        let mut page = false;
        let mut charset = false;
        for param in parts {
            if param.eq_ignore_ascii_case("charset=utf-8") && !charset {
                charset = true;
            } else if param.eq_ignore_ascii_case("bdp=page") && !page {
                page = true;
            } else {
                return false;
            }
        }
        let doc = match self {
            Self::Markdown if !page && ty.eq_ignore_ascii_case("text/markdown") => {
                let resource = !matches!(expected.member, Member::List | Member::Delete);
                let Ok(doc) = markdown::value(bytes, resource) else {
                    return false;
                };
                doc
            }
            Self::Page if page && ty.eq_ignore_ascii_case(JSON) && unique_names(bytes) => {
                let Ok(doc) = serde_json::from_slice::<Value>(bytes) else {
                    return false;
                };
                doc
            }
            _ => return false,
        };
        // No page size was requested. Markdown delivers the ordinary value,
        // including an array for List. Only machine Page has a wrapper.
        if self == Self::Markdown {
            return (!expected.get || crate::rc811::metadata::reply(caps, headers).is_ok())
                && expected.success(&doc);
        }
        if crate::rc811::metadata::reply(caps, headers).is_err() {
            return false;
        }
        let Some(items) = doc["items"].as_array() else {
            return false;
        };
        if let Some(next) = doc.get("next") {
            if items.is_empty()
                || !next
                    .as_str()
                    .is_some_and(|s| continuation(expected.base, s).is_ok())
            {
                return false;
            }
        }
        !caps["pages"]["maxPageSize"]
            .as_u64()
            .is_some_and(|max| items.len() as u64 > max)
            && expected.success(&doc["items"])
    }
    pub(super) fn preview_matches(self, map: &Operator, address: &str, bytes: &[u8]) -> bool {
        if self == Self::Markdown && bytes.starts_with(b"---\n") {
            return markdown::value(bytes, false).is_ok_and(|v| map.preview_token(address, &v));
        }
        map.preview_matches(address, bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn markdown_identity_and_early_json() {
        let url = Url::parse("http://127.0.0.1:811/v-bdp/").unwrap();
        let args = json!({"target":{"id":"a","rev":"r"}});
        let expected = Expected {
            base: &url,
            member: Member::Show,
            arguments: &args,
            get: true,
            versioned: true,
        };
        let mut h = HeaderMap::new();
        h.insert("content-type", "text/markdown".parse().unwrap());
        for (id, ok) in [("a", true), ("b", false)] {
            let doc = json!({"type":"Bin","$bdp":{"id":{"id":id,"rev":"r"}},"title":"A"});
            let bytes = format!("---\n{doc}\n---\n");
            assert_eq!(
                Delivery::Markdown.accepts(&expected, 200, &h, bytes.as_bytes(), &Value::Null),
                ok
            );
        }
        let caps = json!({"replyMetadata":[{"name":"Result","required":true,"type":{"kind":"scalar","of":"bool"}}]});
        let doc = json!({"type":"Bin","$bdp":{"id":{"id":"a","rev":"r"}},"title":"A"});
        let bytes = format!("---\n{doc}\n---\n");
        assert!(!Delivery::Markdown.accepts(&expected, 200, &h, bytes.as_bytes(), &caps));
        h.insert("bdp-meta-result", "false".parse().unwrap());
        assert!(Delivery::Markdown.accepts(&expected, 200, &h, bytes.as_bytes(), &caps));
        h.remove("bdp-meta-result");
        h.insert("content-type", JSON.parse().unwrap());
        let canceled = br#"{"kind":"canceled"}"#;
        assert!(!Delivery::Markdown.accepts(&expected, 200, &h, canceled, &Value::Null));
        h.insert("bdp-call-id", r#""c""#.parse().unwrap());
        h.insert("bdp-cause", r#""c""#.parse().unwrap());
        assert!(Delivery::Markdown.accepts(&expected, 200, &h, canceled, &Value::Null));
    }
}
