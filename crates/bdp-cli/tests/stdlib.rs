//! asdesired's `stdlib/*` (gastownhall/bdp#871), answered by the binding over every provider that
//! runs in-process here: inmem, fs, and a remote whose upstream is inmem. Each is served, the real
//! `bdp` connects to it, and every case runs through `bdp call`, so this is the wire a client sees.
//!
//! pg, dolt, terminus and the as-built bridge need a running service and are not driven here; the
//! binding answers them the same way, from the same primitives.

use std::path::PathBuf;
use std::process::{Command, Output};

use bdp_primitives::BdpScope;
use bdp_protocol::Server;
use serde_json::{json, Value};

fn serve<S: BdpScope + Send + 'static>(make: impl FnOnce() -> S + Send + 'static) -> String {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async move {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            tx.send(format!("http://{}", listener.local_addr().unwrap())).unwrap();
            let _ = Server::new(make()).serve(listener).await;
        });
    });
    rx.recv().unwrap()
}

/// A remote over `upstream`: the scope is built inside the serving runtime, as `connect` is async.
fn serve_remote(upstream: String) -> String {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async move {
            let remote = bdp_protocol::RemoteScope::connect(upstream).await.unwrap();
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            tx.send(format!("http://{}", listener.local_addr().unwrap())).unwrap();
            let _ = Server::new(remote).serve(listener).await;
        });
    });
    rx.recv().unwrap()
}

fn tmp(name: &str) -> PathBuf {
    let d = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("stdlib-{name}"));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

struct Client {
    home: PathBuf,
}

impl Client {
    fn connect(name: &str, url: &str) -> Self {
        let c = Client { home: tmp(&format!("{name}-home")) };
        let o = c.run(&["connect", url]);
        assert_eq!(o.status.code(), Some(0), "connect {url}: {}", String::from_utf8_lossy(&o.stderr));
        c
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_bdp")).arg("--output-mode=json").env("BDP_HOME", &self.home).env_remove("BDP_SCOPE").args(args).output().unwrap()
    }

    /// `bdp call sys/packages/<member>` with each argument as JSON; the whole reply.
    fn call(&self, member: &str, args: &[(&str, Value)]) -> Value {
        let op = format!("sys/packages/{member}");
        let mut argv: Vec<String> = vec!["call".into(), op];
        for (k, v) in args {
            argv.push("--arg-json".into());
            argv.push(format!("{k}={v}"));
        }
        let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
        let o = self.run(&argv);
        let text = if o.stdout.is_empty() { &o.stderr } else { &o.stdout };
        serde_json::from_slice(text).unwrap_or_else(|_| json!({ "raw": String::from_utf8_lossy(text), "code": o.status.code() }))
    }

    /// The successful answer's value, or a panic naming the reply.
    fn ok(&self, member: &str, args: &[(&str, Value)]) -> Value {
        let r = self.call(member, args);
        assert_eq!(r["outcome"]["kind"], "success", "{member} {args:?}: {r}");
        r["outcome"]["value"].clone()
    }
}

/// `GET path` against `url`, the 200 body as text.
fn http_get(url: &str, path: &str) -> String {
    use std::io::{Read, Write};
    let host = url.trim_start_matches("http://");
    let mut s = std::net::TcpStream::connect(host).unwrap();
    write!(s, "GET {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n").unwrap();
    let mut out = String::new();
    s.read_to_string(&mut out).unwrap();
    assert!(out.starts_with("HTTP/1.1 200"), "GET {path}: {out}");
    out
}

fn cond(field: &str, op: &str, value: Value) -> Value {
    json!({ "kind": "cond", "condition": { "kind": "compare", "field": ["body", field], "op": op, "value": value } })
}

