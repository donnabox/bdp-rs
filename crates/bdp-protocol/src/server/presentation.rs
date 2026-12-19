//! Opt-in RC7 representations. Select media before reading the scope and
//! derive every rendering from the same visible JSON as the machine route.
use super::*;
use serde_json::Value;
const JSON: &str = "application/json";
const LINES: &str = "application/jsonl";
const MD: &str = "text/markdown";

fn negotiate(req: &HttpRequest, collection: bool, list: bool) -> Option<&'static str> {
    if req.header("accept").is_none() {
        return Some(if list { JSON } else { MD });
    }
    let mut chosen = None;
    let mut score = 0.0;
    for offer in [JSON, LINES, MD] {
        if (offer == LINES && !collection) || (offer == MD && list) {
            continue;
        }
        let mut best = None;
        for (_, value) in req
            .headers
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case("accept"))
        {
            for range in value.split(',') {
                let mut params = range.split(';').map(str::trim);
                let name = params.next().unwrap_or_default().to_ascii_lowercase();
                let specificity = if name == offer {
                    2
                } else if name == "*/*" {
                    0
                } else if name.strip_suffix("/*") == offer.split_once('/').map(|x| x.0) {
                    1
                } else {
                    continue;
                };
                let mut q = 1.0;
                for p in params {
                    let Some((k, v)) = p.split_once('=') else {
                        continue;
                    };
                    if k.trim().eq_ignore_ascii_case("q") {
                        q = v.trim().parse::<f64>().unwrap_or(0.0);
                    }
                }
                if !(0.0..=1.0).contains(&q) {
                    q = 0.0
                }
                if best.is_none_or(|prev| (specificity, q) > prev) {
                    best = Some((specificity, q))
                }
            }
        }
        if let Some((_, q)) = best {
            if q > score {
                score = q;
                chosen = Some(offer);
            }
        }
    }
    chosen
}

fn escape(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        if c.is_ascii_punctuation() {
            out.push('\\')
        }
        out.push(if c.is_control() { ' ' } else { c });
    }
    out
}

fn index(rows: &Value, base: &str, ops: bool) -> String {
    let kind = if ops { "operation" } else { "type" };
    let mut text = format!("# Installed {kind}s\n\n");
    let mut seen = std::collections::BTreeSet::new();
    for row in rows.as_array().into_iter().flatten() {
        let Some(id) = row["id"]["id"].as_str() else {
            continue;
        };
        if !seen.insert(id) {
            continue;
        }
        let title = row["body"]["memberName"]
            .as_str()
            .filter(|v| !v.trim().is_empty())
            .unwrap_or(id);
        let brief = row["body"]["about"]
            .as_str()
            .unwrap_or("")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let brief = if brief.is_empty() {
            format!("Installed {kind}")
        } else {
            escape(&brief.chars().take(180).collect::<String>())
        };
        let path = crate::route::id_target(id);
        text.push_str(&format!("- [{}]({base}{path}) — {brief}\n", escape(title)));
    }
    if seen.is_empty() {
        text.push_str(&format!("No installed {kind}s are visible.\n"))
    }
    text
}

fn capabilities(doc: &Value) -> String {
    let mut text = String::from("# Capabilities\n");
    for (key, title) in [
        ("scope", "Scope"),
        ("basis", "Features and limits"),
        ("core", "Core"),
    ] {
        if let Some(values) = doc["body"][key].as_object() {
            text.push_str(&format!("\n## {title}\n\n"));
            for (name, value) in values {
                if value.is_null() {
                    continue;
                }
                text.push_str(&format!("- {}", escape(name)));
                if let Some(fields) = value.as_object() {
                    for (k, v) in fields.iter().filter(|(_, v)| !v.is_null()) {
                        text.push_str(&format!(" · {} = {}", escape(k), escape(&v.to_string())));
                    }
                } else {
                    text.push_str(&format!(
                        " = {}",
                        escape(value.as_str().unwrap_or(&value.to_string()))
                    ))
                }
                text.push('\n');
            }
        }
    }
    text
}

