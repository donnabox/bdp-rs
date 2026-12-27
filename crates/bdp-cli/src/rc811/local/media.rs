//! Protocol §3.2 and §4.8. A Page is not ordinary JSON on an initial GET.
use super::*;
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
pub(super) fn score(format: Format, headers: &hyper::HeaderMap, initial: bool) -> f32 {
    quality(format, headers, initial, false)
}

pub(super) fn explicit_markdown(headers: &hyper::HeaderMap) -> bool {
    quality(Markdown, headers, true, true) > 0.
}

fn quality(format: Format, headers: &hyper::HeaderMap, initial: bool, exact: bool) -> f32 {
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
    headers: &hyper::HeaderMap,
    override_name: Option<&str>,
    previous: Option<Format>,
) -> Result<Format, Answer> {
    let choices: &[Format] = match target {
        Target::Scope("export") => &[Lines],
        Target::Scope("changes") => &[Lines, Events],
        Target::Revisions(_) => &[Json, Lines],
        Target::Show(_) => &[Json, Markdown],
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
    Markdown.response(format!(
        "---\n{}\n---\n{body}",
        serde_json::to_string_pretty(value).unwrap()
    ))
}

// Keep stored numbers as JSON tokens. Only the outer record is reshaped.
type Fields<'a> = BTreeMap<String, &'a RawValue>;
pub(super) fn show(text: &str) -> Result<Answer, Answer> {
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
    let meta = serde_json::value::to_raw_value(&envelope).unwrap();
    fields.insert("type".into(), kind);
    fields.insert("$bdp".into(), &meta);
    Ok(front(&fields, ""))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn specificity_and_overrides() {
        let mut h = hyper::HeaderMap::new();
        let list = Target::Scope("list");
        let show = Target::Show("a".into());
        assert_eq!(choose(&show, &h, None, None).unwrap(), Markdown);
        h.append(header::ACCEPT, "*/*".parse().unwrap());
        assert_eq!(choose(&show, &h, None, None).unwrap(), Json);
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

#[derive(Default)]
pub(super) struct Windows(std::sync::Mutex<BTreeMap<String, Window>>);
struct Window {
    cut: Arc<Vec<String>>,
    start: usize,
    size: usize,
    previous: Format,
    successors: BTreeMap<String, String>,
}

impl Local {
    pub(super) fn collection(
        &self,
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
            _ => self.window(Arc::new(rows), 0, size, format, preferred, None),
        }
    }

    pub(super) fn resume(
        &self,
        token: &str,
        headers: &hyper::HeaderMap,
        preferred: Option<&str>,
    ) -> Result<Answer, Answer> {
        let (cut, start, size, previous) = {
            let windows = self.windows.0.lock().unwrap();
            let window = windows.get(token).ok_or_else(|| {
                if self.positions.issued(token) {
                    problem(410, "cursor-expired")
                } else {
                    missing()
                }
            })?;
            (
                window.cut.clone(),
                window.start,
                window.size,
                window.previous,
            )
        };
        let format = choose(&Target::Page(token), headers, preferred, Some(previous))?;
        self.window(cut, start, Some(size), format, preferred, Some(token))
    }

    fn window(
        &self,
        cut: Arc<Vec<String>>,
        start: usize,
        size: Option<usize>,
        format: Format,
        preferred: Option<&str>,
        parent: Option<&str>,
    ) -> Result<Answer, Answer> {
        let end = size.map_or(cut.len(), |n| start.saturating_add(n).min(cut.len()));
        let next = if end < cut.len() {
            let mut windows = self.windows.0.lock().unwrap();
            let token = || self.positions.issue();
            let id = if let Some(key) = parent {
                windows
                    .get_mut(key)
                    .unwrap()
                    .successors
                    .entry(format.media().to_owned())
                    .or_insert_with(token)
                    .clone()
            } else {
                token()
            };
            windows.entry(id.clone()).or_insert_with(|| Window {
                cut: cut.clone(),
                start: end,
                size: size.unwrap(),
                previous: format,
                successors: BTreeMap::new(),
            });
            let suffix = preferred.map_or_else(String::new, |v| format!("?bdp-format={v}"));
            Some(format!("{}/-/pages/{id}{suffix}", self.base))
        } else {
            None
        };
        let items = cut[start..end]
            .iter()
            .map(|s| serde_json::from_str::<&RawValue>(s).unwrap())
            .collect::<Vec<_>>();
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
        let mut body = String::new();
        for item in &items {
            #[derive(serde::Deserialize)]
            struct Entry {
                id: Ref,
            }
            #[derive(serde::Deserialize)]
            struct Ref {
                id: String,
                rev: Option<String>,
            }
            let Ref { id, rev } = serde_json::from_str::<Entry>(item.get())
                .map_err(|_| invalid())?
                .id;
            let escape = bdp_protocol::http::pct_encode;
            let path = id.split('/').map(escape).collect::<Vec<_>>().join("/");
            let pin = rev.map_or_else(String::new, |r| format!("?revision={}", escape(&r)));
            let label = id
                .replace('\\', "\\\\")
                .replace('[', "\\[")
                .replace(']', "\\]")
                .replace(['\n', '\r'], " ")
                .replace('<', "&lt;")
                .replace('>', "&gt;");
            body.push_str(&format!("- [{label}]({}/{path}{pin})\n", self.base));
        }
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
