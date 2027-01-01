mod api;
mod media;
mod revisions;
use crate::{
    At, Installation, Journal, Memory, Positions, VERSION, WireProblem,
    binding::Failure,
    projected_cut,
    rc8::{self, Target},
    selector::Selector,
    view::{ReadError, View},
};
use bytes::Bytes;
use http::{Request, Response, header};
use media::Format;
use serde_json::json;
use std::{collections::BTreeMap, sync::Arc};
type Incoming = Bytes;
type Answer = Response<Bytes>;
fn fixed(b: Bytes) -> Bytes {
    b
}
fn fault_problem(status: u16, code: &str) -> WireProblem {
    let mut p = WireProblem::of(status, code, code, None);
    p.retry = match code {
        "revision-mismatch"
        | "precondition-failed"
        | "identity-taken"
        | "referential-integrity"
        | "resource-not-found"
        | "resource-retired"
        | "unauthenticated"
        | "forbidden" => "after-state-change",
        "temporarily-unavailable" | "rate-limited" => "after-delay",
        _ => "never",
    }
    .into();
    p
}

#[test]
fn retry_depends_on_problem_code() {
    for (status, code, expected) in [
        (412, "revision-mismatch", "after-state-change"),
        (412, "precondition-failed", "after-state-change"),
        (409, "identity-taken", "after-state-change"),
        (410, "resource-retired", "after-state-change"),
        (410, "cursor-expired", "never"),
        (503, "temporarily-unavailable", "after-delay"),
        (503, "outcome-unknown", "never"),
        (400, "validation-failed", "never"),
    ] {
        assert_eq!(fault_problem(status, code).retry, expected, "{code}");
    }
}

fn problem(status: u16, code: &str) -> Answer {
    let p = fault_problem(status, code);
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/problem+json")
        .body(fixed(Bytes::from(serde_json::to_vec(&p).unwrap())))
        .unwrap()
}
pub(crate) fn invalid() -> Answer {
    problem(400, "invalid-parameter")
}
fn missing() -> Answer {
    problem(404, "resource-not-found")
}
fn json(text: String) -> Answer {
    Response::builder()
        .header(header::CONTENT_TYPE, "application/json")
        .body(fixed(Bytes::from(text)))
        .unwrap()
}
fn read_metadata(headers: &http::HeaderMap, post_call: bool) -> Result<(), Answer> {
    if headers.keys().any(|k| k.as_str().starts_with("bdp-meta-")) {
        return Err(invalid());
    }
    let mut values = headers.get_all("bdp-request-metadata").iter();
    if let Some(value) = values.next() {
        if post_call || values.next().is_some() || !value.as_bytes().is_ascii() {
            return Err(invalid());
        }
        crate::request::metadata(value.as_bytes()).map_err(|_| invalid())?;
    }
    Ok(())
}

fn select_version<B>(req: &Request<B>, issued: impl FnOnce() -> bool) -> Result<(), Answer> {
    let mut values = req.headers().get_all("bdp-version").iter();
    if let Some(v) = values.next() {
        let v = v.to_str().map_err(|_| invalid())?;
        if values.next().is_some() || semver::Version::parse(v).is_err() {
            return Err(invalid());
        }
        if v != VERSION {
            return Err(if issued() {
                invalid()
            } else {
                problem(406, "unsupported-version")
            });
        }
    }
    Ok(())
}

pub struct Local {
    graph_writes: bool,
    trace_calls: bool,
    catalog: Option<Arc<Installation>>,
    history: revisions::History,
    positions: Positions,
    store: Memory,
    mount: String,
    base: String,
    authority: String,
}
// This profile issues no entity tags. Only an unquoted wildcard can
// match. Never turn a list of tags or a repeated field into a wildcard.
fn wildcard<B>(req: &Request<B>) -> bool {
    let mut fields = req.headers().get_all(header::IF_NONE_MATCH).iter();
    req.method() == http::Method::GET
        && fields
            .next()
            .is_some_and(|v| v.as_bytes().trim_ascii() == b"*")
        && fields.next().is_none()
}

// Protocol §3.7. The GET routes in this profile return Ok only for
// successful representations. Open streams reject conditions earlier.
// Construct a fresh response so no Call correlation, metadata, body or
// prepared Export digest can survive. respond adds common cache headers.
fn conditional(match_any: bool, result: Result<Answer, Answer>) -> Answer {
    match result {
        Ok(answer)
            if match_any
                && answer.status() == http::StatusCode::OK
                && answer.extensions().get::<api::Unsettled>().is_none() =>
        {
            let mut empty = Response::new(fixed(Bytes::new()));
            *empty.status_mut() = http::StatusCode::NOT_MODIFIED;
            empty
        }
        Ok(answer) | Err(answer) => answer,
    }
}

