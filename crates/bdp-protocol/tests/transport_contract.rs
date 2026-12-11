//! THE TRANSPORT CONTRACT — (method, raw path, headers, body) → (status, problem code).
//!
//! Written BEFORE the HTTP framing was swapped off the hand-rolled parser, and that order is the
//! whole point: a characterization suite written after the swap tests the new transport against
//! itself. Every expectation here was OBSERVED from the hand-rolled server and frozen, not derived
//! from what the spec ought to say — where the two disagree that is a finding, and it is recorded
//! beside the row rather than quietly fixed.
//!
//! WHAT THIS IS GUARDING. `Server::handle(HttpRequest) -> HttpResponse` is the whole protocol; the
//! transport only turns bytes into `HttpRequest` and back. So a framework swap must not change one
//! row below. The rows that matter most are the PATH ones, because a framework router is exactly
//! the component that decides to normalize a path, collapse a `//`, strip a trailing `/`, or
//! percent-DECODE a segment before anyone sees it — and `HttpRequest::raw_path` exists precisely
//! because the action fence `/-/` is matched PRE-decode (core.lumen D.1). If routing ever ran on a
//! decoded path, a `%2D` segment could forge the fence. There are rows for that below.
//!
//! The client here is `crate::http::send` — the hand-rolled raw sender, which after the client
//! moved to `reqwest` has no production callers left and now earns its keep as a TEST instrument.
//! It is deliberately dumber than the thing under test: it writes the request line verbatim, so a
//! target like `/%2D/list` reaches the server as those bytes. A smart client would normalize the
//! very cases this file exists to pin.

use bdp_inmem::InMemScope;
use bdp_protocol::http::{send, Outgoing};
use bdp_protocol::Server;

struct Probe {
    method: &'static str,
    target: &'static str,
    ct: Option<&'static str>,
    body: &'static str,
    /// What the hand-rolled transport did, observed and frozen.
    want_status: u16,
    /// The `code` of a Problem body, when the response carries one.
    want_code: Option<&'static str>,
    /// Why this row is here — what a framework could break.
    note: &'static str,
}

const fn p(
    method: &'static str,
    target: &'static str,
    want_status: u16,
    want_code: Option<&'static str>,
    note: &'static str,
) -> Probe {
    Probe { method, target, ct: None, body: "", want_status, want_code, note }
}

const fn pb(
    method: &'static str,
    target: &'static str,
    ct: Option<&'static str>,
    body: &'static str,
    want_status: u16,
    want_code: Option<&'static str>,
    note: &'static str,
) -> Probe {
    Probe { method, target, ct, body, want_status, want_code, note }
}

/// `PROBE_ID` is created by the test before the matrix runs, so the `{id}` rows address a real
/// resource rather than conflating "route is wrong" with "resource is absent".
const PROBE_ID: &str = "contract-1";

