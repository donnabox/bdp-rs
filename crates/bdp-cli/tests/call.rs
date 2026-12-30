//! `bdp call` end to end, as a PROCESS: an HTTP server over a scope that implements `call`, then
//! `bdp connect <url>`, then `bdp call <op> --arg …` — the v0 bridge's S5/S6 acceptance
//! (docs/bridge/02 and 03), against the test-only `EchoScope` so the round trip needs no bd.
//!
//! The server is `bdp_protocol::Server` in-process — the same type and `serve` loop `bdp serve`
//! runs, minus the CLI's backend selection, which has no arm for a test-only scope. Everything on
//! the client side is the real binary: its remembered connection, its discovery handshake, its
//! `Request` builder, its outcome rendering and its exit codes.

use std::path::PathBuf;
use std::process::{Command, Output};

use bdp_inmem::InMemScope;
use bdp_primitives::BdpScope;
use bdp_protocol::testing::EchoScope;
use bdp_protocol::Server;
use serde_json::{json, Value};

/// Stand `scope` behind an HTTP server on a background runtime; returns its base URL. The thread
/// lives until the test process exits, which is the lifetime a test server needs.
fn serve<S: BdpScope + Send + 'static>(scope: S) -> String {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async move {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            tx.send(format!("http://{}", listener.local_addr().unwrap())).unwrap();
            let _ = Server::new(scope).serve(listener).await;
        });
    });
    rx.recv().unwrap()
}