impl Local {
    pub async fn respond(&self, req: Request<Incoming>) -> Result<Answer, std::io::Error> {
        let mut response = match select_version(&req, || {
            req.method() == http::Method::GET
                && matches!(self.route(&req), Ok(Target::Page(token)) if self.positions.issued(token))
        }) {
            Err(p) => p,
            Ok(()) => {
                let mut answer = conditional(wildcard(&req), self.read(req).await);
                if answer.extensions().get::<api::Unsettled>().is_some() {
                    return Err(std::io::Error::other("commit outcome unknown"));
                }
                answer
                    .headers_mut()
                    .insert("bdp-version", header::HeaderValue::from_static(VERSION));
                answer
            }
        };
        response.headers_mut().insert(
            header::VARY,
            header::HeaderValue::from_static("Accept, BDP-Version"),
        );
        response.headers_mut().insert(
            header::CACHE_CONTROL,
            header::HeaderValue::from_static("no-store"),
        );
        Ok(response)
    }
    fn linked(&self, mut answer: Answer) -> Answer {
        let link = format!("<{}/>; rel=\"service\"", self.base);
        answer
            .headers_mut()
            .insert(header::LINK, header::HeaderValue::from_str(&link).unwrap());
        answer
    }
    fn route<'a, B>(&self, req: &'a Request<B>) -> Result<Target<'a>, Answer> {
        // Accept only origin-form requests for this particular listener.
        let mut hosts = req.headers().get_all(header::HOST).iter();
        if hosts.next().map(|h| h.as_bytes()) != Some(self.authority.as_bytes())
            || hosts.next().is_some()
            || req.uri().authority().is_some()
        {
            return Err(invalid());
        }
        let path = req
            .uri()
            .path()
            .strip_prefix(&self.mount)
            .filter(|s| s.starts_with('/'))
            .ok_or_else(missing)?;
        let target = rc8::target(path).map_err(|e| match e {
            rc8::Refusal::InvalidParameter => invalid(),
            _ => missing(),
        })?;
        if self.catalog.is_some() {
            if req.headers().contains_key(header::ORIGIN)
                || req.headers().contains_key("sec-fetch-site")
            {
                return Err(problem(403, "forbidden"));
            }
        }
        Ok(target)
    }
    async fn read(&self, req: Request<Incoming>) -> Result<Answer, Answer> {
        let target = self.route(&req)?;
        if matches!(target, Target::Scope("import")) && req.method() == http::Method::POST {
            return Err(problem(501, "capability-not-supported"));
        }
        if let Some(c) = &self.catalog {
            if c.graph_only()
                && !self.graph_writes
                && matches!(target, Target::Scope("import") | Target::Call(_))
            {
                return Err(problem(501, "capability-not-supported"));
            }
            match target {
                Target::Call(id) => return self.call(c, &id, req).await,
                Target::Scope("import") => return Err(api::method("POST")),
                _ => {}
            }
        }
        let allowed: &[&str] = match &target {
            Target::ImportSegment(_) => return Err(api::decline_segment(&req)),
            Target::Scope("export") => &["history", "dataOnly", "bdp-format"],
            Target::Scope("changes") => &["epoch", "after", "limit", "bdp-format"],
            Target::Revisions(_) => &["after", "limit", "bdp-format", "bdp-page-size"],
            Target::Show(_) => &["revision", "select", "bdp-format", "bdp-page-size"],
            Target::Scope("list") => &[
                "includeSystem",
                "orderById",
                "afterId",
                "type",
                "limit",
                "bdp-format",
                "bdp-page-size",
            ],
            Target::Page(_)
            | Target::Root
            | Target::Scope("types" | "operations" | "capabilities") => {
                &["bdp-format", "bdp-page-size"]
            }
            _ => return Err(problem(501, "capability-not-supported")),
        };
        if req.method() != http::Method::GET {
            let mut p = problem(405, "method-not-allowed");
            p.headers_mut()
                .insert(header::ALLOW, header::HeaderValue::from_static("GET"));
            return Err(p);
        }
        api::import_key(req.headers(), false)?;
        read_metadata(req.headers(), false)?;
        let raw = req.uri().query().unwrap_or_default();
        if let Target::Page(token) = target {
            let preferred = rc8::page_format(raw).map_err(|_| invalid())?;
            return self
                .resume(token, req.headers(), preferred.as_deref())
                .await;
        }
        let q = rc8::scalar_query(raw, allowed, &target).map_err(|_| invalid())?;
        let preferred = q.get("bdp-format").map(String::as_str);
        let format = media::choose(&target, req.headers(), preferred, None)?;
        let paginable = matches!(target, Target::Scope("types" | "operations" | "list"));
        let size = match q.get("bdp-page-size") {
            Some(s)
                if paginable
                    && matches!(format, Format::Page | Format::Markdown)
                    && s.bytes().all(|d| d.is_ascii_digit()) =>
            {
                let n = s
                    .bytes()
                    .fold(0_usize, |n, c| (10 * n + usize::from(c - b'0')).min(100));
                if n == 0 {
                    return Err(invalid());
                }
                Some(n)
            }
            Some(_) => return Err(invalid()),
            None if format == Format::Page
                || format == Format::Markdown && target == Target::Scope("list") =>
            {
                Some(100)
            }
            None => None,
        };
        match &target {
            Target::Scope("export") => return Err(problem(501, "capability-not-supported")),
            Target::Scope("changes") => return Err(problem(501, "capability-not-supported")),
            Target::Revisions(id) => return self.revisions(id, &q, format).await,
            Target::Root => {
                let base = &self.base;
                let about = format!(
                    "[Capabilities]({base}/-/capabilities)\n\n[Types]({base}/-/types)\n\n[Operations]({base}/-/operations)"
                );
                if format == Format::Markdown {
                    return Ok(media::front(
                        &json!({"version":VERSION,"$bdp":{"bodyProperty":"about"}}),
                        &about,
                    ));
                }
                return Ok(json(json!({"version":VERSION,"about":about}).to_string()));
            }
            Target::Scope("capabilities") => {
                let mut capabilities = json!({
                    "scope":{"idModel":"permanent","revisionModel":"versioned",
                             "provenance":false,"storageClasses":["ephemeral","intrinsic"]},
                    "pages":{"maxPageSize":100,"minLifetimeSeconds":60},
                    "intrinsics":{"revisions":{},"show":{},"list":{},"types":{},"operations":{}}
                });
                if self
                    .catalog
                    .as_ref()
                    .is_some_and(|c| !c.graph_only() || self.graph_writes)
                {
                    capabilities["intrinsics"]["call"] = json!({});
                }
                if self.trace_calls {
                    capabilities["intrinsics"]["changes"]["tracing"] = json!(true);
                }
                if format == Format::Markdown {
                    return Ok(self.linked(media::capabilities(&capabilities)));
                }
                return Ok(self.linked(json(capabilities.to_string())));
            }
            Target::Scope("operations" | "types") => {
                let operations = target == Target::Scope("operations");
                let rows = self
                    .catalog
                    .iter()
                    .flat_map(|c| c.points().values())
                    .filter(|r| {
                        if operations {
                            r["type"] == "Operation"
                        } else {
                            matches!(r["type"].as_str(), Some("BeadType" | "RelationshipType"))
                        }
                    })
                    .map(|r| r.to_string())
                    .collect();
                use crate::PageKind;
                let kind = if operations {
                    PageKind::Operations
                } else {
                    PageKind::Types
                };
                return self
                    .indexed_collection(kind, rows, format, size, preferred)
                    .await;
            }
            _ => {}
        }
        let selector = q
            .get("select")
            .map(|s| Selector::parse(s))
            .transpose()
            .map_err(|e| match e {
                Failure::Unsupported => problem(501, "capability-not-supported"),
                _ => invalid(),
            })?;
        let cut = projected_cut(&self.store, self.catalog.as_deref(), At::Current).await?;
        let view = View {
            catalog: self.catalog.as_deref(),
            cut,
        };
        let error = |e| match e {
            ReadError::Invalid => invalid(),
            ReadError::Missing => missing(),
            ReadError::Retired => problem(410, "resource-retired"),
            ReadError::Unavailable => problem(503, "temporarily-unavailable"),
        };
        if let Target::Show(id) = target {
            let (text, source) = view
                .selected(
                    &id,
                    q.get("revision").map(String::as_str),
                    selector.as_ref(),
                )
                .map_err(error)?;
            if format == Format::Markdown {
                return media::show(&text, self.catalog.as_deref(), source).map(|r| self.linked(r));
            }
            return Ok(self.linked(json(text)));
        }
        match q.get("orderById").map(String::as_str) {
            None if !q.contains_key("afterId") => {}
            Some("true") => {
                if let Some(bound) = q.get("afterId") {
                    crate::id_path(bound).map_err(|_| invalid())?;
                }
            }
            _ => return Err(invalid()),
        }
        let system = match q.get("includeSystem").map(String::as_str) {
            Some("true") => true,
            Some("false") | None => false,
            _ => return Err(invalid()),
        };
        let limit = match q.get("limit") {
            None => usize::MAX,
            Some(n) if !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) => {
                // No advertised ceiling. An in-memory result cannot exceed usize::MAX.
                match n.parse::<usize>().unwrap_or(usize::MAX) {
                    0 => usize::MAX,
                    n => n,
                }
            }
            _ => return Err(invalid()),
        };
        let items = view.list(system, limit, &q).map_err(error)?;
        self.collection(items, format, size, preferred).await
    }
}

include!("init.rs");
mod yaml;
