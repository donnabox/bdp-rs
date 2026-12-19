//! Request construction, response decoding, the number-as-id anchor, delete-lowers-to-close, and
//! the GitHub-error → `BdpError` mapping — all with NO live GitHub call and NO token. The round
//! trips at the end drive `send` against a one-shot loopback stub, never `api.github.com`.

use std::sync::{Arc, Mutex};

use bytes::Bytes;
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

mod github_oracle;
use github_oracle::{
    build, fault_code, github_patch_body, lookup_call, next_page_cursor, op, operation_decls,
    resource_from_issue, settle_call, Bdp, GithubScope, GITHUB_AUTHORITY_REV, GITHUB_AUTHORITY_URL,
    OPERATIONS,
};
use bdp_primitives::{
    BdpError, BdpScope, CallValue, CreateBody, Cursor, FieldPath, Filter, Guards, Id, IdModel,
    JsonPatch, Kind, ListCondition, Outcome, Page, PrimitiveCapabilities, RawJson, Request,
    RequestedId, ResourceId, RevisionModel, Rev, Scope, StorageClass,
};

fn args(v: &[(&str, serde_json::Value)]) -> Vec<(String, serde_json::Value)> {
    v.iter().map(|(n, v)| (n.to_string(), v.clone())).collect()
}

// ---- fixtures ----------------------------------------------------------------------------------

/// A minimal but faithful GitHub issue payload.
const ISSUE_42: &str = r#"{
  "number": 42,
  "id": 10000042,
  "node_id": "I_node_42",
  "html_url": "https://github.com/octocat/Hello-World/issues/42",
  "title": "Spelling error in the README",
  "body": "The README misspells `recieve`.",
  "state": "open",
  "user": { "login": "octocat", "id": 1, "node_id": "U_1", "type": "User" },
  "assignees": [],
  "labels": [],
  "comments": 0,
  "locked": false,
  "created_at": "2026-12-08T17:04:05Z",
  "updated_at": "2026-12-08T17:04:05Z",
  "author_association": "OWNER"
}"#;

/// A pull-request row returned through the issues list — the `pull_request` member is the PR
/// discriminator; it must be surfaced, not an error.
const PR_ROW: &str = r#"{
  "number": 7,
  "id": 777,
  "node_id": "PR_7",
  "html_url": "https://github.com/octocat/Hello-World/pull/7",
  "title": "Fix the typo",
  "state": "open",
  "user": { "login": "hubot", "id": 2, "node_id": "U_2", "type": "User" },
  "assignees": [],
  "labels": [],
  "comments": 1,
  "locked": false,
  "created_at": "2026-12-08T18:00:00Z",
  "updated_at": "2026-12-08T18:00:00Z",
  "author_association": "CONTRIBUTOR",
  "pull_request": { "url": "https://api.github.com/repos/octocat/Hello-World/pulls/7" }
}"#;

/// GitHub's error body shape — `{message, errors?, documentation_url}`, NOT RFC 9457.
fn gh_error(message: &str) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "message": message,
        "documentation_url": "https://docs.github.com/rest/issues/issues",
    }))
    .unwrap()
}

// ---- scheme parse ------------------------------------------------------------------------------

#[test]
fn owner_repo_parse() {
    assert!(GithubScope::new("octocat/Hello-World").is_ok());
    for bad in ["octocat", "/repo", "owner/", "a/b/c", ""] {
        assert!(
            matches!(GithubScope::new(bad), Err(BdpError::Unprocessable(_))),
            "`{bad}` must be refused"
        );
    }
}

// ---- the table / addressing --------------------------------------------------------------------

#[test]
fn table_has_the_eight_oracle_operations() {
    let mut ids: Vec<&str> = OPERATIONS.iter().map(|o| o.operation_id).collect();
    ids.sort();
    assert_eq!(
        ids,
        [
            "addLabels", "createComment", "createIssue", "getIssue", "listComments", "listIssues",
            "lockIssue", "updateIssue"
        ]
    );
    // The four `call` rows, and ONLY those, resolve through `call github/<op>`.
    let call_ops: Vec<&str> =
        OPERATIONS.iter().filter(|o| o.bdp == Bdp::Call).map(|o| o.operation_id).collect();
    assert_eq!(call_ops, ["createComment", "listComments", "addLabels", "lockIssue"]);
}