fn bead(doc: &Value, shape: &Value) -> String {
    let mut front = doc["body"].as_object().cloned().unwrap_or_default();
    let mut text = String::new();
    if let Some(field) = shape["titleProperty"].as_str() {
        if let Some(title) = front
            .get(field)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            text.push_str("# ");
            let mut newline = false;
            for c in title.chars() {
                if matches!(c, '\r' | '\n') {
                    if !newline {
                        text.push(' ')
                    }
                    newline = true;
                } else {
                    newline = false;
                    if c.is_ascii_punctuation() {
                        text.push('\\')
                    }
                    text.push(c);
                }
            }
            front.remove(field);
        }
    }
    if let Some(field) = shape["bodyProperty"].as_str() {
        if let Some(body) = front.get(field).and_then(Value::as_str) {
            if !text.is_empty() && !body.is_empty() {
                text.push_str("\n\n")
            }
            text.push_str(body);
            front.remove(field);
        }
    }
    format!("---\n{}\n---\n{text}", Value::Object(front))
}

impl<S: BdpScope> Server<S> {
    pub fn with_rc7(mut self, enabled: bool) -> Self {
        self.rc7 = enabled;
        if enabled {
            self.rc6 = true;
            self.rc51 = true;
        }
        self
    }

    fn presentation_shape(&self, doc: &Value) -> Value {
        let mut found = None;
        for ty in self.collection(false) {
            let body = &ty["body"];
            let Some(name) = body["memberName"].as_str() else {
                continue;
            };
            if doc["type"] != name && doc["type"] != crate::stdlib::cond::wire_path(name) {
                continue;
            }
            if !doc["authority"].is_null() && doc["authority"] != body["packageAuthority"] {
                continue;
            }
            if found.as_ref().is_some_and(|other: &Value| other != body) {
                return Value::Null;
            }
            found = Some(body.clone());
        }
        found.unwrap_or_default()
    }

    pub(super) fn render_point(&self, full: &Value, selected: &Value, caps: bool) -> String {
        if caps {
            capabilities(selected)
        } else {
            bead(selected, &self.presentation_shape(full))
        }
    }

    // Only installed operations returning a top-level array can stream.
    // Negotiate before dispatch and frame the same settled Reply afterwards.
    pub(super) async fn negotiated_call(&self, mut req: HttpRequest, op: &str) -> HttpResponse {
        let sequence = matches!(op.trim_start_matches('/'),
            "sys/packages/core/list" | "sys/packages/stdlib/query" | "sys/packages/stdlib/search");
        let body = serde_json::from_slice::<Value>(&req.body).unwrap_or_default();
        let requested = match body.pointer("/metadata/outputMode") {
            None => None,
            Some(mode) if mode == "json" => Some(JSON),
            Some(mode) if mode == "jsonl" => Some(LINES),
            Some(mode) if mode == "markdown" => Some(MD),
            Some(mode) if mode == "sse" => Some("text/event-stream"),
            Some(_) => return bad_param("outputMode", "unknown output mode"),
        };
        if req.header("accept").is_none() {
            req.headers.push(("accept".into(), requested.unwrap_or(JSON).into()));
        }
        let Some(media) = negotiate(&req, sequence, true) else { return not_acceptable() };
        if requested.is_some_and(|value| value != media) {
            return bad_param("outputMode", "output mode disagrees with Accept");
        }
        req.headers.retain(|(name, _)| !name.eq_ignore_ascii_case("accept"));
        req.headers.push(("accept".into(), JSON.into()));
        let mut response = self.do_call(&req, op).await;
        if media == LINES {
            let Ok(mut reply) = serde_json::from_slice::<Value>(&response.body) else { return response };
            if !reply["outcome"].is_object() { return response; }
            let mut bytes = Vec::new();
            if reply["outcome"]["kind"] == "success" {
                let Value::Array(rows) = reply["outcome"]["value"].take() else {
                    return problem_response(&p::BdpError::Backend("expected array result".into()));
                };
                for row in rows {
                    serde_json::to_writer(&mut bytes, &row).unwrap();
                    bytes.push(b'\n');
                }
            }
            serde_json::to_writer(&mut bytes, &reply).unwrap();
            response.body = bytes;
            response.headers.retain(|(k,_)| !k.eq_ignore_ascii_case("content-type"));
            response.headers.push(("content-type".into(), LINES.into()));
        }
        response
    }