fn home(name: &str) -> PathBuf {
    let mut p = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    p.push(format!("bdp-call-home-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).unwrap();
    p
}

/// `bdp` with NO `--remote`: the target is whatever `bdp connect` remembered in this `BDP_HOME`.
fn bdp(home: &PathBuf, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_bdp")).arg("--output-format=json")
        .env("BDP_HOME", home)
        .env_remove("BDP_REMOTE")
        .args(args)
        .output()
        .expect("running bdp")
}

fn connected(name: &str, url: &str) -> PathBuf {
    let h = home(name);
    let o = bdp(&h, &["connect", url]);
    assert!(o.status.success(), "connect {url}: {}", String::from_utf8_lossy(&o.stderr));
    h
}

fn stdout_json(o: &Output) -> Value {
    serde_json::from_slice(&o.stdout).unwrap_or_else(|e| {
        panic!("stdout is not JSON ({e}): {:?} / stderr {:?}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr))
    })
}

#[test]
fn bdp_call_round_trips_through_serve_and_connect() {
    let h = connected("echo", &serve(EchoScope));

    // success → exit 0; the scope received the Request the CLI built. The output is Core's `Reply`
    // envelope (gastownhall/bdp#678): `outcome.kind` = `success`, the value under `value` (NOT the
    // old `reply`), with the correlation the trait now round-trips (gastownhall/bdp#682).
    let o = bdp(&h, &["call", "echo/x", "--arg-json", "a=1", "--idempotency-key", "k-1"]);
    assert_eq!(o.status.code(), Some(0), "stderr: {}", String::from_utf8_lossy(&o.stderr));
    let v = stdout_json(&o);
    assert_eq!(v["outcome"]["kind"], "success", "{v}");
    assert!(v["callId"].is_string(), "the Reply carries a callId: {v}");
    assert!(v["cause"].is_string(), "the Reply carries a cause: {v}");
    assert_eq!(v["outcome"]["value"]["operation"], "echo/x");
    assert_eq!(v["outcome"]["value"]["request"]["arguments"], json!({"a":1 }));
    assert_eq!(v["outcome"]["value"]["request"]["idempotencyKey"], "k-1");

    // #677: `--arg` is text however it looks; `--arg-json` is the value it spells.
    let o = bdp(&h, &["call", "echo/x", "--arg", "title=true", "--arg", "n=1", "--arg-json", "dry=true"]);
    assert_eq!(o.status.code(), Some(0), "stderr: {}", String::from_utf8_lossy(&o.stderr));
    let v = stdout_json(&o);
    assert_eq!(
        v["outcome"]["value"]["request"]["arguments"],
        json!({"title":"true","n":"1","dry":true}),
        "{v}"
    );

    // A value that is not JSON is refused before anything is sent.
    let o = bdp(&h, &["call", "echo/x", "--arg-json", "n=one"]);
    assert_ne!(o.status.code(), Some(0));
    assert!(o.stdout.is_empty());
    assert!(String::from_utf8_lossy(&o.stderr).contains("is not JSON"), "{}", String::from_utf8_lossy(&o.stderr));

    // failure → the declared error printed under `error` (not the old `refusal`), exit 4.
    let o = bdp(&h, &["call", "fail/x"]);
    assert_eq!(o.status.code(), Some(4), "stderr: {}", String::from_utf8_lossy(&o.stderr));
    let v = stdout_json(&o);
    assert_eq!(v["outcome"]["kind"], "failure", "{v}");
    assert_eq!(v["outcome"]["error"]["code"], "echo-refused");

    // fault → `kind: fault` and the Problem on stderr, exit 4 (its status is 404).
    let o = bdp(&h, &["call", "fault/x"]);
    let err = String::from_utf8_lossy(&o.stderr);
    assert_eq!(o.status.code(), Some(4), "stderr: {err}");
    // The first stderr line is the outcome, Problem and all; `v0` has crossed serve → RemoteScope →
    // the CLI's own output, which is where a script (or the bd client's tests) reads it.
    let line: Value = serde_json::from_str(err.lines().next().unwrap_or_default())
        .unwrap_or_else(|e| panic!("first stderr line is the fault JSON ({e}): {err}"));
    assert_eq!(line["kind"], "fault", "stderr: {err}");
    assert_eq!(line["problem"]["code"], "resource-not-found", "stderr: {err}");
    assert_eq!(line["problem"]["v0"], json!({ "code": "not_found", "status": 404 }), "stderr: {err}");
    assert!(err.contains("404 resource-not-found"), "stderr: {err}");

    // pre-dispatch bare Problem (no such operation) → exit 4, and NO outcome printed.
    let o = bdp(&h, &["call", "nope/x"]);
    assert_eq!(o.status.code(), Some(4), "stderr: {}", String::from_utf8_lossy(&o.stderr));
    assert!(o.stdout.is_empty(), "a bare Problem prints no outcome");
    assert!(!String::from_utf8_lossy(&o.stderr).contains("kind"), "and claims no arm");
}

#[test]
fn bdp_call_against_a_scope_without_the_op_faults_not_found_exit_4() {
    // The binding advertises `call` for EVERY scope — it answers `/sys/packages/stdlib/reflect` everywhere
    // (gastownhall/bdp#687) — so a scope that has no `echo/x` is not "call not offered" (the old
    // 501 → exit 3 path, which required an UNadvertised primitive). The operation simply resolves
    // to nothing: a pre-dispatch bare Problem, 404 `resource-not-found` (core.lumen call-dispatch),
    // which §10 maps to exit 4 — identical to the `nope/x` case above.
    let h = connected("inmem", &serve(InMemScope::new("t")));
    let o = bdp(&h, &["call", "echo/x", "--arg", "a=1"]);
    assert_eq!(o.status.code(), Some(4), "stderr: {}", String::from_utf8_lossy(&o.stderr));
    assert!(o.stdout.is_empty(), "a bare Problem prints no outcome");
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(!err.contains("kind"), "a bare Problem claims no arm: {err}");
    assert!(err.contains("404 resource-not-found"), "stderr: {err}");
}

/// `bdp call sys/packages/stdlib/reflect --arg memberType=operation` — the binding's reflect (gastownhall/bdp#653
/// shape; liberties on #687), through the real binary: just reflect over inmem, and reflect plus
/// every callable v0 operation over a v0 scope (whose bd is never contacted).
#[test]
fn bdp_call_reflect_lists_operations_for_any_scope() {
    let names = |o: &Output| -> Vec<String> {
        assert_eq!(o.status.code(), Some(0), "stderr: {}", String::from_utf8_lossy(&o.stderr));
        let v = stdout_json(o);
        assert_eq!(v["outcome"]["kind"], "success", "{v}");
        v["outcome"]["value"].as_array().unwrap().iter().map(|i| i["body"]["memberName"].as_str().unwrap().to_string()).collect()
    };
    let args = ["call", "sys/packages/stdlib/reflect", "--arg", "memberType=operation"];

    let h = connected("reflect-inmem", &serve(InMemScope::new("t")));
    // reflect, then the stdlib operations the binding answers for every scope (bdp_protocol::stdlib).
    let mut want = vec!["reflect".to_string()];
    want.extend(bdp_protocol::stdlib::members().into_iter().map(|m| m.member_name));
    assert_eq!(want.len(), 1 + bdp_protocol::stdlib::SERVED.len());
    assert_eq!(names(&bdp(&h, &args)), want);

    let h = connected("reflect-v0", &serve(bdp_v0::V0Scope::new("http://127.0.0.1:9").unwrap()));
    let got = names(&bdp(&h, &args));
    assert_eq!(got[0], "reflect");
    assert_eq!(got.len(), 46, "reflect + 45 callable v0 operations: {got:?}");
    assert!(got.iter().any(|i| i == "getIssue"), "memberName is the bare operationId: {got:?}");
    assert!(!got.iter().any(|i| i.starts_with("v0/") || i.starts_with("sys/")), "no call-address prefix in memberName: {got:?}");
    assert!(!got.iter().any(|i| i.starts_with("stdlib/")), "call-only bridge: {got:?}");

    // `--arg authority=<url>` arrives as a string and filters to bd's v0 members.
    let auth = format!("authority={}", bdp_v0::V0_AUTHORITY_URL);
    assert_eq!(names(&bdp(&h, &["call", "sys/packages/stdlib/reflect", "--arg", &auth])).len(), 45);
    // `type` has no members here: an empty list, not an error.
    assert!(names(&bdp(&h, &["call", "sys/packages/stdlib/reflect", "--arg", "memberType=type"])).is_empty());

    // A bad memberType is a pre-dispatch 400: no outcome printed.
    let o = bdp(&h, &["call", "sys/packages/stdlib/reflect", "--arg", "memberType=bogus"]);
    assert_ne!(o.status.code(), Some(0));
    assert!(o.stdout.is_empty(), "a bare Problem prints no outcome");
    assert!(String::from_utf8_lossy(&o.stderr).contains("invalid-parameter"), "{}", String::from_utf8_lossy(&o.stderr));
}

#[test]
fn changes_accepts_an_exclusive_ordinal_and_refuses_zero_limits() {
    let h = connected("changes", &serve(InMemScope::new("t")));
    let out = bdp(&h, &["changes", "--after", "0", "--limit", "2"]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(!bdp(&h, &["changes", "--limit", "0"]).status.success());
    for op in ["pull", "push"] {
        assert!(!bdp(&h, &[op]).status.success());
    }
}

#[test]
fn legacy_array_is_opt_in_and_an_error_never_retries() {
    use std::io::{BufRead, BufReader, Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v-bdp", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        let mut requests = Vec::new();
        for _ in 0..6 {
            let (mut stream, _) = listener.accept().unwrap();
            let mut input = BufReader::new(&stream);
            let mut line = String::new();
            input.read_line(&mut line).unwrap();
            let post = line.starts_with("POST /v-bdp/sys/packages/asbuilt/createIssue/-/call ");
            let root=line.starts_with("GET /v-bdp/ ");
            assert!(post || root || line.starts_with("GET /v-bdp/sys/capabilities "));
            let mut len = 0;
            loop {
                line.clear();
                assert!(input.read_line(&mut line).unwrap() > 0);
                if line == "\r\n" {
                    break;
                }
                if let Some(v) = line.to_lowercase().strip_prefix("content-length:") {
                    len = v.trim().parse().unwrap();
                }
            }
            let (status, body) = if root {
                ("200 OK",json!({"version":"0.2.3","links":{"serviceMeta":format!("http://{}/v-bdp/sys/capabilities",listener.local_addr().unwrap())}}))
            } else if post {
                let mut body = vec![0; len];
                input.read_exact(&mut body).unwrap();
                requests.push(serde_json::from_slice::<Value>(&body).unwrap());
                (
                    "400 Bad Request",
                    json!({"type":"about:blank","retry":"never","title":"Bad Request","status":400,"code":"malformed-request","detail":"refused"}),
                )
            } else {
                (
                    "200 OK",
                    json!({"id":{"id":"sys/capabilities"},"type":"capabilities","body":{"core":{"call":{}},"scope":{"revisionModel":"unversioned","idModel":"reusable","storageClasses":[]}}}),
                )
            };
            write!(stream,"HTTP/1.1 {status}\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",body.to_string().len()).unwrap();
        }
        requests
    });
    let h = home("legacy-array");
    for legacy in [false, true] {
        let mut args = vec![
            "--remote",
            &url,
            "call",
            "sys/packages/asbuilt/createIssue",
            "--arg",
            "title=from-Rust",
            "--arg-json",
            "priority=2",
            "--idempotency-key",
            "once",
        ];
        if legacy {
            args.push("--legacy-array");
        }
        let o = bdp(&h, &args);
        assert_eq!(
            o.status.code(),
            Some(4),
            "{}",
            String::from_utf8_lossy(&o.stderr)
        );
    }
    let requests = server.join().unwrap();
    assert_eq!(requests.len(), 2);
    assert_eq!(
        requests[0]["arguments"],
        json!({"title":"from-Rust","priority":2})
    );
    assert_eq!(
        requests[1]["arguments"],
        json!([{"name":"priority","value":2},{"name":"title","value":"from-Rust"}])
    );
    assert_eq!(requests[1]["idempotencyKey"], "once");
}