/// The same script against one provider.
fn exercise(name: &str, url: &str) {
    let c = Client::connect(name, url);

    // reflect advertises what the binding serves.
    let members = c.ok("stdlib/reflect", &[("memberType", json!("operation"))]);
    let names: Vec<&str> = members.as_array().unwrap().iter().filter_map(|m| m["body"]["memberName"].as_str()).collect();
    for m in ["stdlib/show", "stdlib/list", "stdlib/count", "stdlib/create", "stdlib/update", "stdlib/delete"] {
        assert!(names.contains(&m), "{name}: reflect lists {m}: {names:?}");
    }

    assert_eq!(names.contains(&"stdlib/versions"), name != "fs");

    // Exercise the installed surface, including an alias and a typed flag, without raw call.
    let projected = |args: &[&str]| -> Value {
        let o = c.run(args);
        assert!(o.status.success(), "{args:?}: {}", String::from_utf8_lossy(&o.stderr));
        serde_json::from_slice(&o.stdout).unwrap()
    };
    let help = c.run(&["--help"]);
    assert!(String::from_utf8_lossy(&help.stdout).contains("stdlib/count"));
    let help = c.run(&["list", "--help"]);
    assert!(String::from_utf8_lossy(&help.stdout).contains("-n, --limit"));
    assert_eq!(c.run(&["list", "--limit", "oops"]).status.code(), Some(1));

    // create
    let mut ids = Vec::new();
    for (title, status, prio) in [("a", "open", 1), ("b", "open", 2), ("c", "closed", 2), ("d", "in_progress", 3)] {
        let body = json!({ "title": title, "status": status, "priority": prio });
        let rep = projected(&["create", "--type", "issue/Task", "--properties", &body.to_string()]);
        assert_eq!(rep["type"], "issue/Task", "{name}: {rep}");
        assert_eq!(rep["body"]["title"], title, "{name}: {rep}");
        ids.push(rep["id"]["id"].as_str().unwrap().to_string());
    }

    assert_eq!(projected(&["count"]), json!({"total":4}));
    assert_eq!(projected(&["list", "-n", "2"])["items"].as_array().unwrap().len(), 2);
    assert_eq!(projected(&["view", &ids[0]])["found"][0]["resource"]["body"]["title"], "a");
    assert_eq!(projected(&["core", "show", &ids[0]])["body"]["title"], "a");

    // show: found in request order, the missing one reported, not failed.
    let shown = c.ok("stdlib/show", &[("refs", json!([ids[1], "no-such-id", ids[0]]))]);
    assert_eq!(shown["found"][0]["ref"], json!(ids[1]), "{name}: {shown}");
    assert_eq!(shown["found"][1]["resource"]["body"]["title"], "a", "{name}: {shown}");
    assert_eq!(shown["missing"], json!([{ "ref": "no-such-id" }]), "{name}: {shown}");

    // list: where, sort, limit.
    let open = projected(&["list", "--where", &cond("status", "eq", json!("open")).to_string()]);
    assert_eq!(open["items"].as_array().unwrap().len(), 2, "{name}: {open}");
    let sorted = c.ok("stdlib/list", &[
        ("where", json!({ "kind": "not", "expr": cond("status", "eq", json!("closed")) })),
        ("sort", json!([{ "field": ["body", "priority"], "direction": "desc" }])),
        ("limit", json!(2)),
    ]);
    let titles: Vec<&str> = sorted["items"].as_array().unwrap().iter().map(|i| i["body"]["title"].as_str().unwrap()).collect();
    assert_eq!(titles, ["d", "b"], "{name}: {sorted}");
    let any = c.ok("stdlib/list", &[(
        "where",
        json!({ "kind": "any", "of": [cond("title", "eq", json!("a")), cond("title", "eq", json!("c"))] }),
    )]);
    assert_eq!(any["items"].as_array().unwrap().len(), 2, "{name}: {any}");

    // count, plain and grouped (count descending, then key).
    assert_eq!(c.ok("stdlib/count", &[]), json!({ "total": 4 }), "{name}");
    let grouped = c.ok("stdlib/count", &[("groupBy", json!(["body", "status"]))]);
    assert_eq!(
        grouped,
        json!({ "total": 4, "groups": [
            { "key": "open", "count": 2 }, { "key": "closed", "count": 1 }, { "key": "in_progress", "count": 1 }
        ] }),
        "{name}"
    );

    // update: set and unset, best-effort per ref, each `updated` carrying the representation.
    let up = c.ok("stdlib/update", &[
        ("refs", json!([ids[0], "no-such-id"])),
        ("set", json!({ "status": "closed", "assignee": "alice" })),
        ("unset", json!([["body", "priority"]])),
    ]);
    assert_eq!(up[0]["status"], "updated", "{name}: {up}");
    assert_eq!(up[0]["resource"]["body"], json!({ "title": "a", "status": "closed", "assignee": "alice" }), "{name}: {up}");
    assert_eq!(up[1], json!({ "ref": "no-such-id", "status": "not-found" }), "{name}: {up}");
    let blocked = c.ok("stdlib/update", &[
        ("refs", json!([ids[1]])),
        ("set", json!({ "status": "x" })),
        ("precondition", json!([{ "kind": "compare", "field": ["body", "status"], "op": "eq", "value": "closed" }])),
    ]);
    assert_eq!(blocked[0]["status"], "blocked", "{name}: {blocked}");
    assert_eq!(blocked[0]["reason"], "precondition-failed", "{name}: {blocked}");

    // delete: a dry run commits nothing; a real one retires.
    let dry = c.ok("stdlib/delete", &[("refs", json!([ids[2]])), ("dryRun", json!(true))]);
    assert_eq!(dry[0]["status"], "would-delete", "{name}: {dry}");
    assert_eq!(c.ok("stdlib/count", &[])["total"], 4, "{name}: a dry run deletes nothing");
    let del = c.ok("stdlib/delete", &[("refs", json!([ids[2], "no-such-id"]))]);
    assert_eq!(del[0]["status"], "deleted", "{name}: {del}");
    assert_eq!(del[1]["status"], "not-found", "{name}: {del}");
    assert_eq!(c.ok("stdlib/count", &[])["total"], 3, "{name}");

    // Paging is Core's: a first window, then the channel holding every match, resumed by `pull`.
    let page = c.ok("stdlib/list", &[("limit", json!(1)), ("sort", json!([{ "field": ["body", "title"] }]))]);
    assert_eq!(page["items"].as_array().unwrap().len(), 1, "{name}: {page}");
    assert_eq!(page["items"][0]["body"]["title"], "a", "{name}: {page}");
    assert!(page["cursor"].is_string(), "{name}: more remain, so a cursor: {page}");
    let channel = page["channel"]["id"].as_str().unwrap_or_else(|| panic!("{name}: a first answer names its channel: {page}"));
    // Over HTTP: the `bdp pull` client reads only the changefeed's event shape today.
    let pulled = http_get(url, &format!("/{channel}/-/pull"));
    for t in ["\"a\"", "\"b\"", "\"d\""] {
        assert!(pulled.contains(t), "{name}: the channel holds every match, {t} among them: {pulled}");
    }
    let all = c.ok("stdlib/list", &[]);
    assert!(all.get("cursor").is_none() && all.get("channel").is_none(), "{name}: everything fits, so neither: {all}");

    // select: applied by the service; `id` and `type` stay.
    let shown = c.ok("stdlib/show", &[("refs", json!([ids[1]])), ("select", json!({ "include": ["/body/title"] }))]);
    let r = &shown["found"][0]["resource"];
    assert_eq!(r["body"], json!({ "title": "b" }), "{name}: {shown}");
    assert!(r["id"].is_object() && r["type"] == "issue/Task", "{name}: {shown}");
    assert!(r.get("metadata").is_none() && r.get("createdAt").is_none(), "{name}: only the included subtree: {shown}");
    let omitted = c.ok("stdlib/list", &[("select", json!({ "omit": ["/body"] }))]);
    assert!(omitted["items"].as_array().unwrap().iter().all(|i| i.get("body").is_none()), "{name}: {omitted}");
    let unknown = c.call("stdlib/list", &[("select", json!({ "expand": ["nope"] }))]);
    assert!(unknown.to_string().contains("no reference this scope can expand"), "{name}: {unknown}");

    // `scope` names the scope the call went to, or it is refused, never answered for elsewhere.
    assert_eq!(c.ok("stdlib/count", &[("scope", json!(url))])["total"], 3, "{name}: its own URL");
    assert_eq!(c.ok("stdlib/count", &[("scope", json!(null))])["total"], 3, "{name}: null");
    let elsewhere = c.call("stdlib/count", &[("scope", json!("http://elsewhere.example"))]);
    assert!(elsewhere.to_string().contains("not the scope this call was sent to"), "{name}: {elsewhere}");

    // A parameter the operation does not declare is refused, not dropped.
    let bad = c.call("stdlib/list", &[("wher", json!(null))]);
    assert_ne!(bad["outcome"]["kind"], "success", "{name}: {bad}");
    // `current` needs the issue package, which no provider here hosts.
    let cur = c.call("stdlib/show", &[("current", json!(true))]);
    assert!(cur.to_string().contains("needs the issue package"), "{name}: {cur}");
}

