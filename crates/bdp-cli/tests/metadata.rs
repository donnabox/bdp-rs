//! Fresh ordinary processes. Keep requested reads distinct from bootstrap.
use bdp_protocol::http::{HttpResponse, read_request, write_response};
use serde_json::{Value, json};
use std::{
    process::Command,
    sync::{Arc, Mutex},
};
const V: &str = "0.2.3-rc.8.1.3";
const BAG: &str = r#"{"label":"π😀","n":900719925474099312345,"extra":[false,null,0]}"#;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn discovery_metadata() {
    let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = server.local_addr().unwrap();
    let state = Arc::new(Mutex::new(("normal", Vec::new())));
    let watch = state.clone();
    let task = tokio::spawn(async move {
        loop {
            let (mut stream, _) = server.accept().await.unwrap();
            let req = read_request(&mut stream).await.unwrap();
            let path = req.raw_path.clone();
            let (mode, i) = {
                let mut lock = watch.lock().unwrap();
                let i = lock.1.len();
                lock.1.push((path.clone(), req.headers));
                (lock.0, i)
            };
            let mut status = 200;
            let doc = if path.ends_with('/') {
                json!({"version":V,"about":if i==0{"bootstrap"}else{"requested"},
                   "scope":if mode=="changed" && i==2 {"urn:changed"} else {"urn:original"}})
            } else if path.ends_with("/-/capabilities") {
                let mut caps = json!({"scope":{"revisionModel":"unversioned","idModel":"reusable","storageClasses":["durable"],"provenance":false},"intrinsics":{"list":{},"show":{},"operations":{},"types":{}}});
                if mode != "normal" {
                    caps["requestMetadata"] = json!([{"name":"label","type":{"kind":"scalar","of":"string"},"required":true},{"name":"defaulted","type":{"kind":"scalar","of":"bool"},"default":false}]);
                    caps["replyMetadata"] = json!([{"name":"trace","type":{"kind":"scalar","of":"integer"},"required":true}]);
                    if mode.starts_with("hints") {
                        caps["requestMetadata"] = json!([
                            {"name":"attribution","about":"Visible writer","type":{"kind":"scalar","of":"string"},"metadata":{"extern.cli":{"flag":"requested-by"}}},
                            {"name":"detail","type":{"kind":"scalar","of":"bool"},"default":true,"metadata":{"extern.cli":{"flag":"trace"}}},
                            {"name":"collision","type":{"kind":"scalar","of":"string"},"metadata":{"extern.cli":{"flag":"output-format"}}},
                            {"name":"budget","type":{"kind":"scalar","of":"integer"},"default":10,"metadata":{"extern.cli":{"flag":"budget"}}}
                        ]);
                    }
                    if mode == "hints-duplicate" {
                        caps["requestMetadata"][1]["metadata"]["extern.cli"]["flag"] =
                            json!("requested-by");
                    }
                    if mode.starts_with("integer") {
                        caps["requestMetadata"] = json!([{"name":"n","type":{"kind":"scalar","of":"integer"},"default":"TOKEN"}]);
                    }
                    if mode == "drift" && i == 3 {
                        caps["requestMetadata"] = json!([]);
                    }
                }
                if mode == "deny" && i == 3 {
                    status = 403;
                    json!({"status":403,"code":"forbidden","title":"Denied","retry":"never","type":"tag:bdp.dev,2026:problem/forbidden"})
                } else {
                    caps
                }
            } else {
                assert!(path.ends_with("/-/types") || path.ends_with("/-/operations"));
                json!([])
            };
            let token = mode.strip_prefix("integer:").unwrap_or("1");
            let default = if mode == "integer-drift" {
                if i == 1 {
                    "900719925474099312345"
                } else {
                    "900719925474099312346"
                }
            } else if mode == "integer-invalid-default" {
                "9007199254740993.1"
            } else if mode == "integer-invalid-reply" {
                "1"
            } else {
                token
            };
            let body = doc.to_string().replace(r#""TOKEN""#, default);
            let mut res = HttpResponse::json(status, body.into_bytes()).header("BDP-Version", V);
            if status == 403 {
                res.headers
                    .retain(|(k, _)| !k.eq_ignore_ascii_case("content-type"));
                res = res.header("Content-Type", "application/problem+json");
            }
            if mode != "normal" && !(mode == "missing" && i == 0) {
                res = res.header(
                    "BDP-Meta-Trace",
                    if mode == "bad" && i == 1 {
                        "true"
                    } else if mode == "integer-invalid-reply" {
                        "9007199254740993.1"
                    } else {
                        token
                    },
                );
                if mode == "double" && i == 2 {
                    res = res.header("BDP-Meta-trace", "1");
                }
            }
            write_response(&mut stream, &res).await.unwrap();
        }
    });
    let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
    for mount in ["/", "/v-bdp/"] {
        let run = |mode, args: &[&str], exit, count| {
            state.lock().unwrap().0 = mode;
            let out = Command::new(env!("CARGO_BIN_EXE_bdp"))
                .env("BDP_HOME", &dir)
                .env_remove("BDP_REMOTE")
                .args(args)
                .output()
                .unwrap();
            let trace = std::mem::take(&mut state.lock().unwrap().1);
            if mode.starts_with("hints") {
                eprintln!(
                    "{} {} {args:?} {:?} {} requests",
                    mount,
                    mode,
                    out.status.code(),
                    trace.len()
                );
            }
            assert_eq!(out.status.code(), Some(exit), "{mode} {args:?} {out:?}");
            assert_eq!(trace.len(), count, "{mode} {args:?}");
            if mode == "deny" {
                assert_eq!(
                    serde_json::from_slice::<Value>(&out.stdout).unwrap(),
                    json!({"status":403,"code":"forbidden","title":"Denied","retry":"never","type":"tag:bdp.dev,2026:problem/forbidden"})
                );
            } else if exit != 0 {
                assert!(out.stdout.is_empty());
            }
            for (i, (path, headers)) in trace.iter().enumerate() {
                let suffix = match i {
                    0 => "",
                    2 if args.contains(&"types") => "-/types",
                    2 if args.contains(&"call") || args.contains(&"list") => "-/operations",
                    2 if args.contains(&"operations") => "-/operations",
                    2 => "",
                    _ => "-/capabilities",
                };
                assert_eq!(*path, format!("{mount}{suffix}"));
                let fields: Vec<_> = headers
                    .iter()
                    .filter(|(k, _)| {
                        k.to_ascii_lowercase().starts_with("bdp-meta-")
                            || k.eq_ignore_ascii_case("bdp-request-metadata")
                    })
                    .collect();
                if i >= 2 && mode == "hints" {
                    let expected = if args.contains(&"--trace=false") {
                        json!({"attribution":"","budget":0,"detail":false})
                    } else if args.contains(&"show") || args.contains(&"--requested-by=show") {
                        json!({"attribution":"show"})
                    } else if args.contains(&"--trace") {
                        json!({"detail":true})
                    } else {
                        json!({"attribution":"reader"})
                    };
                    let expected = expected.as_object().unwrap();
                    assert_eq!(fields.len(), expected.len());
                    for (name, value) in expected {
                        let header = format!("bdp-meta-{name}");
                        let raw = &fields
                            .iter()
                            .find(|f| f.0.eq_ignore_ascii_case(&header))
                            .unwrap()
                            .1;
                        assert_eq!(&serde_json::from_str::<Value>(raw).unwrap(), value);
                    }
                    continue;
                }
                if i >= 2 && mode == "integer-drift" {
                    continue;
                }
                if i >= 2 && mode.starts_with("integer:") {
                    assert_eq!(fields.len(), 1);
                    assert!(fields[0].0.eq_ignore_ascii_case("bdp-meta-n"));
                    assert_eq!(fields[0].1, mode.trim_start_matches("integer:"));
                    continue;
                }
                if i < 2 || !args.contains(&BAG) || args.contains(&"call") || args.contains(&"list")
                {
                    assert!(fields.is_empty());
                    continue;
                }
                assert_eq!(fields.len(), if mode == "normal" { 1 } else { 2 });
                let bag = &fields
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case("bdp-request-metadata"))
                    .unwrap()
                    .1;
                assert!(bag.is_ascii() && bag.contains("900719925474099312345"));
                let value: Value = serde_json::from_str(bag).unwrap();
                assert_eq!(value["extra"], json!([false, null, 0]));
                if mode == "normal" {
                    assert_eq!(value["label"], "π😀");
                } else {
                    assert!(value.get("label").is_none());
                    let label = &fields
                        .iter()
                        .find(|(k, _)| k.eq_ignore_ascii_case("bdp-meta-label"))
                        .unwrap()
                        .1;
                    assert!(label.is_ascii());
                    assert_eq!(serde_json::from_str::<String>(label).unwrap(), "π😀");
                }
            }
            out.stdout
        };
        run(
            "normal",
            &["connect", &format!("http://{addr}{mount}")],
            0,
            2,
        );
        let bag = r#"{"attribution":"reader"}"#;
        run("hints", &["scope", "--request-metadata", bag], 0, 4);
        run("hints", &["--requested-by=reader", "scope"], 0, 4);
        run("hints", &["scope", "--requested-by", "reader"], 0, 4);
        run("hints", &["types", "--trace"], 0, 3);
        run(
            "hints",
            &["--requested-by=", "operations", "--budget", "0", "--trace=false"],
            0,
            3,
        );
        run(
            "hints",
            &["scope", "--requested-by=reader", "--request-metadata", bag],
            1,
            2,
        );
        run(
            "hints",
            &["scope", "--requested-by=reader", "--output-format", "json"],
            0,
            4,
        );
        run("hints", &["--requested-by", "show", "scope"], 0, 4);
        run("hints", &["scope", "--requested-by", "show"], 0, 4);
        run("hints", &["--requested-by=show", "scope"], 0, 4);
        let help = String::from_utf8(run("hints", &["scope", "--help"], 0, 2)).unwrap();
        assert!(
            help.contains("--requested-by  Visible writer") && help.contains("--trace  [default: true]")
        );
        assert_eq!(help.matches("--output-format").count(), 1);
        for args in [
            &["scope", "--requested-by=reader", "--requested-by=reader"][..],
            &["scope", "--requested-by", "--output-format", "json"],
            &[
                "scope",
                "--requested-by=reader",
                "--request-metadata",
                r#"{"attr\u0069bution":"reader"}"#,
            ],
            &["types", "--trace=0"],
            &["types", "--budget=1.5"],
        ] {
            run("hints", args, 1, 2);
        }
        run("hints-duplicate", &["types", "--requested-by=x"], 1, 2);
        // A new view at the same address can withdraw all hints.
        run("normal", &["--requested-by=x", "scope"], 1, 2);
        for mode in [
            "integer:1.0",
            "integer:1e0",
            "integer:900719925474099312345",
        ] {
            let bag = format!(r#"{{"n":{}}}"#, mode.trim_start_matches("integer:"));
            run(mode, &["scope", "--request-metadata", &bag], 0, 4);
        }
        run("integer-drift", &["scope", "--request-metadata", BAG], 5, 4);
        for mode in ["integer-invalid-default", "integer-invalid-reply"] {
            run(mode, &["types"], 5, 2);
        }
        for bad in [r#"{"n":1e-1}"#, r#"{"n":9007199254740993.1}"#] {
            run("integer:1", &["types", "--request-metadata", bad], 1, 2);
        }
        for mode in ["normal", "declared"] {
            run(mode, &["--request-metadata", BAG, "connect"], 0, 0);
            run(mode, &["scope", "--request-metadata={}"], 0, 2);
            let pair = run(mode, &["--request-metadata", BAG, "scope"], 0, 4);
            assert_eq!(
                serde_json::from_slice::<Value>(&pair).unwrap()["service"]["about"],
                "requested"
            );
            for index in ["types", "operations"] {
                run(mode, &[index, "--request-metadata", BAG], 0, 3);
                run(mode, &["--request-metadata", BAG, index], 0, 3);
            }
        }
        // The synthetic index returns an array instead of the requested Page.
        // Do not send user values during resolution or dispatch after failure.
        run("declared", &["--request-metadata", BAG, "list"], 5, 3);
        run("declared", &["call", "x", "--request-metadata", BAG], 5, 3);
        run("declared", &["--request-metadata", "null", "list"], 1, 0);
        run(
            "declared",
            &["call", "x", "--request-metadata", "null"],
            1,
            0,
        );
        run("declared", &["types", "--request-metadata"], 1, 0);
        run(
            "declared",
            &["types", "--request-metadata", "--output-format", "json"],
            1,
            0,
        );
        run("double", &["types", "--request-metadata", BAG], 5, 3);
        for bad in [
            "null",
            "{",
            "[]",
            r#"{"a":{"b":true,"\u0062":false}}"#,
            r#"{"outputMode":"json"}"#,
        ] {
            run("normal", &["types", "--request-metadata", bad], 1, 0);
        }
        run(
            "normal",
            &["--request-metadata={}", "types", "--request-metadata", "{}"],
            1,
            0,
        );
        run(
            "declared",
            &["operations", "--request-metadata", r#"{"label":false}"#],
            1,
            2,
        );
        for (mode, exit, n) in [
            ("changed", 5, 3),
            ("missing", 5, 2),
            ("bad", 5, 2),
            ("drift", 5, 4),
            ("deny", 4, 4),
            ("double", 5, 3),
        ] {
            run(mode, &["scope", "--request-metadata", BAG], exit, n);
        }
    }
    task.abort();
    std::fs::remove_dir_all(dir).unwrap();
}
