//! Protocol §3.2 and §4.8. A Page is not ordinary JSON on an initial GET.
use super::*;
use crate::PageKind;
use serde_json::value::RawValue;

#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum Format {
    Json,
    Markdown,
    Lines,
    Events,
    Page,
}
use Format::*;

impl Format {
    fn media(self) -> &'static str {
        match self {
            Json => "application/json",
            Markdown => "text/markdown",
            Lines => "application/jsonl",
            Events => "text/event-stream",
            Page => "application/json;bdp=page",
        }
    }
    pub(super) fn response(self, text: String) -> Answer {
        Response::builder()
            .header(header::CONTENT_TYPE, self.media())
            .body(fixed(Bytes::from(text)))
            .unwrap()
    }
}

// A more specific q=0 must win over a positive wildcard. Use maximum
// quality among equal specificity ranges across all Accept lines.
pub(super) fn score(format: Format, headers: &http::HeaderMap, initial: bool) -> f32 {
    quality(format, headers, initial, false)
}

pub(super) fn explicit_markdown(headers: &http::HeaderMap) -> bool {
    quality(Markdown, headers, true, true) > 0.
}

fn quality(format: Format, headers: &http::HeaderMap, initial: bool, exact: bool) -> f32 {
    let (name, _) = format
        .media()
        .split_once(';')
        .unwrap_or((format.media(), ""));
    let major = name.split_once('/').unwrap().0;
    let mut best = (0, 0.0_f32);
    for line in headers.get_all(header::ACCEPT) {
        'ranges: for range in line.to_str().unwrap_or("").split(',') {
            let mut parts = range.split(';').map(str::trim);
            let media = parts.next().unwrap_or_default().to_ascii_lowercase();
            if exact && media != name {
                continue;
            }
            let mut specificity = if media == name {
                3
            } else if media.strip_suffix("/*") == Some(major) {
                2
            } else if media == "*/*" {
                1
            } else {
                continue;
            };
            let mut q = 1.0_f32;
            for part in parts {
                let Some((k, v)) = part.split_once('=') else {
                    continue 'ranges;
                };
                let value = v.trim().trim_matches('"');
                if k.trim().eq_ignore_ascii_case("q") {
                    q = value.parse().unwrap_or(-1.);
                    if !(0.0..=1.0).contains(&q) {
                        continue 'ranges;
                    }
                } else if format == Page
                    && k.trim().eq_ignore_ascii_case("bdp")
                    && value == "page"
                    && media == name
                {
                    specificity = 4;
                } else {
                    continue 'ranges;
                }
            }
            if format == Page && initial && specificity != 4 {
                continue;
            }
            if (specificity, q) > best {
                best = (specificity, q)
            }
        }
    }
    best.1
}

pub(super) fn choose(
    target: &Target<'_>,
    headers: &http::HeaderMap,
    override_name: Option<&str>,
    previous: Option<Format>,
) -> Result<Format, Answer> {
    let choices: &[Format] = match target {
        Target::Scope("export") => &[Lines],
        Target::Scope("changes") => &[Lines, Events],
        Target::Revisions(_) => &[Json, Lines],
        Target::Scope("list" | "types" | "operations") => &[Page, Markdown, Json, Lines],
        Target::Page(_) if previous == Some(Markdown) => &[Markdown, Page],
        Target::Page(_) => &[Page, Markdown],
        _ => &[Markdown, Json],
    };
    let unsupported = || problem(406, "not-acceptable");
    if let Some(name) = override_name {
        let selected = match name {
            "json" => Json,
            "markdown" => Markdown,
            "jsonl" => Lines,
            "sse" => Events,
            "page" => Page,
            "" => return Err(invalid()),
            _ => return Err(unsupported()),
        };
        return choices
            .contains(&selected)
            .then_some(selected)
            .ok_or_else(unsupported);
    }
    if !headers.contains_key(header::ACCEPT) {
        return Ok(if matches!(target, Target::Scope("changes" | "export")) {
            Lines
        } else if matches!(target, Target::Revisions(_)) {
            Json
        } else {
            previous.unwrap_or(Markdown)
        });
    }
    let mut quality = 0.;
    let mut winner = None;
    for &format in choices {
        let q = score(format, headers, previous.is_none());
        if q > quality {
            quality = q;
            winner = Some(format)
        }
    }
    winner.ok_or_else(unsupported)
}