fn matrix() -> Vec<Probe> {
    vec![
        // ---- the mandatory floor, and ids that contain slashes ----
        p("GET", "/", 200, None, "ServiceDescriptor at the scope base"),
        p("GET", "/sys/capabilities", 200, None, "an id with a SLASH in it, served as a `get`"),
        p("GET", "/-/enumerate", 200, None, "the enumerate action behind the fence"),
        p("GET", "/-/export", 200, None, "export behind the fence"),
        p("GET", "/contract-1", 200, None, "a plain id"),
        p("GET", "/contract-1/-/revisions", 200, None, "a resource action behind the fence"),

        // ---- FENCE FORGERY: the reason `raw_path` exists ----
        p("GET", "/%2D/list", 404, Some("resource-not-found"),
          "`%2D` is `-` DECODED; if routing ran on the decoded path this would become `/-/enumerate` \
           and a caller could reach an action through an id segment"),
        p("GET", "/%2D%2Flist", 404, Some("resource-not-found"),
          "`%2D%2F` is `-/`; same forgery one character further"),
        p("GET", "/x%2Fy", 404, Some("resource-not-found"),
          "an ENCODED slash inside an id: must stay one segment, not become `x/y`"),

        // ---- path shapes a router normalizes ----
        p("GET", "/-/enumerate/", 404, Some("resource-not-found"),
          "TRAILING SLASH is a different path; a framework that strips it would make this 200"),
        p("GET", "//-/enumerate", 200, None,
          "DOUBLE SLASH is ALREADY accepted as the list action — I guessed 404 and the probe said \
           200, which is why this file was written before the swap and not after. Frozen as \
           observed; a framework that does NOT collapse the empty segment would turn this into a \
           404 and that would be a silent behaviour change"),
        p("GET", "/-/LIST", 404, Some("resource-not-found"), "actions are case-sensitive"),
        p("GET", "/-/nope", 404, Some("resource-not-found"), "an unknown scope action"),
        p("GET", "/contract-1/-/nope", 404, Some("resource-not-found"), "an unknown resource action"),
        p("GET", "/nope", 404, Some("resource-not-found"), "an absent id"),

        // ---- method semantics ----
        // WRONG METHOD ANSWERS 404, NOT 405, on all three. I expected 405 and was wrong.
        //
        // Frozen as observed rather than "corrected", because a transport swap is the wrong change
        // to smuggle a status fix into — and because 404 may well be right: `405` is declared by
        // only TWO of the thirteen operations (`pull` and `push`, the channel ops) in the generated
        // OpenAPI. An operation answering a status its own declaration does not list is the defect
        // this binding has already fixed twice. Whether a known path with an unusable method should
        // answer 405 anyway is a spec question, not a transport one.
        p("DELETE", "/-/enumerate", 404, Some("resource-not-found"), "wrong method on a read action"),
        p("PUT", "/-/create", 404, Some("resource-not-found"), "wrong method on a write action"),
        p("POST", "/sys/capabilities", 404, Some("resource-not-found"), "discovery is read-only"),

        // ---- bodies and content types ----
        // 400, NOT 415 — and this one turns out to be CONFORMANT, which my guess was not.
        // `create` declares `[400, 409]` in the generated OpenAPI and no 415; `patch` is the
        // operation that declares 415. So answering 415 here would be the defect.
        pb("POST", "/-/create", Some("text/plain"), "{}", 400, Some("malformed-request"),
           "a non-JSON create body faults 400, the status `create` actually declares"),
        pb("POST", "/-/create", Some("application/json"), "{not json", 400, Some("malformed-request"),
           "malformed JSON is a 400, not a 500"),

        // ---- floor controls: malformed values MUST fault (core.lumen:643) ----
        p("GET", "/-/enumerate?limit=abc", 400, Some("invalid-parameter"), "a malformed limit faults"),
        p("GET", "/-/enumerate?after=not%20base64%21", 400, Some("invalid-parameter"),
          "a malformed cursor faults — it used to decode silently and answer 200 from a DIFFERENT \
           position, which `base64`'s strict decoder closed"),
        p("GET", "/-/enumerate?limit=1", 200, None, "a well-formed limit still works"),

        // ---- RESERVED-ROOT WRITES: these rows are NEW BEHAVIOUR, not frozen observation ----
        //
        // Every row above was observed from the hand-rolled transport and frozen. These are the
        // opposite and the distinction matters: the first row below ANSWERED 200 until the guard
        // landed, and is asserted at 400 because it was ruled so (2026-12-01, closing
        // gastownhall/bdp#504's open direction): "creating new beads/resources directly under sys
        // should fail… the default behavior should be to reject attempts to create under /sys",
        // with the carve-out that an intrinsic MAY define writes on its own or subordinate ids.
        //
        // Why it mattered: core.lumen#Alias makes `get sys/aliases/{name}` the is-an-alias test
        // ("present ⇒ it is an alias"). On a scope advertising no `aliases`, the old 200 stored a
        // resource with `type: "alias"` and a `target` that NOTHING resolved — `GET /x` was 404 —
        // so core's own check returned a false positive for an inert binding any caller could mint.
        pb("PUT", "/sys/aliases/x", Some("application/json"),
           r#"{"type":"alias","body":{"target":{"id":"contract-1"}}}"#,
           400, Some("invalid-parameter"),
           "THE REPORTED DEFECT: this answered 200 and stored a perfect-looking alias binding on a \
            scope with no overlay behind it"),
        pb("PUT", "/sys/anything", Some("application/json"), r#"{"type":"issue","body":{}}"#,
           400, Some("invalid-parameter"),
           "not alias-specific — the reserved root is what is guarded"),
        // 404, NOT my guard's 400 — observed, and I had it wrong. `/bdp/*` is FIXED ROUTING
        // (static artifacts only), so it answers before any write handler is entered and the
        // guard's `bdp` arm never runs. Frozen as observed. The arm stays as defence in depth
        // against a routing change, and is labelled at its definition as currently unreachable so
        // nobody reads it as covered.
        pb("PUT", "/bdp/x", Some("application/json"), r#"{"type":"issue","body":{}}"#,
           404, Some("resource-not-found"),
           "`bdp` is reached by fixed routing, which 404s before the reserved-root guard runs"),
        pb("POST", "/-/create", Some("application/json"),
           r#"{"type":"issue","body":{},"requestedId":{"kind":"exact","value":"sys/foo"}}"#,
           400, Some("invalid-parameter"),
           "an EXACT proposal under the reserved root, refused where the proposal is still visible"),
        pb("POST", "/-/create", Some("application/json"),
           r#"{"type":"issue","body":{},"requestedId":{"kind":"prefix","value":"sys/bar"}}"#,
           400, Some("invalid-parameter"),
           "the PREFIX arm MINTS A LEAF beneath the value, so it lands under the reserved root \
            just as surely as an exact proposal — guarding only `exact` would leave the hole open"),
        pb("PATCH", "/sys/changes", Some("application/json-patch+json"),
           r#"[{"op":"add","path":"/body/t","value":1}]"#,
           400, Some("invalid-parameter"),
           "refused by the guard, not by the media type — the json-patch content type is the \
            correct one here, so a 415 would mean the guard never ran"),

        // The rows that must stay GREEN are as much the point as the refusals: a guard that broke
        // discovery or ordinary writes would trade one defect for a worse one.
        p("GET", "/sys/changes", 200, None, "a READ under the reserved root is untouched"),
        pb("PUT", "/system/x", Some("application/json"), r#"{"type":"issue","body":{}}"#,
           200, None,
           "SEGMENT-BOUNDED, not a naive string prefix: `system/x` merely starts with the letters \
            of a reserved segment and is an ordinary id. A prefix test that false-matched it would \
            refuse perfectly legal ids"),
    ]
}

