//! Opt-in disposable service. No ambient authority, credential or retry.
use super::*;
use bdp_cli::workspace::{
    self, FailureAt,
    restore::{self, Policy},
};
use bdp_postgres::history::WriterEvidence;
use bdp_protocol::rc811::{binding::Member, request};
use hyper::{HeaderMap, Method};
use serde_json::Value;
pub(super) const MAX: usize = 8 * 1024 * 1024;
// A writer which lost the commit acknowledgement cannot send a bare
// refusal or a settled fault. Signal the transport to abort before headers.
#[derive(Clone)]
pub(super) struct Unsettled;
fn unknown() -> Answer {
    let mut response = Response::new(fixed(Bytes::new()));
    response.extensions_mut().insert(Unsettled);
    response
}

// After closed Request validation and before dispatch or trace. Safe
// reads have no committed state. This listener offers no keyed replay.
fn writer_context(m: Member, request: &mut Value) -> Result<Option<WriterEvidence>, Answer> {
    if request.get("idempotencyKey").is_some() {
        return Err(unsupported());
    }
    if m.safe() {
        return Ok(None);
    }
    request
        .get_mut("provenance")
        .map(|p| WriterEvidence::from_caller(p.take()).ok_or_else(unsupported))
        .transpose()
}

#[test]
fn caller_attribution_is_independent_of_retry_support() {
    use Member::*;
    for member in [Show, List, Create, Update, Delete] {
        for raw in [
            r#"{"arguments":{}}"#,
            r#"{"arguments":{},"provenance":{}}"#,
            r#"{"arguments":{},"provenance":{"principals":[{"id":"urn:example:writer","displayName":"A","roles":["writer"]}],"message":"edit","metadata":{"k":1}},"metadata":{"k":2}}"#,
        ] {
            let mut r = request::decode(raw.as_bytes()).unwrap();
            let expected = !member.safe() && r.get("provenance").is_some();
            assert_eq!(
                writer_context(member, &mut r.clone())
                    .ok()
                    .unwrap()
                    .is_some(),
                expected
            );
            r["idempotencyKey"] = Value::from("key");
            assert!(writer_context(member, &mut r).is_err());
        }
    }
}

fn unsupported() -> Answer {
    problem(501, "capability-not-supported")
}
fn unavailable() -> Answer {
    problem(503, "temporarily-unavailable")
}
pub(super) fn method(allowed: &'static str) -> Answer {
    let mut answer = problem(405, "method-not-allowed");
    answer
        .headers_mut()
        .insert(header::ALLOW, header::HeaderValue::from_static(allowed));
    answer
}
fn input(headers: &HeaderMap, mime: &str) -> Result<(), Answer> {
    let mut it = headers.get_all(header::CONTENT_TYPE).iter();
    let mut parts = it
        .next()
        .and_then(|h| h.to_str().ok())
        .unwrap_or("")
        .split(';')
        .map(str::trim);
    if it.next().is_some()
        || !parts.next().unwrap().eq_ignore_ascii_case(mime)
        || !parts.all(|p| p.eq_ignore_ascii_case("charset=utf-8"))
        || headers.contains_key(header::CONTENT_ENCODING)
    {
        return Err(problem(415, "unsupported-media-type"));
    }
    Ok(())
}
async fn bytes(body: Incoming) -> Result<Bytes, Answer> {
    http_body_util::Limited::new(body, MAX)
        .collect()
        .await
        .map(|c| c.to_bytes())
        .map_err(|e| {
            if e.is::<http_body_util::LengthLimitError>() {
                problem(413, "request-too-large")
            } else {
                problem(400, "malformed-request")
            }
        })
}
fn bare(e: Failure) -> Answer {
    match e {
        Failure::Invalid => invalid(),
        Failure::Unsupported => unsupported(),
        Failure::Method => method("POST"),
    }
}
fn delivery(
    headers: &HeaderMap,
    list: bool,
    preference: Option<&str>,
    post: bool,
) -> Result<Format, Answer> {
    use Format::*;
    let unacceptable = || problem(406, "not-acceptable");
    let options: &[Format] = if list {
        // Protocol §3.2. On initial requests only an explicit Page range
        // can score. Visit it first to win ties without changing defaults.
        &[Page, Json, Markdown, Lines, Events]
    } else {
        &[Json, Markdown]
    };
    let accept = headers.get_all(header::ACCEPT);
    let free = !headers.contains_key(header::ACCEPT)
        || accept.iter().count() == 1 && headers[header::ACCEPT] == "*/*";
    if let Some(p) = preference {
        let chosen = match p {
            "json" => Json,
            "markdown" => Markdown,
            "jsonl" => Lines,
            "sse" => Events,
            "page" => Page,
            "" => return Err(invalid()),
            _ => return Err(unacceptable()),
        };
        if post && !free && media::score(chosen, headers, true) == 0. {
            return Err(invalid());
        }
        return options
            .contains(&chosen)
            .then_some(chosen)
            .ok_or_else(unacceptable);
    }
    if free {
        return Ok(Json);
    }
    let mut best = 0.;
    let mut winner = None;
    for &o in options {
        let q = media::score(o, headers, true);
        if q > best {
            best = q;
            winner = Some(o)
        }
    }
    winner.ok_or_else(unacceptable)
}
#[test]
fn initial_list_prefers_explicit_page_only_on_equal_or_higher_quality() {
    use Format::*;
    for post in [false, true] {
        let mut h = HeaderMap::new();
        for (accept, expected) in [
            ("application/json, application/json;bdp=page", Page),
            ("application/json;bdp=page, application/json", Page),
            ("text/markdown, application/json;bdp=page", Page),
            ("application/json;bdp=page, text/markdown", Page),
            (
                "application/json;bdp=page;q=0.8, application/json;q=0.9",
                Json,
            ),
            ("text/markdown;q=0.6, application/json;bdp=page;q=0.6", Page),
            ("application/json;bdp=page;q=0, */*", Json),
            ("application/*", Json),
            ("*/*", Json),
        ] {
            h.insert(header::ACCEPT, accept.parse().unwrap());
            assert_eq!(
                delivery(&h, true, None, post).ok(),
                Some(expected),
                "{accept}"
            );
        }
        h.insert(
            header::ACCEPT,
            "application/json, application/json;bdp=page"
                .parse()
                .unwrap(),
        );
        assert_eq!(delivery(&h, true, Some("json"), post).ok(), Some(Json));
        h.insert(
            header::ACCEPT,
            "application/json;bdp=page;q=0".parse().unwrap(),
        );
        assert_eq!(delivery(&h, true, None, post).unwrap_err().status(), 406);
    }
}