#[test]
fn call_addressing_resolves_only_the_call_rows() {
    assert_eq!(lookup_call("github/createComment").unwrap().operation_id, "createComment");
    assert_eq!(lookup_call("/github/lockIssue").unwrap().method, "PUT");
    // getIssue is the `get` primitive, NOT a callable — and the bare id / unknown name miss too.
    assert!(lookup_call("github/getIssue").is_none());
    assert!(lookup_call("github/updateIssue").is_none());
    assert!(lookup_call("createComment").is_none(), "the github/ prefix is the address");
    assert!(lookup_call("github/nope").is_none());
}

// ---- request construction ----------------------------------------------------------------------

#[test]
fn owner_repo_fill_the_path_from_the_scope() {
    let r = build(op("getIssue").unwrap(), "octo cat", "Hello/World", &args(&[("issue_number", json!(42))]))
        .unwrap();
    // owner/repo are escaped as single segments, so a space or `/` cannot reshape the URL.
    assert_eq!(r.method, "GET");
    assert_eq!(r.path_and_query, "/repos/octo%20cat/Hello%2FWorld/issues/42");
    assert_eq!(r.body, None);
}

#[test]
fn list_query_from_scalars() {
    let r = build(
        op("listIssues").unwrap(),
        "octocat",
        "Hello-World",
        &args(&[("per_page", json!(50)), ("page", json!(2)), ("state", json!("all"))]),
    )
    .unwrap();
    let q = r.path_and_query.split_once('?').unwrap().1;
    assert_eq!(q, "per_page=50&page=2&state=all");
}

#[test]
fn create_body_members_by_name() {
    let r = build(
        op("createIssue").unwrap(),
        "octocat",
        "Hello-World",
        &args(&[("title", json!("Hello")), ("labels", json!(["bug", "p1"]))]),
    )
    .unwrap();
    assert_eq!(r.method, "POST");
    assert_eq!(r.path_and_query, "/repos/octocat/Hello-World/issues");
    assert_eq!(r.body, Some(json!({ "title": "Hello", "labels": ["bug", "p1"] })));
    // A body-declaring op with no member still sends `{}`, so GitHub answers the missing `title`.
    assert_eq!(build(op("createIssue").unwrap(), "o", "r", &[]).unwrap().body, Some(json!({})));
}

#[test]
fn call_op_paths() {
    let c = build(op("createComment").unwrap(), "octocat", "Hello-World", &args(&[("issue_number", json!(42)), ("body", json!("thanks!"))])).unwrap();
    assert_eq!(c.method, "POST");
    assert_eq!(c.path_and_query, "/repos/octocat/Hello-World/issues/42/comments");
    assert_eq!(c.body, Some(json!({ "body": "thanks!" })));

    let l = build(op("listComments").unwrap(), "octocat", "Hello-World", &args(&[("issue_number", json!(42)), ("per_page", json!(10))])).unwrap();
    assert_eq!(l.method, "GET");
    assert_eq!(l.path_and_query, "/repos/octocat/Hello-World/issues/42/comments?per_page=10");

    let lock = build(op("lockIssue").unwrap(), "octocat", "Hello-World", &args(&[("issue_number", json!(42)), ("lock_reason", json!("resolved"))])).unwrap();
    assert_eq!(lock.method, "PUT");
    assert_eq!(lock.path_and_query, "/repos/octocat/Hello-World/issues/42/lock");
    assert_eq!(lock.body, Some(json!({ "lock_reason": "resolved" })));
}