#[test]
fn stdlib_over_inmem() {
    exercise("inmem", &serve(|| bdp_inmem::InMemScope::new("bdp")));
}

#[test]
fn stdlib_over_fs() {
    let root = tmp("fs-store");
    exercise("fs", &serve(move || bdp_fs::FsScope::open(root, bdp_primitives::Scope::This).unwrap()));
}

#[test]
fn stdlib_over_a_remote() {
    let upstream = serve(|| bdp_inmem::InMemScope::new("bdp"));
    exercise("remote", &serve_remote(upstream));
}

#[test]
fn output_mode_is_global_and_defaults_to_text() {
    let url = serve(|| bdp_inmem::InMemScope::new("mode"));
    let client = Client::connect("output-mode", &url);
    let run = |args: &[&str]| {
        let output = Command::new(env!("CARGO_BIN_EXE_bdp"))
            .env("BDP_HOME", &client.home).env_remove("BDP_SCOPE").args(args).output().unwrap();
        assert!(output.status.success(), "{args:?}: {}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8(output.stdout).unwrap()
    };
    assert!(run(&["reflect"]).contains("Operation  sys/packages/stdlib/count"));
    assert_eq!(run(&["count"]), "total: 0\n");
    assert_eq!(run(&["count", "--output-mode=raw"]), "{\"total\":0}\n");
    assert_eq!(run(&["--output-mode", "json", "count"]), run(&["count", "--output-mode", "json"]));
    assert!(run(&["count", "--help"]).contains("--output-mode"));
    for command in [&["core", "list"][..], &["connect", "--show"], &["scope"], &["call","sys/packages/stdlib/reflect"]] {
        let raw = run(&[command, &["--output-mode", "raw"]].concat());
        let pretty = run(&[&["--output-mode=json"][..], command].concat());
        assert_eq!(raw.lines().count(), 1);
        let parsed: Value = serde_json::from_str(&raw).unwrap();
        let pretty: Value = serde_json::from_str(&pretty).unwrap();
        if command[0] != "call" { assert_eq!(parsed, pretty); }
        else { assert_eq!(parsed["outcome"], pretty["outcome"]); }
        assert!(!run(command).trim().is_empty());
    }
}