fn settle(id: &str, get: bool, status: u16, outcome: Value, transaction: Option<String>) -> Answer {
    let mut response = if get {
        let mut answer = json(outcome.to_string());
        for key in ["bdp-call-id", "bdp-cause"] {
            answer.headers_mut().insert(
                key,
                header::HeaderValue::from_str(&format!("\"{id}\"")).unwrap(),
            );
        }
        answer
    } else {
        let mut reply = json!({"callId":id,"cause":id,"outcome":outcome});
        if let Some(tx) = transaction {
            reply["transaction"] = json!(tx);
        }
        json(reply.to_string())
    };
    *response.status_mut() = hyper::StatusCode::from_u16(status).unwrap();
    response
}
// Protocol 2732–42 borrows only the IdempotencyKey syntax. Do not
// normalize, split a comma list, reserve a key or enter Call replay.
pub(super) fn import_key(headers: &HeaderMap, segmented: bool) -> Result<(), Answer> {
    let mut fields = headers.get_all("bdp-import-key").iter();
    match (segmented, fields.next(), fields.next()) {
        (false, None, None) => Ok(()),
        (true, Some(value), None)
            if (1..=256).contains(&value.as_bytes().len())
                && value
                    .as_bytes()
                    .iter()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')) =>
        {
            Ok(())
        }
        _ => Err(invalid()),
    }
}

// Protocol 358, 2785–89. Only a POST can be a continuation. Its
// position is opaque and it may never reuse an initial Import key.
pub(super) fn decline_segment<B>(req: &Request<B>) -> Answer {
    if req.method() != Method::POST {
        return method("POST");
    }
    import_key(req.headers(), false)
        .err()
        .unwrap_or_else(unsupported)
}

#[test]
fn continuation_method_before_key_and_capability() {
    for (verb, key, status) in [
        ("GET", true, 405),
        ("PUT", false, 405),
        ("POST", true, 400),
        ("POST", false, 501),
    ] {
        let mut request = Request::builder().method(verb);
        if key {
            request = request.header("BDP-Import-Key", "test");
        }
        let answer = decline_segment(&request.body(()).unwrap());
        assert_eq!(answer.status(), status);
        if status == 405 {
            assert_eq!(answer.headers()[header::ALLOW], "POST");
        }
    }
}