#[test]
fn pre_dispatch_refusals() {
    let getissue = op("getIssue").unwrap();
    let param = |e: BdpError| match e {
        BdpError::InvalidParameter { param, .. } => param,
        other => panic!("expected invalid-parameter, got {other:?}"),
    };
    assert_eq!(param(build(getissue, "o", "r", &[]).unwrap_err()), "issue_number");
    assert_eq!(param(build(getissue, "o", "r", &args(&[("issue_number", json!(1)), ("bogus", json!(2))])).unwrap_err()), "bogus");
    assert_eq!(param(build(getissue, "o", "r", &args(&[("issue_number", json!({"x":1}))])).unwrap_err()), "issue_number");
}

// ---- JSON Patch → GitHub body ------------------------------------------------------------------

fn patch(v: serde_json::Value) -> JsonPatch {
    JsonPatch(RawJson(Bytes::from(serde_json::to_vec(&v).unwrap())))
}

#[test]
fn patch_lowers_body_paths_to_github_fields() {
    let got = github_patch_body(&patch(json!([
        { "op": "replace", "path": "/body/title", "value": "New title" },
        { "op": "add", "path": "/body/labels", "value": ["bug"] },
        { "op": "remove", "path": "/body/milestone" }
    ])))
    .unwrap();
    assert_eq!(got, json!({ "title": "New title", "labels": ["bug"], "milestone": null }));
    // An empty patch is a no-op body.
    assert_eq!(github_patch_body(&patch(json!([]))).unwrap(), json!({}));
}

#[test]
fn patch_refuses_what_it_cannot_lower() {
    for bad in [
        json!([{ "op": "replace", "path": "/type", "value": "x" }]),
        json!([{ "op": "replace", "path": "/body/node_id", "value": "x" }]),
        json!([{ "op": "replace", "path": "/body/body/nested", "value": "x" }]),
        json!([{ "op": "move", "path": "/body/title", "from": "/body/body" }]),
        json!([{ "op": "add", "path": "/body/title" }]),
    ] {
        assert!(
            matches!(github_patch_body(&patch(bad.clone())), Err(BdpError::InvalidParameter { .. })),
            "must refuse: {bad}"
        );
    }
}

// ---- response decoding / number anchoring ------------------------------------------------------

