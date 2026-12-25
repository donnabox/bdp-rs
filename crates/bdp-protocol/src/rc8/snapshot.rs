//! Loopback-only immutable JSON fixture for the read prerequisite.
//! No backend opens, authorization decisions, mutation routes or disk writes.
use super::{id_path, JSON, PAGE, VERSION};
use bytes::Bytes;
use http_body_util::Full;
use hyper::{body::Incoming, Request, Response};
use serde::{Deserialize, Serialize};
use serde_json::{json, value::RawValue};
use std::collections::{BTreeMap, HashMap};
use tokio::net::TcpListener;

type Reply = Response<Full<Bytes>>;
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Item {
    id: Id,
    #[serde(rename = "type")]
    kind: String,
    body: Box<RawValue>,
    #[serde(rename = "storageClass", skip_deserializing, default = "ephemeral")]
    storage: &'static str,
}
fn ephemeral() -> &'static str {
    "ephemeral"
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Id {
    id: String,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Position {
    start: usize,
    end: usize,
    size: usize,
}
struct Snapshot {
    base: String,
    mount: String,
    rows: Vec<Item>,
    tokens: HashMap<Position, String>,
    positions: HashMap<String, Position>,
}

fn response(status: u16, media: &str, value: impl Serialize) -> Reply {
    Response::builder()
        .status(status)
        .header("Content-Type", media)
        .header("Vary", "Accept, BDP-Version")
        .header("Cache-Control", "no-store")
        .body(Full::new(Bytes::from(serde_json::to_vec(&value).unwrap())))
        .unwrap()
}
fn problem(status: u16, code: &str) -> Reply {
    let retry = if status == 404 {
        "after-state-change"
    } else {
        "never"
    };
    response(
        status,
        "application/problem+json",
        json!({"status":status,"code":code,
        "title":code,"retry":retry,"type":format!("tag:bdp.dev,2026:problem/{code}")}),
    )
}
fn invalid() -> Reply {
    problem(400, "invalid-parameter")
}
fn decimal(s: &str) -> Option<usize> {
    if s.is_empty() || !s.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    Some(s.parse().unwrap_or(usize::MAX))
}
#[derive(Serialize)]
struct Page<'a> {
    items: &'a [Item],
    #[serde(skip_serializing_if = "Option::is_none")]
    next: Option<String>,
}
impl Snapshot {
    fn page(&mut self, pos: Position) -> Reply {
        let end = (pos.start + pos.size).min(pos.end);
        let next = (end < pos.end).then(|| {
            let successor = Position { start: end, ..pos };
            let token = self
                .tokens
                .entry(successor)
                .or_insert_with(|| uuid::Uuid::new_v4().to_string());
            self.positions.insert(token.clone(), successor);
            format!("{}-/pages/{token}", self.base)
        });
        response(
            200,
            PAGE,
            Page {
                items: &self.rows[pos.start..end],
                next,
            },
        )
    }

