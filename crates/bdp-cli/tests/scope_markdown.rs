//! Verify ordinary saved-target scope in fresh processes on both mounts.
use bdp_protocol::http::{HttpResponse, read_request, write_response};
use std::{
    process::Command,
    sync::{Arc, Mutex},
};

const V: &str = "0.2.3-rc.8.1.3";
const CAPS: &str = r#"{"scope":{"revisionModel":"unversioned","idModel":"reusable","storageClasses":["durable"],"provenance":false},"intrinsics":{"list":{},"show":{},"operations":{},"types":{}}}"#;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn scope_sources_or_one_problem() {
    let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = server.local_addr().unwrap();
    let state = Arc::new(Mutex::new((
        Vec::<(u16, &'static str, String)>::new(),
        Vec::new(),
    )));
    let watch = state.clone();
    let task = tokio::spawn(async move {
        loop {
            let (mut stream, _) = server.accept().await.unwrap();
            let req = read_request(&mut stream).await.unwrap();
            let (status, media, body) = {
                let mut lock = watch.lock().unwrap();
                let idx = lock.1.len();
                lock.1.push((req.raw_path, req.headers));
                lock.0[idx].clone()
            };
            let mut res = HttpResponse::json(status, body.into_bytes()).header("BDP-Version", V);
            res.headers
                .retain(|(k, _)| !k.eq_ignore_ascii_case("content-type"));
            write_response(&mut stream, &res.header("Content-Type", media))
                .await
                .unwrap();
        }
    });
    let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
    for mount in ["/", "/v-bdp/"] {
        let base = format!("http://{addr}{mount}");
        let root = format!(r#"{{"version":"{V}"}}"#);
        let bootstrap = vec![
            (200, "application/json", root.clone()),
            (200, "application/json", CAPS.to_owned()),
        ];
        let run = |args: &[&str], extra: Vec<(u16, &'static str, String)>, exit, expected: &str| {
            let mut replies = bootstrap.clone();
            replies.extend(extra);
            state.lock().unwrap().0 = replies.clone();
            let out = Command::new(env!("CARGO_BIN_EXE_bdp"))
                .env("BDP_HOME", &dir)
                .env_remove("BDP_REMOTE")
                .args(args)
                .output()
                .unwrap();
            let trace = std::mem::take(&mut state.lock().unwrap().1);
            assert_eq!(out.status.code(), Some(exit), "{args:?} {out:?}");
            assert_eq!(trace.len(), replies.len(), "{args:?} {trace:?}");
            for (i, (path, headers)) in trace.iter().enumerate() {
                assert_eq!(
                    path,
                    &format!("{mount}{}", if i % 2 == 0 { "" } else { "-/capabilities" })
                );
                let values = |key: &str| {
                    headers
                        .iter()
                        .filter(|(k, _)| k.eq_ignore_ascii_case(key))
                        .map(|(_, v)| v.as_str())
                        .collect::<Vec<_>>()
                };
                assert_eq!(values("bdp-version"), [V]);
                assert_eq!(
                    values("accept"),
                    [if i < 2 {
                        "application/json"
                    } else {
                        "text/markdown"
                    }]
                );
                assert_eq!(
                    values("bdp-request-metadata"),
                    if i >= 2 && args.contains(&"--request-metadata") {
                        vec![r#"{"n":false}"#]
                    } else {
                        vec![]
                    }
                );
            }
            if args[0] != "connect" {
                assert_eq!(out.stdout, expected.as_bytes(), "{args:?}");
            }
        };
        run(&["connect", &base], vec![], 0, "");
        let pair = format!("{{\"service\":{root},\"capabilities\":{CAPS}}}\n");
        run(&["scope"], vec![], 0, &pair);
        run(&["scope", "--output-format", "json"], vec![], 0, &pair);
        let caps = format!("---\n{CAPS}\n---\n# Capabilities");
        let md = |s: &str| (200, "text/markdown", s.to_owned());
        let plain = format!("---\n{root}\n---\n");
        let marked = format!("---\nversion: {V}\n$bdp: {{bodyProperty: about}}\n---\n");
        for (verb, expected) in [("service", &plain), ("capabilities", &caps)] {
            run(
                &[verb, "--output-format", "markdown"],
                vec![md(&plain), md(&caps)],
                0,
                expected,
            );
        }
        for first in [
            plain.clone(),
            marked.clone(),
            format!("{marked}no LF"),
            format!("{marked}text\r\n---\nmore\n"),
        ] {
            for args in [
                &["scope", "--output-format", "markdown"][..],
                &[
                    "--output-format",
                    "markdown",
                    "scope",
                    "--request-metadata",
                    r#"{"n":false}"#,
                ],
            ] {
                run(
                    args,
                    vec![md(&first), md(&caps)],
                    0,
                    &format!("{first}{caps}"),
                );
            }
        }
        for (status, code) in [(403, "forbidden"), (406, "not-acceptable")] {
            let problem = format!(
                r#"{{"status":{status},"code":"{code}","type":"tag:bdp.dev,2026:problem/{code}","title":"No","retry":"never","detail":"kept"}}"#
            );
            run(
                &["scope", "--output-format", "markdown"],
                vec![
                    md(&plain),
                    (status, "application/problem+json", problem.clone()),
                ],
                4,
                &format!("{problem}\n"),
            );
        }
        for bad in [
            format!("{plain}stray"),
            marked.replace("about", "other"),
            marked.replace("version:", "about: already\nversion:"),
        ] {
            run(
                &["scope", "--output-format", "markdown"],
                vec![md(&bad)],
                5,
                "",
            );
        }
        run(
            &["scope", "--output-format", "markdown"],
            vec![md(&plain), md("---\n{}\n---\n")],
            5,
            "",
        );
    }
    task.abort();
    std::fs::remove_dir_all(dir).unwrap();
}