async fn run(host: &str, pr: &Probe) -> (u16, Option<String>) {
    let mut headers = Vec::new();
    if let Some(ct) = pr.ct {
        headers.push(("content-type".to_string(), ct.to_string()));
    }
    let resp = send(Outgoing {
        method: pr.method,
        host,
        target: pr.target,
        headers,
        body: pr.body.as_bytes().to_vec(),
    })
    .await
    .expect("the raw test client reaches the server");
    let code = serde_json::from_slice::<serde_json::Value>(&resp.body)
        .ok()
        .and_then(|v| v.get("code").and_then(|c| c.as_str()).map(str::to_string));
    (resp.status, code)
}

#[tokio::test]
async fn the_transport_contract_is_unchanged() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let server = Server::new(InMemScope::new("contract"));
    let mut done = false;
    tokio::select! {
        r = server.serve(listener) => { let _ = r; }
        () = async {
            // Seed, so the `{id}` rows separate "route wrong" from "resource absent".
            let body = format!(
                r#"{{"requestedId":{{"kind":"exact","value":"{PROBE_ID}"}},"type":"issue/task","body":{{"n":1}}}}"#
            );
            let seed = send(Outgoing {
                method: "POST",
                host: &addr,
                target: "/-/create",
                headers: vec![("content-type".to_string(), "application/json".to_string())],
                body: body.into_bytes(),
            })
            .await
            .expect("seed transport");
            assert_eq!(seed.status, 201, "seed failed: {}", String::from_utf8_lossy(&seed.body));

            let mut drift: Vec<String> = Vec::new();
            for pr in matrix() {
                let (status, code) = run(&addr, &pr).await;
                if status != pr.want_status || code.as_deref() != pr.want_code {
                    drift.push(format!(
                        "  {} {}\n      want {} {:?}\n      got  {} {:?}\n      why this row: {}",
                        pr.method, pr.target, pr.want_status, pr.want_code, status, code, pr.note
                    ));
                }
            }
            assert!(
                drift.is_empty(),
                "the transport contract MOVED on {} row(s). Each is either a regression in the \
                 transport or a deliberate change that has to be re-frozen here on purpose:\n{}",
                drift.len(),
                drift.join("\n")
            );
            done = true;
        } => {}
    }
    assert!(done, "the server loop ended before the probes finished");
}