    fn handle(&mut self, req: Request<Incoming>) -> Reply {
        let mut versions = req.headers().get_all("BDP-Version").iter();
        if let Some(raw) = versions.next() {
            let Ok(version) = raw.to_str() else {
                return invalid();
            };
            if versions.next().is_some() || semver::Version::parse(version).is_err() {
                return invalid();
            }
            if version != VERSION {
                if req
                    .uri()
                    .path()
                    .strip_prefix(&self.mount)
                    .is_some_and(|p| p.starts_with("-/pages/"))
                {
                    return invalid();
                }
                return problem(406, "unsupported-version");
            }
        }
        let mut reply = self.selected(req);
        reply
            .headers_mut()
            .insert("bdp-version", VERSION.parse().unwrap());
        reply
    }
    fn selected(&mut self, req: Request<Incoming>) -> Reply {
        let missing = || problem(404, "resource-not-found");
        let Some(path) = req.uri().path().strip_prefix(&self.mount) else {
            return missing();
        };
        if req.method() != "GET" {
            let mut r = problem(405, "method-not-allowed");
            r.headers_mut().insert("allow", "GET".parse().unwrap());
            return r;
        }
        let accept = req
            .headers()
            .get("accept")
            .map_or(JSON, |h| h.to_str().unwrap_or(""));
        let page = accept.eq_ignore_ascii_case(PAGE);
        if !page && !accept.eq_ignore_ascii_case(JSON) && accept != "*/*" {
            return problem(406, "not-acceptable");
        }
        let mut size = None;
        let mut limit = None;
        for (name, val) in url::form_urlencoded::parse(req.uri().query().unwrap_or("").as_bytes()) {
            let Some(n) = decimal(&val) else {
                return invalid();
            };
            match name.as_ref() {
                "bdp-page-size" if page && n > 0 && size.is_none() => size = Some(n.min(100)),
                "limit" if path == "-/list" && limit.is_none() => limit = Some(n),
                _ => return invalid(),
            }
        }
        if let Some(token) = path.strip_prefix("-/pages/") {
            if size.is_some() {
                return invalid();
            }
            return match self.positions.get(token).copied() {
                Some(p) => self.page(p),
                None => missing(),
            };
        }
        if matches!(path, "-/list" | "-/types" | "-/operations") {
            let count = if path == "-/list" { self.rows.len() } else { 0 };
            let end = limit.filter(|n| *n > 0).unwrap_or(count).min(count);
            if page {
                return self.page(Position {
                    start: 0,
                    end,
                    size: size.unwrap_or(50),
                });
            }
            return response(200, JSON, &self.rows[..end]);
        }
        if page {
            return problem(406, "not-acceptable");
        }
        let mut answer = match path {
            "" => return response(200, JSON, json!({"version":VERSION})),
            "-/capabilities" => response(
                200,
                JSON,
                json!({
                    "scope":{"storageClasses":["ephemeral"],"revisionModel":"unversioned","idModel":"reusable","provenance":false},
                    "intrinsics":{"list":{},"show":{},"types":{},"operations":{}},
                    "pages":{"maxPageSize":100,"minLifetimeSeconds":300}
                }),
            ),
            _ => {
                if path.split('/').any(|s| s == "-") {
                    return missing();
                }
                if path.to_ascii_lowercase().contains("%2f") {
                    return invalid();
                }
                let id = crate::http::pct_decode(path);
                match self.rows.binary_search_by(|i| i.id.id.cmp(&id)) {
                    Ok(index) => response(200, JSON, &self.rows[index]),
                    Err(_) => return missing(),
                }
            }
        };
        answer.headers_mut().insert(
            "link",
            format!("<{}>; rel=\"service\"", self.base).parse().unwrap(),
        );
        answer
    }
}

pub async fn serve(listener: TcpListener, mount: String, input: &[u8]) -> Result<(), String> {
    let addr = listener.local_addr().map_err(|e| e.to_string())?;
    if !addr.ip().is_loopback()
        || !mount.starts_with('/')
        || !mount.ends_with('/')
        || mount.contains("//")
        || !mount
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/_-".contains(&b))
    {
        return Err("use loopback with / or /prefix/".into());
    }
    let mut sorted = BTreeMap::new();
    for item in serde_json::from_slice::<Vec<Item>>(input).map_err(|e| e.to_string())? {
        id_path(&item.id.id)?;
        if item.kind.is_empty() || sorted.insert(item.id.id.clone(), item).is_some() {
            return Err("empty type or duplicate ID".into());
        }
    }
    let base = format!("http://{addr}{mount}");
    let state = std::sync::Mutex::new(Snapshot {
        base: base.clone(),
        mount,
        rows: sorted.into_values().collect(),
        tokens: HashMap::new(),
        positions: HashMap::new(),
    });
    println!("{base}");
    loop {
        let (stream, _) = listener.accept().await.map_err(|e| e.to_string())?;
        let svc = hyper::service::service_fn(|req| {
            let reply = state.lock().unwrap().handle(req);
            std::future::ready(Ok::<_, std::convert::Infallible>(reply))
        });
        let conn = hyper::server::conn::http1::Builder::new()
            .keep_alive(false)
            .serve_connection(hyper_util::rt::TokioIo::new(stream), svc);
        let _ = tokio::time::timeout(std::time::Duration::from_secs(10), conn).await;
    }
}
