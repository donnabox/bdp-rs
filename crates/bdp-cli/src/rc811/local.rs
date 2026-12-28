//! Anonymous loopback development profile for disposable, single-writer PG
//! stores. No fallback to the ordinary server or saved client configuration.
mod api;
mod changes;
use bdp_cli::workspace::graph::{At, present};
use bdp_postgres::history::Journal;

// Never persist computed values. The SSE poller must apply the same
// commit-time view on every new snapshot, including after an empty start.
async fn projected_cut(
    store: &PgScope,
    catalog: Option<&Installation>,
    at: At,
) -> Result<Journal, Answer> {
    let failed = || problem(503, "temporarily-unavailable");
    let cut = store.journal().await.map_err(|_| failed())?;
    match catalog {
        Some(c) => present(c, cut, at).map_err(|_| failed()),
        None => Ok(cut),
    }
}
mod evidence;
use bdp_protocol::rc811::catalog::leaf::Installation;
mod export;
mod media;
mod revisions;
use bdp_cli::workspace::view::{ReadError, View};
use bdp_postgres::PgScope;
use bdp_protocol::{
    rc811::{VERSION, binding::Failure, selector::Selector},
    route::rc8::{self, Target},
    wire::WireProblem,
};
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::{Request, Response, body::Incoming, header};
use media::Format;
use serde_json::json;
use std::{collections::BTreeMap, sync::Arc};