pub(super) fn front(value: &impl serde::Serialize, body: &str) -> Answer {
    Markdown.response(format!("---\n{}\n---\n{body}", super::yaml::block(value)))
}

// Render only the fields of this listener's own authorized document.
// Intrinsic ceilings never describe installed operations behind Call.
pub(super) fn capabilities(doc: &serde_json::Value) -> Answer {
    front(doc, &summary(doc))
}

fn summary(doc: &serde_json::Value) -> String {
    let scope = &doc["scope"];
    let storage = scope["storageClasses"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(serde_json::Value::as_str)
        .collect::<Vec<_>>()
        .join(", ");
    let mut text = format!(
        "# Capabilities\n\nStorage {storage}, {} revisions, {} IDs, provenance {}.\n\n",
        scope["revisionModel"].as_str().unwrap(),
        scope["idModel"].as_str().unwrap(),
        scope["provenance"],
    );
    for (key, label) in [
        ("show", "Show"),
        ("list", "List"),
        ("revisions", "Revisions"),
        ("changes", "Changes"),
        ("types", "Types"),
        ("operations", "Operations"),
        ("call", "Call"),
        ("export", "Export"),
        ("import", "Import"),
    ] {
        let Some(offer) = doc["intrinsics"].get(key) else {
            continue;
        };
        let mut details = Vec::new();
        for (field, name) in [
            ("maxLimit", "limit up to"),
            ("sse", "SSE"),
            ("tracing", "tracing"),
            ("history", "history"),
            ("continuation", "continuation"),
            ("atomic", "atomic"),
            ("maxBytes", "maximum bytes"),
        ] {
            if let Some(value) = offer.get(field) {
                details.push(format!("{name} {value}"));
            }
        }
        text.push_str(&format!("- {label}"));
        if !details.is_empty() {
            text.push_str(&format!(" ({})", details.join(", ")));
        }
        text.push('\n');
    }
    if let Some(pages) = doc.get("pages") {
        text.push_str("- Pages");
        if let Some(max) = pages.get("maxPageSize") {
            text.push_str(&format!(" (up to {max} items)"));
        }
        if let Some(seconds) = pages.get("minLifetimeSeconds") {
            text.push_str(&format!(" (links valid for at least {seconds} seconds)"));
        }
        text.push('\n');
    }
    text
}

#[test]
fn summary_keeps_false_and_only_declared_bounds() {
    let doc = json!({
        "scope":{"storageClasses":["durable"],"revisionModel":"unversioned","idModel":"reusable","provenance":false},
        "intrinsics":{"list":{"maxLimit":7},"revisions":{},"changes":{"sse":false},"call":{}},
        "pages":{"minLifetimeSeconds":20}
    });
    assert_eq!(
        summary(&doc),
        concat!(
            "# Capabilities\n\nStorage durable, unversioned revisions, reusable IDs, provenance false.\n\n",
            "- List (limit up to 7)\n- Revisions\n- Changes (SSE false)\n- Call\n",
            "- Pages (links valid for at least 20 seconds)\n"
        )
    );
}

// Keep stored numbers as JSON tokens. Only the outer record is reshaped.
type Fields<'a> = BTreeMap<String, &'a RawValue>;
pub(super) fn show(
    text: &str,
    catalog: Option<&crate::Installation>,
    source: Option<&str>,
) -> Result<Answer, Answer> {
    let bad = || problem(503, "temporarily-unavailable");
    let mut envelope: Fields = serde_json::from_str(text).map_err(|_| bad())?;
    let kind = envelope.remove("type").ok_or_else(bad)?;
    let mut fields = Fields::new();
    let mut escaped = Fields::new();
    let key;
    match envelope.remove("body") {
        None => {
            envelope.insert("bodyOmitted".into(), serde_json::from_str("true").unwrap());
        }
        Some(raw) if raw.get().starts_with('{') => {
            fields = serde_json::from_str(raw.get()).map_err(|_| bad())?;
            for k in ["type", "$bdp"] {
                if let Some(v) = fields.remove(k) {
                    escaped.insert(k.into(), v);
                }
            }
            if !escaped.is_empty() {
                key = serde_json::value::to_raw_value(&escaped).unwrap();
                envelope.insert("fields".into(), &key);
            }
        }
        Some(raw) => {
            envelope.insert("body".into(), raw);
        }
    }
    let mut prose = String::new();
    let marker;
    let original: Option<Fields> = source
        .map(serde_json::from_str)
        .transpose()
        .map_err(|_| bad())?;
    if let (Some(catalog), Some(authority)) = (
        catalog,
        original
            .as_ref()
            .unwrap_or(&envelope)
            .get("authority")
            .filter(|a| a.get() != "null"),
    ) {
        let authority: String = serde_json::from_str(authority.get()).map_err(|_| bad())?;
        let name: String = serde_json::from_str(kind.get()).map_err(|_| bad())?;
        let descriptor = catalog.points().values().find(|row| {
            row["type"] == "BeadType"
                && row["body"]["packageAuthority"] == authority
                && row["body"]["memberName"] == name
        });
        if let Some(key) = descriptor.and_then(|r| r["body"]["bodySchema"]["body"].as_str()) {
            if let Some(s) = fields
                .get(key)
                .and_then(|v| serde_json::from_str::<String>(v.get()).ok())
            {
                fields.remove(key);
                marker = serde_json::value::to_raw_value(key).unwrap();
                envelope.insert("bodyProperty".into(), &marker);
                prose = s;
            }
        }
    }
    let meta = serde_json::value::to_raw_value(&envelope).unwrap();
    fields.insert("type".into(), kind);
    fields.insert("$bdp".into(), &meta);
    Ok(front(&fields, &prose))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn index_links_are_current_per_visible_id() {
        let rows = [
            json!({"id":{"id":"a/a b%","rev":"old"},"body":{"memberName":"Same",
                "about":"www.example.org user@example.org <https://example.org>\n# Heading"}}),
            json!({"id":{"id":"b/c#d","rev":"other"},"body":{"memberName":"Same"}}),
            json!({"id":{"id":"c/d"},"body":{"memberName":"x](evil)[y","about":"[bad](link) `x` &copy;"}}),
            json!({"id":{"id":"fallback"},"body":{"about":" "}}),
        ].map(|v| serde_json::value::to_raw_value(&v).unwrap());
        let items = rows.iter().map(AsRef::as_ref).collect::<Vec<_>>();
        for mount in ["", "/v-bdp"] {
            let base = format!("http://localhost{mount}");
            let text = discovery_index(&base, PageKind::Operations, &items).unwrap();
            assert_eq!(
                text,
                format!(
                    r#"# Operations

- [Same]({base}/a/a%20b%25) — www\.example\.org user\@example\.org \<https\:\/\/example\.org\> \# Heading
- [Same]({base}/b/c%23d) — Installed operation
- [x\]\(evil\)\[y]({base}/c/d) — \[bad\]\(link\) \`x\` \&copy\;
- [fallback]({base}/fallback) — Installed operation
"#
                )
            );
            let subset = discovery_index(&base, PageKind::Types, &items[3..]).unwrap();
            assert_eq!(
                subset,
                format!("# Types\n\n- [fallback]({base}/fallback) — Installed type\n")
            );
            let ordinary = resource_links(&base, &items[..1], None).unwrap();
            assert!(ordinary.contains("/a/a%20b%25?revision=old)"));
        }
    }
    #[test]
    fn specificity_and_overrides() {
        let mut h = http::HeaderMap::new();
        let list = Target::Scope("list");
        let show = Target::Show("a".into());
        assert_eq!(choose(&show, &h, None, None).unwrap(), Markdown);
        h.append(header::ACCEPT, "*/*".parse().unwrap());
        assert_eq!(choose(&show, &h, None, None).unwrap(), Markdown);
        for (accept, expected) in [
            ("application/json,text/markdown", Markdown),
            ("text/markdown,application/json", Markdown),
            ("text/html,*/*;q=0.8", Markdown),
            ("application/json,text/markdown;q=0.5", Json),
            ("text/markdown;q=0,*/*", Json),
        ] {
            let mut headers = http::HeaderMap::new();
            headers.insert(header::ACCEPT, accept.parse().unwrap());
            assert_eq!(choose(&show, &headers, None, None).unwrap(), expected);
        }
        assert_eq!(choose(&list, &h, None, None).unwrap(), Markdown);
        h.append(header::ACCEPT, "application/json;q=0".parse().unwrap());
        assert_eq!(choose(&show, &h, None, None).unwrap(), Markdown);
        h.append(
            header::ACCEPT,
            "application/json;q=1,application/json;bdp=page"
                .parse()
                .unwrap(),
        );
        assert_eq!(choose(&list, &h, None, None).unwrap(), Page);
        assert_eq!(choose(&list, &h, Some("jsonl"), None).unwrap(), Lines);
        h.insert(header::ACCEPT, "application/json".parse().unwrap());
        assert_eq!(choose(&list, &h, None, None).unwrap(), Json);
        assert_eq!(
            choose(&Target::Page("x"), &h, None, Some(Markdown)).unwrap(),
            Page
        );
        assert!(choose(&Target::Page("x"), &h, Some("json"), Some(Page)).is_err());
    }
}

fn inline(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        // Include dots and @ to prevent GFM autolinks in descriptions.
        if c.is_ascii_punctuation() {
            out.push('\\');
        }
        out.push(if c.is_control() || c.is_whitespace() {
            ' '
        } else {
            c
        });
    }
    out
}

fn discovery_index(base: &str, kind: PageKind, items: &[&RawValue]) -> Result<String, Answer> {
    let (title, empty, fallback) = match kind {
        PageKind::Types => ("Types", "No visible types.", "Installed type"),
        PageKind::Operations => (
            "Operations",
            "No visible operations.",
            "Installed operation",
        ),
        PageKind::Resources => unreachable!(),
    };
    let mut out = format!("# {title}\n\n");
    if items.is_empty() {
        out.push_str(empty);
        out.push('\n');
    }
    for item in items {
        let row: serde_json::Value = serde_json::from_str(item.get()).map_err(|_| invalid())?;
        let id = row["id"]["id"].as_str().ok_or_else(invalid)?;
        let body = &row["body"];
        let name = body["memberName"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(id);
        let about = body["about"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(fallback);
        let summary = about.chars().take(160).collect::<String>();
        let path = id
            .split('/')
            .map(crate::pct_encode)
            .collect::<Vec<_>>()
            .join("/");
        out.push_str(&format!(
            "- [{}]({base}/{path}) — {}\n",
            inline(name),
            inline(&summary)
        ));
    }
    Ok(out)
}

impl Local {
    pub(super) async fn collection(
        &self,
        rows: Vec<String>,
        format: Format,
        size: Option<usize>,
        preferred: Option<&str>,
    ) -> Result<Answer, Answer> {
        self.indexed_collection(PageKind::Resources, rows, format, size, preferred)
            .await
    }

    pub(super) async fn indexed_collection(
        &self,
        kind: PageKind,
        rows: Vec<String>,
        format: Format,
        size: Option<usize>,
        preferred: Option<&str>,
    ) -> Result<Answer, Answer> {
        match format {
            Json => Ok(json(format!("[{}]", rows.join(",")))),
            Lines => Ok(
                Lines.response(rows.iter().fold(String::new(), |mut out, v| {
                    out.push_str(v);
                    out.push('\n');
                    out
                })),
            ),
            _ => {
                self.window((kind, &rows), 0, size, format, preferred, None)
                    .await
            }
        }
    }

    pub(super) async fn resume(
        &self,
        token: &str,
        headers: &http::HeaderMap,
        preferred: Option<&str>,
    ) -> Result<Answer, Answer> {
        if !self.positions.issued(token) {
            return Err(missing());
        }
        let w = self
            .positions
            .load(&self.store, token)
            .await
            .map_err(|_| problem(503, "temporarily-unavailable"))?
            .ok_or_else(|| problem(410, "cursor-expired"))?;
        let previous = if w.markdown { Markdown } else { Page };
        let format = choose(&Target::Page(token), headers, preferred, Some(previous))?;
        self.window(
            (w.kind, &w.rows),
            w.start,
            Some(w.size),
            format,
            preferred,
            Some(token),
        )
        .await
    }

    async fn window(
        &self,
        (kind, cut): (PageKind, &[String]),
        start: usize,
        size: Option<usize>,
        format: Format,
        preferred: Option<&str>,
        parent: Option<&str>,
    ) -> Result<Answer, Answer> {
        let end = size.map_or(cut.len(), |n| start.saturating_add(n).min(cut.len()));
        let next = if end < cut.len() {
            let id = self
                .positions
                .retain_cut(
                    &self.store,
                    parent,
                    (kind, cut),
                    end,
                    size.unwrap(),
                    format == Markdown,
                )
                .await
                .map_err(|_| problem(503, "temporarily-unavailable"))?;
            let suffix = preferred.map_or_else(String::new, |v| format!("?bdp-format={v}"));
            Some(format!("{}/-/pages/{id}{suffix}", self.base))
        } else {
            None
        };
        let items = cut[start..end]
            .iter()
            .map(|s| serde_json::from_str::<&RawValue>(s))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| problem(503, "temporarily-unavailable"))?;
        #[derive(serde::Serialize)]
        struct Delivery<'a> {
            items: &'a [&'a RawValue],
            #[serde(skip_serializing_if = "Option::is_none")]
            next: Option<&'a str>,
        }
        let page = Delivery {
            items: &items,
            next: next.as_deref(),
        };
        if format == Page {
            return Ok(Page.response(serde_json::to_string(&page).unwrap()));
        }
        let mut body = if kind == PageKind::Resources {
            resource_links(&self.base, &items, self.catalog.as_deref())?
        } else {
            discovery_index(&self.base, kind, &items)?
        };
        if let Some(link) = &next {
            body.push_str(&format!("\n[Next page]({link})\n"))
        }
        if size.is_some() {
            Ok(front(&page, &body))
        } else {
            Ok(front(&items, &body))
        }
    }
}

fn resource_links(
    base: &str,
    items: &[&RawValue],
    catalog: Option<&crate::Installation>,
) -> Result<String, Answer> {
    let mut body = String::new();
    for item in items {
        let row: serde_json::Value = serde_json::from_str(item.get()).map_err(|_| invalid())?;
        body.push_str(&format!("- {}\n", list_row(base, &row, catalog)?));
    }
    Ok(body)
}

pub(super) fn list_row(
    base: &str,
    row: &serde_json::Value,
    catalog: Option<&crate::Installation>,
) -> Result<String, Answer> {
    let id = row["id"]["id"].as_str().ok_or_else(invalid)?;
    let path = id
        .split('/')
        .map(crate::pct_encode)
        .collect::<Vec<_>>()
        .join("/");
    let pin = row["id"]["rev"].as_str().map_or_else(String::new, |r| {
        format!("?revision={}", crate::pct_encode(r))
    });
    let link = |label: &str| format!("[{}]({base}/{path}{pin})", inline(label));
    let schema = catalog
        .and_then(|c| {
            c.points().values().find(|r| {
                r["type"] == "BeadType"
                    && r["body"]["packageAuthority"] == row["authority"]
                    && r["body"]["memberName"] == row["type"]
            })
        })
        .map(|r| &r["body"]["bodySchema"]);
    let Some(schema) = schema else {
        return Ok(link(id));
    };
    let title = schema["title"].as_str();
    let selectors: Vec<&str> = match schema["list"].as_array() {
        Some(keys) => keys.iter().filter_map(|k| k.as_str()).collect(),
        None => match title {
            Some(name) => vec![name],
            None => return Ok(link(id)),
        },
    };
    let mut parts = Vec::new();
    for name in selectors {
        let Some(value) = row["body"].get(name) else {
            continue;
        };
        if Some(name) == title {
            if let Some(text) = value.as_str() {
                parts.push(link(if text.trim().is_empty() { id } else { text }));
                continue;
            }
        }
        let text = value
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| value.to_string());
        parts.push(format!("{}: {}", inline(name), inline(&text)));
    }
    Ok(if parts.is_empty() {
        "{}".into()
    } else {
        parts.join(" · ")
    })
}
