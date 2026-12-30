//! Stub a split-profile peer independently of the legacy server serializer.
use bdp_protocol::http::{HttpResponse, read_request, write_response};
use serde_json::{Value, json};
use std::process::Command;

fn reply(value: Value) -> Value {
    json!({"cause":"trace","callId":"test","outcome":{"kind":"success","value":value}})
}

fn operation(name: &str, parameters: Value) -> Value {
    json!({
        "type":"package/Operation", "id":{"id":format!("sys/packages/core/{name}")},
        "body":{"memberName":name, "safe":true, "packageAuthority":{"scope":"uri","id":"https://pkg.gastownhall.dev/core","rev":"r1"},
                "signature":{"parameters":parameters}},
        "metadata":{"extern":{"cli":{"name":name}}}
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn split_discovery_routes_show_and_list_once() {
    for surface in ["reflected", "asdesired", ""] {
        for show in [true, false] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            let meta = format!("{url}/sys/capabilities");
            let server = tokio::spawn(async move {
                // Ordinary reads require positive legacy identification first.
                if surface.is_empty() {
                    let (mut stream, _) = listener.accept().await.unwrap();
                    let root = read_request(&mut stream).await.unwrap();
                    assert_eq!((root.method.as_str(), root.path.as_str()), ("GET", "/"));
                    let body = json!({"version":"0.2.3","links":{"serviceMeta":meta}});
                    write_response(&mut stream, &HttpResponse::json(200, body.to_string().into_bytes()))
                        .await.unwrap();
                }
                let mut trace = vec![];
                for _ in 0..3 {
                    let (mut stream, _) = listener.accept().await.unwrap();
                    let r = read_request(&mut stream).await.unwrap();
                    let body = match r.path.as_str() {
                        "/sys/capabilities" => {
                            json!({"type":"capabilities","id":{"id":"sys/capabilities"},
                            "body":{"basis":{"show":{},"call":{},"list":{"maxLimit":1}},
                            "scope":{"idModel":"reusable","revisionModel":"unversioned","storageClasses":["durable"]}}})
                        }
                        "/sys/packages/stdlib/reflect/-/call" => reply(json!([
                            operation(
                                "show",
                                json!([{"name":"target","required":true,"type":{"kind":"record"}},
                                                    {"name":"select","type":{"kind":"record"}}])
                            ),
                            operation(
                                "list",
                                json!([{"name":"limit","type":{"kind":"json-type","jsonSchema":{"kind":"inline","text":"{}"}}}])
                            )
                        ])),
                        "/demo" => {
                            assert_eq!(r.query["revision"], "a+b");
                            assert_eq!(
                                serde_json::from_str::<Value>(&r.query["select"]).unwrap(),
                                json!({"include":[]})
                            );
                            json!({"title":"one"})
                        }
                        "/sys/packages/core/list/-/call" => {
                            assert_eq!(
                                serde_json::from_slice::<Value>(&r.body).unwrap()["arguments"],
                                json!({"limit":2})
                            );
                            reply(json!([1, 2]))
                        }
                        _ => panic!("unexpected {}", r.path),
                    };
                    trace.push((r.method, r.path));
                    write_response(
                        &mut stream,
                        &HttpResponse::json(200, body.to_string().into_bytes()),
                    )
                    .await
                    .unwrap();
                }
                trace
            });
            let mut command = Command::new(env!("CARGO_BIN_EXE_bdp"));
            command.args(["--remote", &url]);
            if !surface.is_empty() {
                command.args([surface, "core"]);
            }
            if show {
                command.args([
                    "show",
                    "--target",
                    r#"{"id":"demo","rev":"a+b"}"#,
                    "--select",
                    r#"{"include":[]}"#,
                ]);
            } else {
                command.args(["list", "--limit", "2"]);
            }
            let out = command.arg("--json").output().unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            let trace = server.await.unwrap();
            let (method, path) = if show {
                ("GET", "/demo")
            } else {
                ("POST", "/sys/packages/core/list/-/call")
            };
            assert_eq!(trace[2], (method.into(), path.into()));
            assert_eq!(
                serde_json::from_slice::<Value>(&out.stdout).unwrap(),
                if show {
                    json!({"title":"one"})
                } else {
                    json!([1, 2])
                }
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn installed_list_uses_one_unkeyed_call_with_empty_type_inventory() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        for path in ["/sys/capabilities", "/-/operations", "/-/types", "/sys/packages/core/list/-/call"] {
            let (mut stream, _) = listener.accept().await.unwrap();
            let request = read_request(&mut stream).await.unwrap();
            assert_eq!(request.path, path);
            let document = match path {
                "/sys/capabilities" => json!({
                    "type":"capabilities","id":{"id":"sys/capabilities"},
                    "body":{"basis":{"show":{},"call":{},"operations":{},"types":{}},
                        "scope":{"idModel":"reusable","revisionModel":"unversioned","storageClasses":["durable"]}}
                }),
                "/-/operations" => json!([operation("list", json!([]))]),
                "/-/types" => json!([]),
                _ => {
                    assert_eq!(serde_json::from_slice::<Value>(&request.body).unwrap(),json!({"arguments":{},"metadata":{"outputMode":"json"}}));
                    reply(json!([]))
                }
            };
            write_response(&mut stream, &HttpResponse::json(200, document.to_string().into_bytes())).await.unwrap();
        }
    });
    let out = Command::new(env!("CARGO_BIN_EXE_bdp"))
        .args(["--remote", &url, "reflected", "core", "list", "--json"])
        .output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    server.await.unwrap();
    assert_eq!(serde_json::from_slice::<Value>(&out.stdout).unwrap(),json!([]));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn split_primitive_list_uses_basis_without_reflection() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let root = read_request(&mut stream).await.unwrap();
        assert_eq!((root.method.as_str(), root.path.as_str()), ("GET", "/"));
        let meta = format!("http://{}/sys/capabilities", listener.local_addr().unwrap());
        let body = json!({"version":"0.2.3","links":{"serviceMeta":meta}});
        write_response(&mut stream, &HttpResponse::json(200, body.to_string().into_bytes())).await.unwrap();
        for path in ["/sys/capabilities", "/-/list"] {
            let (mut stream, _) = listener.accept().await.unwrap();
            let request = read_request(&mut stream).await.unwrap();
            assert_eq!(request.method, "GET");
            assert_eq!(request.path, path);
            let doc = if path == "/sys/capabilities" {
                json!({"type":"capabilities","id":{"id":"sys/capabilities"},
                    "body":{"basis":{"show":{},"list":{}},
                        "scope":{"idModel":"reusable","revisionModel":"unversioned","storageClasses":["durable"]}}})
            } else {
                assert_eq!(request.query["limit"], "2");
                assert_eq!(request.query["after"], "demo/a+b");
                json!([])
            };
            write_response(&mut stream, &HttpResponse::json(200, doc.to_string().into_bytes())).await.unwrap();
        }
    });
    let out = Command::new(env!("CARGO_BIN_EXE_bdp"))
        .args(["--remote", &url, "core", "list", "--cursor", "demo/a+b", "--limit", "2", "--output-format", "json"])
        .output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(serde_json::from_slice::<Value>(&out.stdout).unwrap(), json!([]));
    server.await.unwrap();
}