type Body = http_body_util::combinators::UnsyncBoxBody<Bytes, std::io::Error>;
type Answer = Response<Body>;
fn fixed(data: Bytes) -> Body {
    Full::new(data)
        .map_err(|never| match never {})
        .boxed_unsync()
}
// Protocol §3.6 assigns retry by code, not by HTTP status or envelope.
fn fault_problem(status: u16, code: &str) -> WireProblem {
    let mut p = WireProblem::of(status, code, code, None);
    p.retry = match code {
        "revision-mismatch"
        | "precondition-failed"
        | "identity-taken"
        | "referential-integrity"
        | "resource-not-found"
        | "resource-erased"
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
        (410, "resource-erased", "after-state-change"),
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
fn invalid() -> Answer {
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
fn read_metadata(headers: &hyper::HeaderMap, post_call: bool) -> Result<(), Answer> {
    if headers.keys().any(|k| k.as_str().starts_with("bdp-meta-")) {
        return Err(invalid());
    }
    let mut values = headers.get_all("bdp-request-metadata").iter();
    if let Some(value) = values.next() {
        if post_call || values.next().is_some() || !value.as_bytes().is_ascii() {
            return Err(invalid());
        }
        bdp_protocol::rc811::request::metadata(value.as_bytes()).map_err(|_| invalid())?;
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

struct Local {
    evidence: Option<evidence::Sink>,
    graph_writes: bool,
    trace_calls: bool,
    catalog: Option<Arc<Installation>>,
    writes: tokio::sync::Mutex<bool>, // latched after an uncertain trace boundary
    history: revisions::History,
    positions: bdp_postgres::positions::PagePositions,
    store: Arc<PgScope>,
    mount: String,
    base: String,
    authority: String,
}

// This profile issues no entity tags. Only an unquoted wildcard can
// match. Never turn a list of tags or a repeated field into a wildcard.
fn wildcard<B>(req: &Request<B>) -> bool {
    let mut fields = req.headers().get_all(header::IF_NONE_MATCH).iter();
    req.method() == hyper::Method::GET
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
                && answer.status() == hyper::StatusCode::OK
                && answer.extensions().get::<api::Unsettled>().is_none() =>
        {
            let mut empty = Response::new(fixed(Bytes::new()));
            *empty.status_mut() = hyper::StatusCode::NOT_MODIFIED;
            empty
        }
        Ok(answer) | Err(answer) => answer,
    }
}

impl Local {
    async fn respond(&self, req: Request<Incoming>) -> Result<Answer, std::io::Error> {
        let mut response = match select_version(&req, || {
            req.method() == hyper::Method::GET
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
        if matches!(target, Target::Scope("import")) && req.method() == hyper::Method::POST {
            return self.import(req).await;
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
            Target::Scope("export") => &["history", "bdp-format"],
            Target::Scope("changes") => &["epoch", "after", "limit", "bdp-format"],
            Target::Revisions(_) => &["after", "limit", "bdp-format", "bdp-page-size"],
            Target::Show(_) => &["revision", "select", "bdp-format", "bdp-page-size"],
            Target::Scope("list") => &[
                "includeSystem",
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
        if req.method() != hyper::Method::GET {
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
            Target::Scope("export") => return self.export(&q).await,
            Target::Scope("changes") => return self.changes(&q, format, req.headers()).await,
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
                             "provenance":true,"storageClasses":["durable"]},
                    "pages":{"maxPageSize":100,"minLifetimeSeconds":bdp_postgres::positions::PagePositions::MIN_SECONDS},
                    "intrinsics":{"export":{"history":false,"continuation":false},"changes":{"sse":true},"revisions":{},"show":{},"list":{},"types":{},"operations":{}}
                });
                if self
                    .catalog
                    .as_ref()
                    .is_some_and(|c| !c.graph_only() || self.graph_writes)
                {
                    capabilities["intrinsics"]["call"] = json!({});
                    capabilities["intrinsics"]["import"] =
                        json!({"history":false,"atomic":true,"maxBytes":api::MAX});
                }
                if self.trace_calls {
                    capabilities["intrinsics"]["changes"]["tracing"] = json!(true);
                }
                if format == Format::Markdown {
                    return Ok(self.linked(media::front(&capabilities, "")));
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
                return self.collection(rows, format, size, preferred).await;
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
            ReadError::Retired => problem(410, "resource-erased"),
            ReadError::Unavailable => problem(503, "temporarily-unavailable"),
        };
        if let Target::Show(id) = target {
            let text = view
                .show(
                    &id,
                    q.get("revision").map(String::as_str),
                    selector.as_ref(),
                )
                .map_err(error)?;
            if format == Format::Markdown {
                return media::show(&text).map(|r| self.linked(r));
            }
            return Ok(self.linked(json(text)));
        }
        let system = match q.get("includeSystem").map(String::as_str) {
            Some("true") => true,
            Some("false") | None => false,
            _ => return Err(invalid()),
        };
        let limit = match q.get("limit") {
            None => usize::MAX,
            Some(n) if n.bytes().all(|b| b.is_ascii_digit()) => {
                match n.parse::<usize>().map_err(|_| invalid())? {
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

pub(super) async fn serve(
    scope: &str,
    mount: &str,
    port: u16,
    catalog: Option<Installation>,
    initialize: bool,
    graph_writes: bool,
    trace_calls: bool,
    proof: Option<std::path::PathBuf>,
) -> anyhow::Result<()> {
    let mount = match mount {
        "/" => "",
        "/v-bdp/" | "/v-bdp" => "/v-bdp",
        _ => anyhow::bail!("expected / or /v-bdp/"),
    };
    anyhow::ensure!(scope == "rust:pg", "expected --scope rust:pg");
    let socket = std::env::var("BDP_PG_SOCKET")?;
    anyhow::ensure!(
        socket.starts_with('/')
            && socket
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"/._-".contains(&c)),
        "expected absolute local socket directory"
    );
    let evidence = proof.as_deref().map(evidence::Sink::create).transpose()?;
    let mut store = PgScope::connect(
        &format!("host={socket} dbname=postgres user=tester"),
        if catalog.is_some() {
            "rc811-bound"
        } else {
            "rc811-local"
        },
    )
    .await
    .map_err(|e| anyhow::anyhow!("{e:?}"))?;
    if let Some(c) = &catalog {
        if trace_calls {
            store = store.with_trace();
        }
        store = bdp_cli::workspace::open::admit(store, c, initialize).await?;
    } else {
        store
            .prepare_change_log()
            .await
            .map_err(|e| anyhow::anyhow!("{e:?}"))?;
        store
            .journal()
            .await
            .map_err(|e| anyhow::anyhow!("{e:?}"))?;
    }
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port)).await?;
    let base = format!("http://{}{mount}", listener.local_addr()?);
    let positions = store
        .page_positions(&base, VERSION)
        .await
        .map_err(|e| anyhow::anyhow!("{e:?}"))?;
    listen(
        store,
        listener,
        base,
        mount,
        positions,
        catalog,
        graph_writes,
        trace_calls,
        evidence,
    )
    .await
}

#[cfg(unix)]
pub(crate) async fn prepared(
    store: PgScope,
    listener: tokio::net::TcpListener,
    mount: &str,
    catalog: Option<Installation>,
) -> anyhow::Result<()> {
    let base = format!("http://{}{mount}", listener.local_addr()?);
    let positions = store
        .retained_positions(&base, VERSION)
        .await
        .map_err(|_| anyhow::anyhow!("missing page domain"))?;
    listen(
        store, listener, base, mount, positions, catalog, false, false, None,
    )
    .await
}

async fn listen(
    store: PgScope,
    listener: tokio::net::TcpListener,
    base: String,
    mount: &str,
    positions: bdp_postgres::positions::PagePositions,
    catalog: Option<Installation>,
    graph_writes: bool,
    trace_calls: bool,
    evidence: Option<evidence::Sink>,
) -> anyhow::Result<()> {
    if let Some(sink) = &evidence {
        sink.record("open", Some(0), json!({"scope":format!("{base}/")}));
    }
    let local = Arc::new(Local {
        evidence,
        graph_writes,
        trace_calls,
        catalog: catalog.map(Arc::new),
        writes: Default::default(),
        history: Default::default(),
        positions,
        store: Arc::new(store),
        mount: mount.into(),
        base,
        authority: listener.local_addr()?.to_string(),
    });
    println!("{}/", local.base);
    loop {
        let (stream, _) = listener.accept().await?;
        let local = local.clone();
        let id = local
            .evidence
            .as_ref()
            .map(|s| s.record("accept", None, json!({})));
        tokio::spawn(async move {
            let connection = hyper::server::conn::http1::Builder::new()
                .keep_alive(false)
                .timer(hyper_util::rt::TokioTimer::new())
                .header_read_timeout(std::time::Duration::from_secs(15))
                .serve_connection(
                    hyper_util::rt::TokioIo::new(stream),
                    hyper::service::service_fn(|req| {
                        let service = local.clone();
                        async move {
                            if let (Some(s), Some(n)) = (&service.evidence, id) {
                                s.observe(n, &req, &service)
                            }
                            let response =
                                if service.trace_calls && req.method() == hyper::Method::POST {
                                    // A disconnected HTTP driver drops the join handle,
                                    // not the finite task that owns the writer lock.
                                    let owner = service.clone();
                                    tokio::spawn(async move { owner.respond(req).await })
                                        .await
                                        .map_err(std::io::Error::other)??
                                } else {
                                    service.respond(req).await?
                                };
                            if let (Some(s), Some(n)) = (&service.evidence, id) {
                                s.prepared(n, &response)
                            }
                            Ok::<_, std::io::Error>(response)
                        }
                    }),
                );
            let complete = connection.await.is_ok();
            if let (Some(s), Some(n)) = (&local.evidence, id) {
                s.record("finish", Some(n), json!({"complete":complete}));
            }
        });
    }
}

#[cfg(test)]
mod conditional_tests {
    use super::*;
    #[test]
    fn match_only_successful_get() {
        let mut req = Request::builder()
            .header(header::IF_NONE_MATCH, " * ")
            .body(())
            .unwrap();
        assert!(wildcard(&req));
        req.headers_mut()
            .append(header::IF_NONE_MATCH, header::HeaderValue::from_static("*"));
        assert!(!wildcard(&req));
        for (method, value) in [
            ("POST", "*"),
            ("GET", "\"*\""),
            ("GET", "W/\"probe\""),
            ("GET", "\"a\", \"b\""),
        ] {
            assert!(!wildcard(
                &Request::builder()
                    .method(method)
                    .header(header::IF_NONE_MATCH, value)
                    .body(())
                    .unwrap()
            ));
        }
        assert_eq!(conditional(true, Err(missing())).status(), 404);
        assert_eq!(conditional(true, Err(json("{}".into()))).status(), 200);
        assert_eq!(conditional(false, Ok(json("{}".into()))).status(), 200);
    }
    #[tokio::test]
    async fn no_new_correlation_on_not_modified() {
        let mut answer = json("{}".into());
        for name in ["bdp-call-id", "bdp-cause", "bdp-reply-metadata"] {
            answer
                .headers_mut()
                .insert(name, header::HeaderValue::from_static("value"));
        }
        let response = conditional(true, Ok(answer));
        assert_eq!(response.status(), 304);
        assert!(response.headers().is_empty());
        assert!(
            response
                .into_body()
                .collect()
                .await
                .unwrap()
                .to_bytes()
                .is_empty()
        );
    }
}

#[test]
fn continuation_version_is_fixed_at_issue() {
    for (version, issued, status) in [
        (None, true, 200),
        (Some(VERSION), true, 200),
        (Some("0.2.3-rc.8"), true, 400),
        (Some("0.2.3-rc.8"), false, 406),
        (Some("invalid"), false, 400),
    ] {
        let mut req = Request::new(());
        if let Some(v) = version {
            req.headers_mut().insert("bdp-version", v.parse().unwrap());
        }
        assert_eq!(
            select_version(&req, || issued)
                .err()
                .map_or(200, |p| p.status().as_u16()),
            status
        );
    }
}