    pub(super) async fn negotiated_get(&self, mut req: HttpRequest, route: Route) -> HttpResponse {
        let index_path = matches!(req.raw_path.as_str(), "/-/types" | "/-/operations");
        let list = req.raw_path == "/-/list";
        let Some(mut media) = negotiate(&req, index_path || list, list) else {
            return not_acceptable().header("Vary", "Accept");
        };
        let json_allowed = negotiate(&req, false, true).is_some();
        let condition = req.header("if-none-match").map(str::to_owned);
        req.headers.retain(|(k, _)| {
            !k.eq_ignore_ascii_case("accept") && !k.eq_ignore_ascii_case("if-none-match")
        });
        req.headers.push((
            "accept".into(),
            if media == LINES { LINES } else { JSON }.into(),
        ));
        let base = self.scope_base(&req);
        let base = base.trim_end_matches('/');
        let mut response = if index_path || list {
            let mut response = self.installed_read(&req).await;
            if media == MD && response.status == 200 {
                let rows = serde_json::from_slice(&response.body).expect("server collection");
                response.body = index(&rows, base, req.raw_path == "/-/operations").into_bytes();
            }
            response
        } else if route == Route::ServiceDescriptor {
            let mut response = self.do_descriptor(&req);
            if media == MD && response.status == 200 {
                let d: Value = serde_json::from_slice(&response.body).expect("service descriptor");
                let mut text = format!(
                    "# BDP service\n\nProtocol {}\n\n",
                    d["version"].as_str().unwrap_or(BDP_VERSION)
                );
                if let Some(about) = d["about"].as_str() {
                    text.push_str(about);
                    text.push_str("\n\n");
                }
                let meta = d["links"]["serviceMeta"].as_str().unwrap_or_default();
                text.push_str(&format!("- [Capabilities]({meta})\n"));
                let caps = self.profile_caps();
                for (k, label) in [("types", "Types"), ("operations", "Operations")] {
                    if caps["body"]["basis"][k].is_object() {
                        text.push_str(&format!("- [{label}]({base}/-/{k})\n"))
                    }
                }
                response.body = text.into_bytes();
            }
            response
        } else {
            let response = self.installed_show(req, route, media == MD).await;
            // Non-record content has no Markdown property projection.
            if response.status == 200
                && media == MD
                && response.header_value("content-type") != Some(MD)
            {
                if !json_allowed {
                    return not_acceptable().header("Vary", "Accept");
                }
                media = JSON;
            }
            response
        };
        if !response.headers.iter().any(|(k, v)| {
            k.eq_ignore_ascii_case("vary")
                && v.split(',')
                    .any(|s| s.trim().eq_ignore_ascii_case("accept"))
        }) {
            response.headers.push(("Vary".into(), "Accept".into()));
        }
        if response.status == 200 {
            response.headers.retain(|(k, _)| {
                !k.eq_ignore_ascii_case("etag") && !k.eq_ignore_ascii_case("content-type")
            });
            let tag = format!(
                "\"{}-{}\"",
                media.split('/').nth(1).unwrap(),
                content_validator(&response.body)
            );
            response.headers.push(("ETag".into(), tag.clone()));
            if condition.is_some_and(|s| {
                s.split(',')
                    .any(|v| v.trim() == "*" || v.trim().trim_start_matches("W/") == tag)
            }) {
                response.status = 304;
                response.body.clear();
            } else {
                response.headers.push((
                    "Content-Type".into(),
                    if media == MD {
                        "text/markdown; charset=utf-8"
                    } else {
                        media
                    }
                    .into(),
                ));
            }
        }
        response
    }
}