#[test]
fn number_is_the_anchor_and_the_body_carries_the_global_ids() {
    let issue: serde_json::Value = serde_json::from_str(ISSUE_42).unwrap();
    let res = resource_from_issue(&issue).unwrap();
    // The anchor is the per-repo `number`, not `id`/`node_id`.
    assert_eq!(&*res.id.id.0, "42");
    assert_eq!(res.id.scope, Scope::This);
    assert_eq!(res.id.rev, None);
    assert_eq!(res.r#type, Kind("issue".into()));
    assert_eq!(res.storage_class, Some(StorageClass::Durable));
    // A closed-or-open issue is never a tombstone on this head.
    assert_eq!(res.retired, None);
    assert_eq!(res.created_at.as_ref().map(|t| t.0.to_string()).as_deref(), Some("2026-12-08T17:04:05Z"));
    // `id`/`node_id` ride inside the body.
    let body: serde_json::Value = serde_json::from_slice(&res.body.0).unwrap();
    assert_eq!(body["id"], json!(10000042));
    assert_eq!(body["node_id"], json!("I_node_42"));
    assert_eq!(body["number"], json!(42));
}

#[test]
fn a_pr_row_is_surfaced_with_a_pull_request_type() {
    let pr: serde_json::Value = serde_json::from_str(PR_ROW).unwrap();
    let res = resource_from_issue(&pr).unwrap();
    assert_eq!(&*res.id.id.0, "7");
    assert_eq!(res.r#type, Kind("pull_request".into()), "the pull_request member is the PR discriminator");
}

#[test]
fn next_cursor_from_a_link_header() {
    let link = r#"<https://api.github.com/repositories/1/issues?per_page=2&page=3>; rel="next", <https://api.github.com/repositories/1/issues?per_page=2&page=9>; rel="last""#;
    assert_eq!(next_page_cursor(link), Some(Cursor(Bytes::from_static(b"3"))));
    // The last page carries no rel="next".
    let last = r#"<https://api.github.com/repositories/1/issues?page=1>; rel="prev""#;
    assert_eq!(next_page_cursor(last), None);
}

// ---- fault mapping -----------------------------------------------------------------------------

#[test]
fn fault_code_table_golden() {
    let got: Vec<(u16, u16, &str)> = [401, 403, 404, 410, 422, 429, 451, 500, 503]
        .iter()
        .map(|s| {
            let (st, c) = fault_code(*s);
            (*s, st, c)
        })
        .collect();
    assert_eq!(
        got,
        vec![
            (401, 401, "unauthenticated"),
            (403, 403, "forbidden"),
            (404, 404, "resource-not-found"),
            (410, 410, "resource-erased"),
            (422, 422, "validation-failed"),
            (429, 429, "rate-limited"),
            (451, 400, "malformed-request"),
            (500, 503, "temporarily-unavailable"),
            (503, 503, "temporarily-unavailable"),
        ]
    );
}

#[test]
fn settle_call_success_empty_and_fault() {
    // An empty 2xx (lockIssue's 204 = the oracle's `unit`) is a success carrying JSON null.
    match settle_call(204, b"") {
        Outcome::Ok(CallValue::Reply(r)) => assert_eq!(&r.0 .0[..], b"null"),
        other => panic!("{other:?}"),
    }
    // A JSON 2xx carries the body verbatim.
    match settle_call(201, br#"{"id":1}"#) {
        Outcome::Ok(CallValue::Reply(r)) => assert_eq!(&r.0 .0[..], br#"{"id":1}"#),
        other => panic!("{other:?}"),
    }
    // A 403 rides as a fault with GitHub's message, the body verbatim under `github`.
    let body = gh_error("API rate limit exceeded");
    match settle_call(403, &body) {
        Outcome::Fault(BdpError::Upstream { status, code, title, extensions, .. }) => {
            assert_eq!((status, code), (403, "forbidden"));
            assert_eq!(title, "API rate limit exceeded");
            let back: serde_json::Value = serde_json::from_slice(&extensions.0).unwrap();
            assert_eq!(back, json!({ "github": serde_json::from_slice::<serde_json::Value>(&body).unwrap() }));
        }
        other => panic!("{other:?}"),
    }
}

// ---- reflection --------------------------------------------------------------------------------

#[test]
fn operation_decls_list_all_eight_with_the_github_authority() {
    let decls = operation_decls();
    assert_eq!(decls.len(), 8);
    for d in &decls {
        let auth = d.package_authority.as_ref().expect("every op names the github authority");
        assert_eq!(auth.scope, Scope::Web);
        assert_eq!(&*auth.id.0, GITHUB_AUTHORITY_URL);
        assert_eq!(auth.rev.as_ref().map(|r| r.0.to_string()).as_deref(), Some(GITHUB_AUTHORITY_REV));
        assert!(!d.member_name.contains('/'), "memberName is the bare operationId: {}", d.member_name);
    }
    let get = decls.iter().find(|d| d.member_name == "getIssue").unwrap();
    assert_eq!(get.safe, Some(true), "a GET is safe");
    // A path parameter is required; nothing else is stated.
    let num = get.parameters.iter().find(|p| p.name == "issue_number").unwrap();
    assert_eq!(num.required, Some(true));
    let create = decls.iter().find(|d| d.member_name == "createIssue").unwrap();
    assert_eq!(create.safe, None, "POST is not claimed safe");
    assert_eq!(create.parameters.iter().find(|p| p.name == "title").unwrap().required, None);
}

// ---- capabilities ------------------------------------------------------------------------------

#[test]
fn capabilities_offer_crud_and_call_without_guarded_writes() {
    let s = GithubScope::with_parts("octocat", "Hello-World", "http://127.0.0.1:9").unwrap();
    let caps = s.capabilities();
    let has = |f: fn(&PrimitiveCapabilities) -> bool| caps.iter().any(f);
    assert!(has(|c| matches!(c, PrimitiveCapabilities::Get(_))));
    assert!(has(|c| matches!(c, PrimitiveCapabilities::List(l) if l.max_limit == Some(100) && !l.selector)));
    assert!(has(|c| matches!(c, PrimitiveCapabilities::Create(cc) if cc.server_allocates_id && !cc.client_proposed_id)));
    assert!(has(|c| matches!(c, PrimitiveCapabilities::Patch(p) if !p.if_match && !p.precondition)));
    assert!(has(|c| matches!(c, PrimitiveCapabilities::Delete(d) if !d.if_match && !d.precondition)));
    assert!(has(|c| matches!(c, PrimitiveCapabilities::Call(_))));

    let sc = s.scope_capabilities();
    assert_eq!(sc.revision_model, RevisionModel::Unversioned);
    assert_eq!(sc.id_model, IdModel::Reusable);
    assert_eq!(sc.storage_classes, vec![StorageClass::Durable]);
    assert!(sc.aliases.is_none());
    assert!(!sc.body_form_spill);
}

// ---- pre-send primitive refusals (no network) --------------------------------------------------

#[tokio::test]
async fn create_refuses_a_proposed_id() {
    let s = GithubScope::with_parts("octocat", "Hello-World", "http://127.0.0.1:9").unwrap();
    let body = CreateBody {
        authority: None,
        r#type: Kind("issue".into()),
        body: RawJson(Bytes::from_static(br#"{"title":"x"}"#)),
        metadata: None,
    };
    let err = s.create(Some(RequestedId::Exact(Id("5".into()))), body).await.unwrap_err();
    assert!(matches!(err, BdpError::Unprocessable(_)), "GitHub mints the number: {err:?}");
}

#[tokio::test]
async fn guarded_writes_are_refused() {
    let s = GithubScope::with_parts("octocat", "Hello-World", "http://127.0.0.1:9").unwrap();
    let target = ResourceId::head(Scope::This, Id("42".into()));
    let guards = Guards::if_revision(Rev("etag".into()));
    assert!(matches!(
        s.patch(target.clone(), patch(json!([])), guards.clone()).await,
        Err(BdpError::InvalidParameter { .. })
    ));
    assert!(matches!(
        s.delete(target, guards).await,
        Err(BdpError::InvalidParameter { .. })
    ));
}

#[tokio::test]
async fn list_refuses_a_filter_and_a_from() {
    let s = GithubScope::with_parts("octocat", "Hello-World", "http://127.0.0.1:9").unwrap();
    let f = Filter(vec![ListCondition::Has { field: FieldPath(vec!["body".into()]) }]);
    assert!(matches!(
        s.list(&f, None, Page::default()).await,
        Err(BdpError::InvalidParameter { .. })
    ));
    let from = Page { from: Some(bdp_primitives::Ordinal(0)), ..Default::default() };
    assert!(matches!(
        s.list(&Filter::default(), None, from).await,
        Err(BdpError::InvalidParameter { .. })
    ));
}

// ---- round trips against a loopback stub (NOT api.github.com) -----------------------------------

#[derive(Debug, Default, Clone)]
struct Seen {
    head: String,
    body: Vec<u8>,
}

/// A one-shot HTTP/1.1 server on loopback: records the request, answers `status` with `body` and
/// the given extra response headers (each `"Name: value"`).
async fn stub(status: u16, headers: &'static [&'static str], body: &'static [u8]) -> (String, Arc<Mutex<Seen>>) {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    let seen = Arc::new(Mutex::new(Seen::default()));
    let s2 = seen.clone();
    tokio::spawn(async move {
        let (mut sock, _) = l.accept().await.unwrap();
        let mut buf = Vec::new();
        let mut tmp = [0u8; 4096];
        let head_end = loop {
            let n = sock.read(&mut tmp).await.unwrap();
            buf.extend_from_slice(&tmp[..n]);
            if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break i + 4;
            }
        };
        let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
        let len = head
            .lines()
            .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap()))
            .unwrap_or(0);
        while buf.len() < head_end + len {
            let n = sock.read(&mut tmp).await.unwrap();
            buf.extend_from_slice(&tmp[..n]);
        }
        *s2.lock().unwrap() = Seen { head, body: buf[head_end..head_end + len].to_vec() };
        let mut resp = format!("HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n", body.len());
        for h in headers {
            resp.push_str(h);
            resp.push_str("\r\n");
        }
        resp.push_str("\r\n");
        sock.write_all(resp.as_bytes()).await.unwrap();
        sock.write_all(body).await.unwrap();
    });
    (format!("http://{addr}"), seen)
}

fn scope_at(base: &str) -> GithubScope {
    GithubScope::with_parts("octocat", "Hello-World", base).unwrap()
}

#[tokio::test]
async fn get_sends_the_right_request_and_decodes_the_issue() {
    let (base, seen) = stub(200, &[], ISSUE_42.as_bytes()).await;
    let s = scope_at(&base);
    let res = s.get(&ResourceId::head(Scope::This, Id("42".into())), None).await.unwrap();
    assert_eq!(&*res.value.unwrap().id.id.0, "42");
    let seen = seen.lock().unwrap().clone();
    assert!(seen.head.starts_with("GET /repos/octocat/Hello-World/issues/42 HTTP/1.1\r\n"), "{}", seen.head);
    // The required GitHub headers go on every request.
    let lc = seen.head.to_ascii_lowercase();
    assert!(lc.contains("accept: application/vnd.github+json"), "{}", seen.head);
    assert!(lc.contains("x-github-api-version: 2022-11-28"), "{}", seen.head);
    assert!(lc.contains("user-agent: bdp-github"), "{}", seen.head);
    // No token given → no Authorization header.
    assert!(!lc.contains("authorization:"), "{}", seen.head);
}

#[tokio::test]
async fn get_404_is_an_upstream_fault() {
    let (base, _) = stub(404, &[], br#"{"message":"Not Found","documentation_url":"https://docs.github.com/rest"}"#).await;
    let s = scope_at(&base);
    match s.get(&ResourceId::head(Scope::This, Id("999".into())), None).await {
        Err(BdpError::Upstream { status: 404, code: "resource-not-found", title, extensions, .. }) => {
            assert_eq!(title, "Not Found");
            let v: serde_json::Value = serde_json::from_slice(&extensions.0).unwrap();
            assert_eq!(v["github"]["message"], "Not Found");
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn list_surfaces_a_pr_row_and_a_next_cursor() {
    let listing = format!("[{ISSUE_42},{PR_ROW}]");
    let body: &'static str = Box::leak(listing.into_boxed_str());
    let (base, seen) = stub(
        200,
        &[r#"Link: <https://api.github.com/repositories/1/issues?page=2>; rel="next""#],
        body.as_bytes(),
    )
    .await;
    let s = scope_at(&base);
    let page = Page { limit: Some(2), ..Default::default() };
    let res = s.list(&Filter::default(), None, page).await.unwrap();
    let items = res.value.unwrap();
    assert_eq!(items.len(), 2, "both the issue and the PR row are surfaced");
    assert_eq!(&*items[1].id.id.0, "7");
    assert_eq!(items[1].r#type, Kind("pull_request".into()));
    assert_eq!(res.protocol.cursor, Some(Cursor(Bytes::from_static(b"2"))));
    let seen = seen.lock().unwrap().clone();
    assert!(seen.head.starts_with("GET /repos/octocat/Hello-World/issues?per_page=2 HTTP/1.1\r\n"), "{}", seen.head);
}

#[tokio::test]
async fn create_posts_the_body_verbatim_and_returns_the_minted_number() {
    let (base, seen) = stub(201, &[], ISSUE_42.as_bytes()).await;
    let s = scope_at(&base);
    let body = CreateBody {
        authority: None,
        r#type: Kind("issue".into()),
        body: RawJson(Bytes::from_static(br#"{"title":"Spelling error in the README"}"#)),
        metadata: None,
    };
    let id = s.create(None, body).await.unwrap().value.unwrap();
    assert_eq!(&*id.id.0, "42", "the server-allocated id is the minted number");
    let seen = seen.lock().unwrap().clone();
    assert!(seen.head.starts_with("POST /repos/octocat/Hello-World/issues HTTP/1.1\r\n"), "{}", seen.head);
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&seen.body).unwrap(),
        json!({ "title": "Spelling error in the README" })
    );
}

#[tokio::test]
async fn delete_lowers_to_a_close() {
    let closed = ISSUE_42.replace("\"state\": \"open\"", "\"state\": \"closed\"");
    let body: &'static str = Box::leak(closed.into_boxed_str());
    let (base, seen) = stub(200, &[], body.as_bytes()).await;
    let s = scope_at(&base);
    let id = s.delete(ResourceId::head(Scope::This, Id("42".into())), Guards::default()).await.unwrap().value.unwrap();
    // Reversible, not a tombstone: the id is returned live.
    assert_eq!(&*id.id.0, "42");
    let seen = seen.lock().unwrap().clone();
    assert!(seen.head.starts_with("PATCH /repos/octocat/Hello-World/issues/42 HTTP/1.1\r\n"), "{}", seen.head);
    assert_eq!(serde_json::from_slice::<serde_json::Value>(&seen.body).unwrap(), json!({ "state": "closed" }));
}

#[tokio::test]
async fn patch_sends_the_lowered_body() {
    let (base, seen) = stub(200, &[], ISSUE_42.as_bytes()).await;
    let s = scope_at(&base);
    let p = patch(json!([{ "op": "replace", "path": "/body/state", "value": "closed" }, { "op": "replace", "path": "/body/title", "value": "Renamed" }]));
    s.patch(ResourceId::head(Scope::This, Id("42".into())), p, Guards::default()).await.unwrap();
    let seen = seen.lock().unwrap().clone();
    assert!(seen.head.starts_with("PATCH /repos/octocat/Hello-World/issues/42 HTTP/1.1\r\n"), "{}", seen.head);
    assert_eq!(serde_json::from_slice::<serde_json::Value>(&seen.body).unwrap(), json!({ "state": "closed", "title": "Renamed" }));
}

#[tokio::test]
async fn call_create_comment_round_trip() {
    let (base, seen) = stub(201, &[], br#"{"id":1,"body":"thanks!","node_id":"C_1"}"#).await;
    let s = scope_at(&base);
    let req = Request(RawJson(Bytes::from(serde_json::to_vec(&json!({
        "arguments": [ { "name": "issue_number", "value": 42 }, { "name": "body", "value": "thanks!" } ]
    })).unwrap())));
    let out = s.call(&ResourceId::head(Scope::This, Id("github/createComment".into())), req).await.unwrap();
    assert!(matches!(out.value.unwrap().outcome, Outcome::Ok(CallValue::Reply(_))));
    let seen = seen.lock().unwrap().clone();
    assert!(seen.head.starts_with("POST /repos/octocat/Hello-World/issues/42/comments HTTP/1.1\r\n"), "{}", seen.head);
}

#[tokio::test]
async fn call_unknown_operation_is_pre_dispatch_404() {
    let s = scope_at("http://127.0.0.1:9");
    for path in ["github/getIssue", "github/nope", "createComment"] {
        let req = Request(RawJson(Bytes::from_static(b"{\"arguments\":[]}")));
        assert!(
            matches!(s.call(&ResourceId::head(Scope::This, Id(path.into())), req).await, Err(BdpError::NotFound(_))),
            "{path}"
        );
    }
}

#[test]
fn historical_fixture_only_accepts_numeric_loopback_ports() {
    for base in ["https://example.invalid", "http://127.0.0.1:80@example.invalid", "http://127.0.0.1:80/path"] {
        assert!(GithubScope::with_parts("owner", "repo", base).is_err());
    }
}
