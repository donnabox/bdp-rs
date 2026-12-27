//! Anonymous loopback development profile for disposable, single-writer PG
//! stores. No fallback to the ordinary server or saved client configuration.
mod changes;
mod export;
mod media;
mod revisions;
use bdp_postgres::PgScope;
use bdp_protocol::{
    rc811::{binding::Failure, selector::Selector, VERSION},
    route::rc8::{self, Target},
    wire::WireProblem,
};
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::{body::Incoming, header, Request, Response};
use media::Format;
use serde_json::json;
use std::{collections::BTreeMap, convert::Infallible, sync::Arc};

type Body = http_body_util::combinators::UnsyncBoxBody<Bytes, std::io::Error>;
type Answer = Response<Body>;
fn fixed(data: Bytes) -> Body {
    Full::new(data)
        .map_err(|never| match never {})
        .boxed_unsync()
}
fn problem(status: u16, code: &str) -> Answer {
    let mut p = WireProblem::of(status, code, code, None);
    p.retry = match status {
        410 if code == "cursor-expired" => "never",
        404 | 410 => "after-state-change",
        503 => "after-delay",
        _ => "never",
    }
    .into();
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
fn select_version(req: &Request<Incoming>) -> Result<(), Answer> {
    let mut values = req.headers().get_all("bdp-version").iter();
    if let Some(v) = values.next() {
        let v = v.to_str().map_err(|_| invalid())?;
        if values.next().is_some() || semver::Version::parse(v).is_err() {
            return Err(invalid());
        }
        if v != VERSION {
            return Err(problem(406, "unsupported-version"));
        }
    }
    Ok(())
}

struct Local {
    history: revisions::History,
    windows: media::Windows,
    store: Arc<PgScope>,
    mount: String,
    base: String,
    authority: String,
}

impl Local {
    async fn respond(&self, req: Request<Incoming>) -> Result<Answer, Infallible> {
        let mut response = match select_version(&req) {
            Err(p) => p,
            Ok(()) => {
                let mut answer = self.read(req).await.unwrap_or_else(|p| p);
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
    async fn read(&self, req: Request<Incoming>) -> Result<Answer, Answer> {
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
        let allowed: &[&str] = match &target {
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
        let raw = req.uri().query().unwrap_or_default();
        if let Target::Page(token) = target {
            let preferred = rc8::page_format(raw).map_err(|_| invalid())?;
            return self.resume(token, req.headers(), preferred.as_deref());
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
                let about=format!(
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
                let capabilities = json!({
                    "scope":{"idModel":"permanent","revisionModel":"versioned",
                             "provenance":true,"storageClasses":["durable"]},
                    "pages":{"maxPageSize":100,"minLifetimeSeconds":60},
                    "intrinsics":{"export":{"history":false,"continuation":false},"changes":{"sse":true},"revisions":{},"show":{},"list":{},"types":{},"operations":{}}
                });
                if format == Format::Markdown {
                    return Ok(self.linked(media::front(&capabilities, "")));
                }
                return Ok(self.linked(json(capabilities.to_string())));
            }
            Target::Scope("operations" | "types") => {
                return self.collection(vec![], format, size, preferred)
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
        let cut = self
            .store
            .journal()
            .await
            .map_err(|_| problem(503, "temporarily-unavailable"))?;
        if let Target::Show(id) = target {
            let pin = q.get("revision");
            if pin.is_some_and(String::is_empty) {
                return Err(invalid());
            }
            let r = cut
                .revisions
                .into_iter()
                .rev()
                .find(|r| r.id == id && pin.is_none_or(|v| v == &r.rev))
                .ok_or_else(missing)?;
            if r.operation == "delete" && pin.is_none() {
                return Err(problem(410, "resource-erased"));
            }
            let text = match selector {
                Some(s) => s
                    .project(&r.representation)
                    .map_err(|_| problem(503, "temporarily-unavailable"))?,
                None => r.representation,
            };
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
        let mut heads = BTreeMap::new();
        for r in cut.revisions {
            heads.insert(r.id, (r.operation, r.representation));
        }
        let predicates =
            bdp_protocol::rc811::predicates::Predicates::bind(&q, None).map_err(|_| invalid())?;
        let mut items = Vec::new();
        for (id, (op, text)) in heads {
            if op == "delete" || !system && id.starts_with("sys/") {
                continue;
            }
            if predicates
                .matches(&text)
                .map_err(|_| problem(503, "temporarily-unavailable"))?
            {
                items.push(text);
                if items.len() == limit {
                    break;
                }
            }
        }
        self.collection(items, format, size, preferred)
    }
}

pub(super) async fn serve(scope: &str, mount: &str, port: u16) -> anyhow::Result<()> {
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
    let mut store = PgScope::connect(
        &format!("host={socket} dbname=postgres user=tester"),
        "rc811-local",
    )
    .await
    .map_err(|e| anyhow::anyhow!("{e:?}"))?;
    store
        .prepare_change_log()
        .await
        .map_err(|e| anyhow::anyhow!("{e:?}"))?;
    store
        .journal()
        .await
        .map_err(|e| anyhow::anyhow!("{e:?}"))?;
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port)).await?;
    let base = format!("http://{}{mount}", listener.local_addr()?);
    let local = Arc::new(Local {
        history: Default::default(),
        windows: Default::default(),
        store: Arc::new(store),
        mount: mount.into(),
        base,
        authority: listener.local_addr()?.to_string(),
    });
    println!("{}/", local.base);
    loop {
        let (stream, _) = listener.accept().await?;
        let local = local.clone();
        tokio::spawn(async move {
            let connection = hyper::server::conn::http1::Builder::new()
                .keep_alive(false)
                .timer(hyper_util::rt::TokioTimer::new())
                .header_read_timeout(std::time::Duration::from_secs(15))
                .serve_connection(
                    hyper_util::rt::TokioIo::new(stream),
                    hyper::service::service_fn(|req| local.respond(req)),
                );
            let _ = connection.await;
        });
    }
}