#[test]
fn import_key_is_one_initial_segment_field_only() {
    let mut h = HeaderMap::new();
    assert!(import_key(&h, false).is_ok());
    assert_eq!(import_key(&h, true).unwrap_err().status(), 400);
    for (key, valid) in [
        ("a", true),
        ("Z_9-", true),
        (&"A".repeat(256), true),
        (&"A".repeat(257), false),
        ("", false),
        ("a.b", false),
        ("a,b", false),
        ("a b", false),
        ("a%20", false),
    ] {
        h.insert("BDP-Import-Key", key.parse().unwrap());
        assert_eq!(import_key(&h, true).is_ok(), valid);
        assert!(import_key(&h, false).is_err());
        h.append("bdp-import-key", "a".parse().unwrap());
        assert!(import_key(&h, true).is_err());
    }
}

impl Local {
    pub(super) async fn import(&self, req: Request<Incoming>) -> Result<Answer, Answer> {
        let c = self
            .catalog
            .as_ref()
            .filter(|c| !c.graph_only() || self.graph_writes);
        // Keep the absent-offer refusal independent of the upload body and media.
        if c.is_some() {
            input(req.headers(), "application/jsonl")?;
            read_metadata(req.headers(), false)?;
            if req.headers().contains_key(header::ACCEPT)
                && media::score(Format::Json, req.headers(), true) == 0.
            {
                return Err(problem(406, "not-acceptable"));
            }
        }
        let q = rc8::scalar_query(
            req.uri().query().unwrap_or_default(),
            &["dryRun", "conflict", "segmented"],
            &Target::Scope("import"),
        )
        .map_err(|_| invalid())?;
        let flag = |key: &str| match q.get(key).map(String::as_str) {
            None | Some("false") => Ok(false),
            Some("true") => Ok(true),
            _ => Err(invalid()),
        };
        let segmented = flag("segmented")?;
        import_key(req.headers(), segmented)?;
        let preview = flag("dryRun")?;
        let policy = match q.get("conflict").map(String::as_str) {
            None | Some("fail") => Policy::Fail,
            Some("replace") => Policy::Replace,
            Some("skip") => Policy::Skip,
            _ => return Err(invalid()),
        };
        if segmented {
            return Err(unsupported());
        }
        let c = c.ok_or_else(unsupported)?;
        let data = bytes(req.into_body()).await?;
        let guard = self.writes.lock().await;
        if *guard {
            return Err(unavailable());
        }
        match restore::restore(&self.store, c, &data, policy, preview).await {
            Ok(report) => Ok(json(report.to_string())),
            Err(restore::Error::File(e)) => Err(Response::builder()
                .status(e.status)
                .header(header::CONTENT_TYPE, "application/problem+json")
                .body(fixed(e.body.into()))
                .unwrap()),
            Err(restore::Error::Record(e)) => Err(match e {
                FailureAt::Before(e) => bare(e),
                FailureAt::Fault(s, k) => problem(s, k),
                FailureAt::Unavailable => unavailable(),
                FailureAt::Unknown => unknown(),
            }),
        }
    }
    pub(super) async fn call(
        &self,
        c: &Installation,
        id: &str,
        req: Request<Incoming>,
    ) -> Result<Answer, Answer> {
        let Some(m) = c.callable(id) else {
            if c.points().contains_key(id) {
                return Err(method(""));
            }
            let cut = self.store.journal().await.map_err(|_| unavailable())?;
            return Err(match cut.revisions.iter().rev().find(|r| r.id == id) {
                None => missing(),
                Some(r) if r.operation == "delete" => problem(410, "resource-retired"),
                _ => method(""),
            });
        };
        let get = req.method() == Method::GET;
        if get && !m.safe() || !get && req.method() != Method::POST {
            return Err(method(if m.safe() { "GET, POST" } else { "POST" }));
        }
        import_key(req.headers(), false)?;
        let (parts, body) = req.into_parts();
        let raw = parts.uri.query().unwrap_or_default();
        let h = &parts.headers;
        let (args, pref, size, evidence) = if get {
            read_metadata(h, false)?;
            if !bytes(body).await?.is_empty() {
                return Err(invalid());
            }
            let q = m.get(raw).map_err(bare)?;
            (q.arguments, q.format, q.size, None)
        } else {
            input(h, "application/json")?;
            let mut q = rc8::scalar_query(raw, &["bdp-page-size"], &Target::Call(id.into()))
                .map_err(|_| invalid())?;
            let mut r = request::decode(&bytes(body).await?).map_err(|e| match e {
                request::Invalid::InvalidParameter => invalid(),
                request::Invalid::MalformedRequest => problem(400, "malformed-request"),
            })?;
            read_metadata(h, true)?;
            if r.get("calledBy").is_some() {
                return Err(invalid());
            }
            let evidence = writer_context(m, &mut r)?;
            (
                r["arguments"].take(),
                r["outputFormat"].as_str().map(str::to_owned),
                q.remove("bdp-page-size"),
                evidence,
            )
        };
        let f = delivery(h, m == Member::List, pref.as_deref(), !get)?;
        let size = match size {
            None if f == Format::Page => Some(100),
            None => None,
            Some(s)
                if m == Member::List
                    && (f == Format::Page
                        || f == Format::Markdown
                            && (pref.is_some() || media::explicit_markdown(h)))
                    && s.bytes().all(|b| b.is_ascii_digit()) =>
            {
                let n = s
                    .bytes()
                    .fold(0usize, |n, b| (n * 10 + usize::from(b - b'0')).min(100));
                if n == 0 {
                    return Err(invalid());
                }
                Some(n)
            }
            _ => return Err(invalid()),
        };
        let base = format!("{}/", self.base);
        m.validate(&base, &args).map_err(bare)?;
        let call = uuid::Uuid::new_v4().to_string();
        let (value, tx) = if m.safe() {
            let cut = projected_cut(&self.store, self.catalog.as_deref(), At::Current).await?;
            let view = View {
                catalog: Some(c),
                cut,
            };
            let error = |e| match e {
                ReadError::Missing => missing(),
                ReadError::Retired => problem(410, "resource-retired"),
                ReadError::Invalid => invalid(),
                ReadError::Unavailable => unavailable(),
            };
            if m == Member::List {
                let rows = view
                    .list(
                        args["includeSystem"] == true,
                        args["limit"].as_f64().unwrap_or(0.) as usize,
                        &BTreeMap::new(),
                    )
                    .map_err(error)?;
                match f {
                    Format::Json => (
                        serde_json::from_str(&format!("[{}]", rows.join(",")))
                            .map_err(|_| unavailable())?,
                        None,
                    ),
                    Format::Events => {
                        return Ok(
                            f.response(rows.iter().map(|v| format!("data: {v}\n\n")).collect())
                        );
                    }
                    _ => {
                        return self
                            .collection(rows, f, size, if get { pref.as_deref() } else { None })
                            .await;
                    }
                }
            } else {
                let selector = args
                    .get("select")
                    .map(|s| Selector::parse(&s.to_string()))
                    .transpose()
                    .map_err(bare)?;
                let target = &args["target"];
                let row = view
                    .show(
                        target["id"].as_str().unwrap(),
                        target["rev"].as_str(),
                        selector.as_ref(),
                    )
                    .map_err(error)?;
                if f == Format::Markdown {
                    return media::show(&row);
                }
                (serde_json::from_str(&row).map_err(|_| unavailable())?, None)
            }
        } else {
            let mut blocked = self.writes.lock().await;
            if *blocked {
                return Err(unavailable());
            }
            let format = if f == Format::Markdown {
                "markdown"
            } else {
                "json"
            };
            if self.trace_calls {
                let cut = self.store.journal().await.map_err(|_| unavailable())?;
                workspace::graph::before_dispatch(c, m, &args, &cut).map_err(|e| match e {
                    FailureAt::Before(e) => bare(e),
                    _ => unavailable(),
                })?;
                let op = &c.points().get(id).ok_or_else(unavailable)?["id"];
                *blocked = true;
                self.store.append_trace(&json!({"kind":"call-enter","operation":op,"callId":call,"cause":call,"outputFormat":format})).await.map_err(|_|unknown())?;
            }
            let result =
                workspace::mutate_attributed(&self.store, c, &base, m, &args, evidence.as_ref())
                    .await;
            if self.trace_calls {
                let (actual, outcome) = match &result {
                    Ok(r) => (format, json!({"kind":"success","value":r.value})),
                    Err(FailureAt::Fault(status, code)) => (
                        "json",
                        json!({"kind":"fault","problem":fault_problem(*status,code)}),
                    ),
                    _ => return Err(unknown()),
                };
                self.store.append_trace(&json!({"kind":"call-leave","callId":call,"cause":call,"outputFormat":actual,"outcome":outcome})).await.map_err(|_|unknown())?;
                *blocked = false;
            }
            match result {
                Ok(r) => (r.value, r.transaction),
                Err(FailureAt::Before(e)) => return Err(bare(e)),
                Err(FailureAt::Unavailable) => return Err(unavailable()),
                Err(FailureAt::Unknown) => return Err(unknown()),
                Err(FailureAt::Fault(status, code)) => {
                    return Ok(settle(
                        &call,
                        false,
                        status,
                        json!({"kind":"fault","problem":fault_problem(status,code)}),
                        None,
                    ));
                }
            }
        };
        if f == Format::Markdown {
            if m == Member::Delete {
                return Ok(media::front(&value, ""));
            }
            return media::show(&value.to_string());
        }
        Ok(settle(
            &call,
            get,
            200,
            json!({"kind":"success","value":value}),
            tx,
        ))
    }
}
