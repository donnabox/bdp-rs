//! Exercise the shipping binary with no experimental flags or real home.
use bdp_protocol::http::{HttpResponse, read_request, write_response};
use serde_json::{Value, json};
use std::{
    fs,
    path::Path,
    process::{Command, Output},
    sync::{Arc, Mutex},
};

const V: &str = "0.2.3-rc.8.1.3";

fn problem(status: u16) -> String {
    let (code, retry) = match status {
        404 => ("resource-not-found", "after-state-change"),
        501 => ("capability-not-supported", "never"),
        503 => ("temporarily-unavailable", "after-delay"),
        _ => ("unauthenticated", "after-state-change"),
    };
    format!(
        r#"{{"type":"tag:bdp.dev,2026:problem/{code}","title":"Refused","detail":"original","status":{status},"code":"{code}","retry":"{retry}","extra":{{"n":900719925474099312345,"other":[null,true]}}}}"#
    )
}

fn run(home: &Path, args: &[&str], scope: Option<&str>) -> Output {
    let mut c = Command::new(env!("CARGO_BIN_EXE_bdp"));
    c.env("BDP_HOME", home).env_remove("BDP_REMOTE");
    if let Some(s) = scope {
        c.env("BDP_REMOTE", s);
    }
    c.args(args).output().unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ordinary_discovery() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let home = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
    fs::create_dir(&home).unwrap();
    let file = home.join("connection.json");
    let state = Arc::new(Mutex::new(("good", Vec::new())));
    let watch = state.clone();
    let host = origin.clone();
    let server = tokio::spawn(async move {
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            let req = read_request(&mut stream).await.unwrap();
            let path = &req.raw_path;
            let mode = {
                let mut s = watch.lock().unwrap();
                s.1.push((req.method.clone(), path.clone(), req.headers.clone()));
                s.0
            };
            let root = path == "/" || path == "/v-bdp/";
            let legacy = mode == "legacy" || mode == "foreign";
            let mut status = 200;
            let doc = if root {
                if legacy {
                    let target = if mode == "foreign" {
                        "/elsewhere/"
                    } else {
                        path
                    };
                    json!({"version":"0.2.3","links":{"serviceMeta":format!("{host}{target}sys/capabilities")}})
                } else if mode == "redirect" {
                    status = 302;
                    json!({})
                } else if mode == "disagree" {
                    json!({"version":"0.2.3"})
                } else {
                    json!({"version":V,"about":"ordinary"})
                }
            } else if path.ends_with("/-/capabilities") {
                if mode == "denied" {
                    status = 401;
                    json!({"type":"tag:bdp.dev,2026:problem/unauthenticated","title":"denied","status":401,"code":"unauthenticated","retry":"after-state-change"})
                } else {
                    let mut caps = json!({"scope":{"revisionModel":"unversioned","idModel":"reusable","storageClasses":["durable"],"provenance":false},"intrinsics":{"list":{},"show":{},"operations":{},"types":{}}});
                    if mode == "invalid" {
                        caps["intrinsics"]["show"] = Value::Null;
                    }
                    caps
                }
            } else if mode.starts_with("route-") && path.ends_with("/-/operations") {
                match mode {
                    "route-bad" => json!({"items":[],"next":format!("{host}/wrong/-/pages/x")}),
                    "route-duplicate" => json!({"items":[
                        {"id":{"id":"one"},"type":"Operation","body":{"signature":{}}},
                        {"id":{"id":"one"},"type":"Operation","body":{"signature":{}}}
                    ]}),
                    _ => json!({"items":[]}),
                }
            } else if mode.starts_with("route-row-") && (path.ends_with("/a") || path.ends_with("/-/list")) {
                let mut row = json!({"id":{"id":"a"},"type":"free/Note",
                    "body":{"current":false,"transaction":0,"title":"one","metadata":null}});
                match mode {
                    "route-row-current" => row["current"] = json!(false),
                    "route-row-transaction" => row["transaction"] = json!("commit"),
                    "route-row-rev" => row["id"]["rev"] = json!("r"),
                    "route-row-previous" => row["provenance"] = json!({
                        "principals":[],"committedAt":"2026-01-01T00:00:00Z",
                        "inception":"create","previousRevision":"r"
                    }),
                    _ => {}
                }
                if mode.starts_with("route-row-page") {
                    let mut page = json!({"items":[row],"next":format!("{host}{}/-/pages/opaque%2Bvalue",path.trim_end_matches("/-/list"))});
                    if mode == "route-row-page-extra" { page["extra"] = json!(true); }
                    page
                } else if path.ends_with("/a") { row } else { json!([row]) }
            } else if mode == "route-good" && path.ends_with("/-/list") {
                assert_eq!(req.query["includeSystem"], "true");
                assert_eq!(req.query["limit"], "2");
                json!([])
            } else if mode == "route-select" && path.ends_with("/a") {
                assert_eq!(req.query.len(), 1);
                assert_eq!(
                    serde_json::from_str::<Value>(&req.query["select"]).unwrap(),
                    json!({
                        "include":["/body/a %40+b","/body/~0~1"],"omit":["/metadata"]
                    })
                );
                json!({"id":{"id":"a"},"type":"Note"})
            } else if mode == "route-good" && path.ends_with("/a") {
                json!({"id":{"id":"a"},"type":"Note","body":false})
            } else if path.ends_with("/-/types") || path.ends_with("/-/operations") {
                let kind = if path.ends_with("/-/types") {
                    "RelationshipType"
                } else {
                    "Operation"
                };
                let r = json!({"type":kind,"id":{"id":"actions/42"},"body":{"memberName":"test"}});
                match mode {
                    "index-denied" => {
                        status = 401;
                        json!({"type":"tag:bdp.dev,2026:problem/unauthenticated","title":"denied","status":401,"code":"unauthenticated","retry":"after-state-change"})
                    }
                    "empty" | "empty-lines" => json!([]),
                    "twice" => json!([r, r]),
                    "wrong" => json!([{"type":"Note","body":{},"id":{"id":"bad"}}]),
                    _ => json!([r]),
                }
            } else if legacy && path.ends_with("/sys/capabilities") {
                json!({"id":{"id":"sys/capabilities"},"type":"capabilities","body":{"scope":{"revisionModel":"unversioned","idModel":"reusable","storageClasses":["durable"]},"basis":{"list":{},"show":{}}}})
            } else {
                status = 404;
                json!({})
            };
            let mut res = HttpResponse::json(status, serde_json::to_vec(&doc).unwrap());
            if mode.starts_with("route-row-page") && path.ends_with("/-/list") {
                res.headers.clear();
                res = res.header("Content-Type", "application/json;bdp=page");
            }
            if mode == "route-row-duplicate" && (path.ends_with("/a") || path.ends_with("/-/list")) {
                res.body = doc.to_string().replace(r#""title":"one""#, r#""title":"one","ti\u0074le":"two""#).into_bytes();
            }
            if path.ends_with("/-/types") || path.ends_with("/-/operations") {
                match mode {
                    s if s.starts_with("route-") => {
                        res.headers.clear();
                        res = res.header("Content-Type", "application/json;bdp=page");
                    }
                    "lines" | "cut" | "empty-lines" => {
                        res.headers.clear();
                        res = res.header("Content-Type", "application/jsonl");
                        res.body.clear();
                        for row in doc.as_array().unwrap() {
                            res.body.extend(serde_json::to_vec(row).unwrap());
                            res.body.push(b'\n');
                        }
                        if mode == "cut" {
                            res.body.extend(b"{");
                        }
                    }
                    "markdown" | "missing-front" => {
                        res.headers.clear();
                        res = res.header("Content-Type", "text/markdown");
                        res.body = if mode == "missing-front" {
                            b"# Visible\n".to_vec()
                        } else {
                            format!("---\n{doc}\n---\n# Visible\n").into_bytes()
                        };
                    }
                    _ => {}
                }
            }
            status = match mode {
                "unknown-root" if root => 404,
                "bad-problem" | "duplicate-problem" if root => 404,
                "no-capability" if !root => 501,
                "index-unavailable"
                    if path.ends_with("/-/operations") || path.ends_with("/-/types") =>
                {
                    503
                }
                _ => status,
            };
            if status >= 400 {
                res = HttpResponse::json(
                    status,
                    if mode == "duplicate-problem" {
                        problem(404).replacen('{', r#"{"sta\u0074us":404,"#, 1)
                    } else if mode == "bad-problem" {
                        problem(501)
                    } else {
                        problem(status)
                    }
                    .into_bytes(),
                );
                res.headers.clear();
                res = res.header("Content-Type", "application/problem+json");
                if status == 401 {
                    res = res.header("WWW-Authenticate", "Bearer");
                }
            }
            if status == 302 {
                res = res.header("Location", "/elsewhere/");
            }
            let leg = if root { "root" } else { "caps" };
            if !legacy && mode != format!("missing-{leg}") {
                res = res.header("BDP-Version", V);
            }
            if mode == format!("duplicate-{leg}") {
                res = res.header("BDP-Version", V);
            }
            write_response(&mut stream, &res).await.unwrap();
        }
    });
    for (mount, other) in [("/", "/v-bdp/"), ("/v-bdp/", "/")] {
        let base = format!("{origin}{mount}");
        let alt = format!("{origin}{other}");
        let isolated = home.with_file_name(uuid::Uuid::new_v4().to_string());
        for args in [vec!["remote","add","current",&base],vec!["-R","current","scope"],vec!["scope","--remote",&base]] {
            let out=run(&isolated,&args,None);
            assert!(out.status.success(),"{out:?}");
            let seen=std::mem::take(&mut state.lock().unwrap().1);
            let mut expected=vec![];
            if args[0]!="remote" {
                if args[0]=="-R" {expected.push(mount.to_owned());}
                expected.extend([mount.to_owned(),format!("{mount}-/capabilities")]);
            }
            assert_eq!(seen.iter().map(|v|v.1.clone()).collect::<Vec<_>>(),expected);
        }
        state.lock().unwrap().0="denied";
        let denied=run(&isolated,&["-R","current","scope"],None);
        assert_eq!(denied.status.code(),Some(4),"{denied:?}");
        assert_eq!(std::mem::take(&mut state.lock().unwrap().1).len(),3);
        state.lock().unwrap().0="good";
        fs::remove_dir_all(&isolated).unwrap();
        let check = |mode, argv: &[&str], env: Option<&str>, exit: i32, paths: Vec<String>| {
            state.lock().unwrap().0 = mode;
            let out = run(&home, argv, env);
            let trace = std::mem::take(&mut state.lock().unwrap().1);
            assert_eq!(
                trace.iter().map(|r| r.1.clone()).collect::<Vec<_>>(),
                paths,
                "{mode} {argv:?} {out:?}"
            );
            for (method, path, headers) in trace {
                assert_eq!(method, "GET");
                if !path.ends_with("/sys/capabilities") {
                    let media = match mode {
                        s if s.starts_with("route-row-page") && path.ends_with("/-/list") => "application/json;bdp=page",
                        _ if !path.ends_with("/-/types") && !path.ends_with("/-/operations") => {
                            "application/json"
                        }
                        s if s.starts_with("route-") => "application/json;bdp=page",
                        "markdown" | "missing-front" => "text/markdown",
                        "lines" | "cut" | "empty-lines" => "application/jsonl",
                        _ => "application/json",
                    };
                    for (name, value) in [("Accept", media), ("BDP-Version", V)] {
                        assert_eq!(
                            headers
                                .iter()
                                .filter(|(k, _)| k.eq_ignore_ascii_case(name))
                                .map(|(_, v)| v.as_str())
                                .collect::<Vec<_>>(),
                            [value]
                        );
                    }
                }
            }
            assert_eq!(out.status.code(), Some(exit), "{mode} {out:?}");
            let fault = match mode {
                "unknown-root" => Some(404),
                "denied" | "index-denied" => Some(401),
                "no-capability" => Some(501),
                "index-unavailable" => Some(503),
                _ => None,
            };
            if let Some(status) = fault {
                assert_eq!(
                    out.stdout,
                    format!("{}\n", problem(status)).as_bytes(),
                    "{mode} {argv:?}"
                );
            } else if exit != 0 {
                assert!(out.stdout.is_empty());
            }
            out.stdout
        };
        let pair = |m: &str| vec![m.to_string(), format!("{m}-/capabilities")];
        let bad_format = || {
            for cmd in [vec!["scope"], vec!["service"], vec!["capabilities"], vec!["connect"], vec!["connect", &alt]] {
                for args in [
                    [&["--output-format", "jsonl"][..], &cmd].concat(),
                    [&cmd[..], &["--output-format=jsonl"]].concat(),
                ] {
                    check("good", &args, None, 1, vec![]);
                }
            }
        };
        if !file.exists() {
            bad_format();
            assert!(!file.exists());
        }
        check("good", &["connect", &base], Some(&alt), 0, pair(mount));
        let saved = fs::read(&file).unwrap();
        for verb in ["service", "capabilities"] {
            for args in [
                vec!["--output-format", "json", verb],
                vec!["-R", &alt, verb, "--output-format=json"],
            ] {
                let m = if args[0] == "-R" { other } else { mount };
                let doc = check("good", &args, None, 0, pair(m));
                let doc: Value = serde_json::from_slice(&doc).unwrap();
                if verb == "service" {
                    assert_eq!(doc, json!({"version":V,"about":"ordinary"}));
                } else {
                    assert_eq!(doc["scope"]["revisionModel"], "unversioned");
                    assert!(doc["intrinsics"]["list"].is_object());
                    assert!(doc.get("service").is_none());
                }
                check("denied", &args, None, 4, pair(m));
                check("invalid", &args, None, 5, pair(m));
            }
        }
        bad_format();
        assert_eq!(fs::read(&file).unwrap(), saved);
        for args in [
            vec!["core", "connect", "--clear"],
            vec!["core", "connect"],
            vec!["--output-format=json", "core", "connect", &alt],
            vec!["core", "--output-format", "json", "connect", &alt],
            vec!["core", "connect", &alt, "--output-format=json"],
            vec!["core", "serve", "--help"],
            vec!["core", "serve", "--bind", origin.strip_prefix("http://").unwrap()],
            vec!["core", "connect", "-h"],
            vec!["core", "help", "serve"],
            vec!["core", "help", "connect"],
            vec!["core", "call", "sys/packages/core/list"],
            vec!["core", "invoke", "sys/packages/core/list"],
            vec!["core", "scope"],
            vec!["core", "service"],
            vec!["core", "capabilities"],
            vec!["core", "put", "z", "--type", "Note"],
            vec!["core", "apply", "--file", "absent"],
            vec!["core", "alias", "set", "x", "z"],
            vec!["core", "walk", "z"],
            vec!["core", "help", "call"],
            vec!["core", "--output-format=json", "put", "z", "--type", "Note"],
        ] {
            check("good", &args, None, 1, vec![]);
            assert_eq!(fs::read(&file).unwrap(), saved);
        }
        for flag in ["--help", "-h", "help"] {
            let help = check("good", &["core", flag], None, 0, vec![]);
            let help = String::from_utf8(help).unwrap();
            let named = |name| help.lines().any(|line| line.split_whitespace().next() == Some(name));
            for command in ["show", "list", "create", "update", "delete", "revisions", "changes",
                            "import", "export", "types", "operations"] {
                assert!(named(command), "{command}");
            }
            for command in ["connect", "serve", "scope", "service", "capabilities", "put", "apply",
                            "call", "invoke", "alias", "walk"] {
                assert!(!named(command), "{command}");
            }
        }
        assert_eq!(
            serde_json::from_slice::<Value>(&saved).unwrap()["store"],
            format!("remote:{base}")
        );
        let stored: Value = serde_json::from_slice(&saved).unwrap();
        assert_eq!(stored.as_object().unwrap().len(), 2);
        assert!(stored["connectedAt"].is_string());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&file).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        let mut discovery = pair(mount);
        discovery.push(format!("{mount}-/operations"));
        let mut one = discovery.clone();
        one.push(format!("{mount}a"));
        let value = check(
            "route-select",
            &[
                "show",
                "a",
                "--include",
                "/body/a %40+b",
                "--include",
                "/body/~0~1",
                "--omit",
                "/metadata",
            ],
            None,
            0,
            one,
        );
        assert_eq!(
            serde_json::from_slice::<Value>(&value).unwrap(),
            json!({"id":{"id":"a"},"type":"Note"})
        );
        for args in [
            &["show", "a", "--expand", "owner"][..],
            &["show", "a", "--select", "{}", "--include", "/body"],
            &["list", "--include", "/body"],
            &["show", "a", "--omit", "/a~2"],
        ] {
            check("route-good", args, None, 1, discovery.clone());
        }
        for args in [
            &["show", "a"][..],
            &["list", "--limit", "2", "--include-system"],
        ] {
            for mode in ["route-bad", "route-duplicate"] {
                check(mode, args, None, 5, discovery.clone());
            }
            let mut paths = discovery.clone();
            let show = args[0] == "show";
            paths.push(format!("{mount}{}", if show { "a" } else { "-/list" }));
            for mode in ["route-row-current","route-row-transaction","route-row-rev","route-row-previous","route-row-duplicate"] {
                check(mode, args, None, 5, paths.clone());
            }
            let rows = check("route-row-valid", args, None, 0, paths.clone());
            let rows: Value = serde_json::from_slice(&rows).unwrap();
            let row = if show { &rows } else { &rows[0] };
            assert_eq!(row, &json!({"id":{"id":"a"},"type":"free/Note",
                "body":{"current":false,"transaction":0,"title":"one","metadata":null}}));
            let output = check("route-good", args, None, 0, paths);
            let value: Value = serde_json::from_slice(&output).unwrap();
            if show {
                assert_eq!(value["body"], false);
            } else {
                assert_eq!(value, json!([]));
            }
        }
        let mut paths = discovery.clone();
        paths.push(format!("{mount}-/list"));
        let args = ["list", "--output-format=page"];
        let page = check("route-row-page", &args, None, 0, paths.clone());
        let page: Value = serde_json::from_slice(&page).unwrap();
        assert_eq!(page["items"][0]["body"]["current"], false);
        assert_eq!(page["next"], format!("{base}-/pages/opaque%2Bvalue"));
        check("route-row-page-extra", &args, None, 5, paths);
        for args in [
            &["show", "a", "bad@"][..],
            &["show", "a", "--target", "b"],
            &["list", "--include-system", "--include-system"],
        ] {
            check("route-good", args, None, 1, discovery.clone());
        }
        check(
            "route-good",
            &["show", "a", "b@r"],
            None,
            5,
            discovery.clone(),
        );
        assert_eq!(saved, fs::read(&file).unwrap());
        for env in [None, Some(alt.as_str())] {
            assert_eq!(
                check("good", &["connect"], env, 0, vec![]),
                format!("{base}\n").as_bytes()
            );
        }
        for (args, env, m) in [
            (vec!["scope"], None, mount),
            (
                vec!["--output-format", "json", "scope"],
                Some(alt.as_str()),
                other,
            ),
            (
                vec!["--remote", &base, "scope", "--output-format=json"],
                Some(alt.as_str()),
                mount,
            ),
        ] {
            let doc: Value =
                serde_json::from_slice(&check("good", &args, env, 0, pair(m))).unwrap();
            assert_eq!(doc["service"]["version"], V);
            assert!(doc["capabilities"]["intrinsics"]["list"].is_object());
        }
        check(
            "good",
            &["--output-format", "json", "scope", "--output-mode=json"],
            None,
            1,
            vec![],
        );
        check(
            "good",
            &["scope", "--output-format=json", "--output-format=json"],
            None,
            1,
            vec![],
        );
        for args in [
            vec!["--output-mode", "json", "scope"],
            vec!["scope", "--output-mode=json"],
            vec!["--output-mode=json", "list"],
            vec!["list", "--output-mode", "json"],
            vec!["--output-format=json", "scope", "--output-format", "json"],
        ] {
            check("good", &args, None, 1, vec![]);
        }
        for name in ["types", "operations"] {
            let mut paths = pair(mount);
            paths.push(format!("{mount}-/{name}"));
            let single = check("good", &[name], None, 0, paths.clone());
            assert_eq!(
                serde_json::from_slice::<Value>(&single).unwrap()[0]["id"]["id"],
                "actions/42"
            );
            for argv in [
                vec![name, "--output-format", "json"],
                vec!["--output-format=json", name],
            ] {
                assert_eq!(check("good", &argv, None, 0, paths.clone()), single);
            }
            assert_eq!(check("empty", &[name], None, 0, paths.clone()), b"[]\n");
            assert_eq!(
                check(
                    "markdown",
                    &[name, "--output-format=markdown"],
                    None,
                    0,
                    paths.clone()
                ),
                [b"---\n".as_slice(), &single, b"---\n# Visible\n"].concat()
            );
            assert!(check(
                "missing-front",
                &[name, "--output-format=markdown"],
                None,
                5,
                paths.clone()
            ).is_empty());
            for mode in ["wrong", "twice", "index-denied"] {
                check(
                    mode,
                    &[name],
                    None,
                    if mode == "index-denied" { 4 } else { 5 },
                    paths.clone(),
                );
            }
            check("index-unavailable", &[name], None, 5, paths.clone());
            let lines = ["--output-format", "jsonl", name];
            let data = check("lines", &lines, None, 0, paths.clone());
            assert_eq!(data.iter().filter(|&&b| b == b'\n').count(), 1);
            assert!(check("empty-lines", &lines, None, 0, paths.clone()).is_empty());
            check("cut", &lines, None, 5, paths.clone());
            assert_eq!(fs::read(&file).unwrap(), saved);
        }
        for mode in [
            "foreign",
            "missing-root",
            "duplicate-root",
            "redirect",
            "disagree",
            "denied",
            "missing-caps",
            "duplicate-caps",
            "invalid",
        ] {
            let paths = if matches!(
                mode,
                "denied" | "missing-caps" | "duplicate-caps" | "invalid"
            ) {
                pair(other)
            } else {
                vec![other.into()]
            };
            check(
                mode,
                &["connect", &alt],
                None,
                if mode == "denied" { 4 } else { 5 },
                paths,
            );
            assert_eq!(fs::read(&file).unwrap(), saved);
        }
        for (mode, exit) in [
            ("unknown-root", 4),
            ("bad-problem", 5),
            ("duplicate-problem", 5),
            ("no-capability", 3),
        ] {
            for (argv, m) in [(vec!["scope"], mount), (vec!["connect", &alt], other)] {
                check(
                    mode,
                    &argv,
                    None,
                    exit,
                    if exit == 3 { pair(m) } else { vec![m.into()] },
                );
                assert_eq!(fs::read(&file).unwrap(), saved);
            }
        }
        for argv in [
            vec!["connect","--show"],vec!["connect","--clear","--clear"],
            vec!["connect",&alt,"--clear"],vec!["connect","--clear",&alt],
            vec!["connect",&alt,&alt],
        ] {
            check("good",&argv,None,1,vec![]);
            assert_eq!(fs::read(&file).unwrap(),saved);
        }
        check("denied", &["scope"], None, 4, pair(mount));
        assert_eq!(fs::read(&file).unwrap(), saved);
        check(
            "legacy",
            &["connect", &alt],
            None,
            0,
            vec![other.into(), format!("{other}sys/capabilities")],
        );
        for (verb, suffix) in [("service", ""), ("capabilities", "sys/capabilities")] {
            let out = run(&home, &[verb, "--output-format=json"], None);
            assert!(out.status.success(), "{out:?}");
            let trace = std::mem::take(&mut state.lock().unwrap().1);
            assert_eq!(trace.iter().map(|r| r.1.clone()).collect::<Vec<_>>(),
                [other.to_owned(),format!("{other}sys/capabilities"),format!("{other}{suffix}")]);
        }
        check("good", &["connect", "--clear"], None, 0, vec![]);
        for argv in [
            &["scope"][..],
            &["types"],
            &["operations"],
            &["show", "a"],
            &["list"],
            &["delete", "a"],
            &["call", "action"],
            &["export"],
        ] {
            let missing = run(&home, argv, None);
            assert_eq!(missing.status.code(), Some(5), "{argv:?}");
            assert!(missing.stdout.is_empty());
            assert!(
                String::from_utf8_lossy(&missing.stderr).contains("bdp connect"),
                "{argv:?}"
            );
        }
        assert!(!file.exists());
        fs::create_dir(&file).unwrap();
        check("good", &["connect", &base], None, 5, pair(mount));
        assert_eq!(fs::read_dir(&home).unwrap().count(), 1);
        let unreadable = run(&home, &["scope"], None);
        assert!(String::from_utf8_lossy(&unreadable.stderr).contains("reading saved connection"));
        fs::remove_dir(&file).unwrap();
        fs::write(&file, b"{").unwrap();
        let corrupt = run(&home, &["scope"], None);
        assert!(String::from_utf8_lossy(&corrupt.stderr).contains("invalid saved connection"));
        check("good", &["scope"], Some(&base), 0, pair(mount));
        check("good", &["connect", "--clear"], None, 0, vec![]);
        assert!(!file.exists());
    }
    server.abort();
    fs::remove_dir(home).unwrap();
}

#[test]
fn core_refuses_root_only_commands_before_local_io() {
    let home = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
    let absent = home.join("missing.json");
    for cmd in [
        vec!["core", "apply", "--file", absent.to_str().unwrap()],
        vec!["core", "alias", "set", "x", "z"],
        vec!["core", "put", "z", "--type", "Note"],
    ] {
        let out = run(&home, &cmd, Some("rust:inmem:"));
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        assert!(out.stdout.is_empty());
        assert!(String::from_utf8(out.stderr).unwrap().contains("unrecognized subcommand"));
    }
    assert!(!home.exists());
    assert!(run(&home, &["put", "z", "--type", "Note"], Some("rust:inmem:")).status.success());
}

#[test]
fn a_literal_after_the_separator_is_not_a_format_flag() {
    let home = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
    for id in ["--output-mode", "--output-format=json", "--scope", "--store"] {
        let out = run(&home, &["-R", "rust:inmem:", "show", "--", id], None);
        assert_eq!(out.status.code(), Some(4), "{out:?}");
        assert!(String::from_utf8_lossy(&out.stderr).contains(id));
    }
}
