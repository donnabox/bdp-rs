//! Exercise the proposed stdlib through the real client and HTTP service.
//! Set BDP_PG to include a fresh PostgreSQL scope in this test.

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
    let help = c.run(&[]);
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
    let log = c.run(&["changes"]);
    assert!(log.status.success(), "{}", String::from_utf8_lossy(&log.stderr));
    let records: Vec<Value> = serde_json::from_slice(&log.stdout).unwrap();
    assert_eq!(records.len(), 12, "{name}: four framed creates, no read frames");
    for (i, triple) in records.chunks_exact(3).enumerate() {
        assert_eq!(triple[0]["kind"], "call-enter");
        assert_eq!(triple[0]["operation"]["id"], "sys/packages/stdlib/create");
        assert_eq!(triple[1]["kind"], "created");
        assert_eq!(triple[2]["kind"], "call-leave");
        assert_eq!(triple[2]["outcome"]["value"]["id"]["id"], ids[i]);
        assert_eq!(triple[2]["callId"], triple[0]["callId"]);
    }
    let first = records[0]["ordinal"].to_string();
    let resume = c.run(&["changes", "--after", &first, "--limit", "2"]);
    let rest: Vec<Value> = serde_json::from_slice(&resume.stdout).unwrap();
    assert_eq!(rest, records[1..3]);
    assert_eq!(projected(&["list", "-n", "2"]).as_array().unwrap().len(), 2);
    assert_eq!(projected(&["view", &ids[0]])["found"][0]["resource"]["body"]["title"], "a");
    assert_eq!(projected(&["core", "show", &ids[0]])["body"]["title"], "a");

    // show: found in request order, the missing one reported, not failed.
    let shown = c.ok("stdlib/show", &[("refs", json!([ids[1], "no-such-id", ids[0]]))]);
    assert_eq!(shown["found"][0]["ref"], json!(ids[1]), "{name}: {shown}");
    assert_eq!(shown["found"][1]["resource"]["body"]["title"], "a", "{name}: {shown}");
    assert_eq!(shown["missing"], json!([{ "ref": "no-such-id" }]), "{name}: {shown}");

    // list: where, sort, limit.
    let open = projected(&["list", "--where", &cond("status", "eq", json!("open")).to_string()]);
    assert_eq!(open.as_array().unwrap().len(), 2, "{name}: {open}");
    let sorted = c.ok("stdlib/list", &[
        ("where", json!({ "kind": "not", "expr": cond("status", "eq", json!("closed")) })),
        ("sort", json!([{ "field": ["body", "priority"], "direction": "desc" }])),
        ("limit", json!(2)),
    ]);
    let titles: Vec<&str> = sorted.as_array().unwrap().iter().map(|i| i["body"]["title"].as_str().unwrap()).collect();
    assert_eq!(titles, ["d", "b"], "{name}: {sorted}");
    let any = c.ok("stdlib/list", &[(
        "where",
        json!({ "kind": "any", "of": [cond("title", "eq", json!("a")), cond("title", "eq", json!("c"))] }),
    )]);
    assert_eq!(any.as_array().unwrap().len(), 2, "{name}: {any}");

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
    let history = c.run(&["changes", "--after", &records[11]["ordinal"].to_string()]);
    let entries: Vec<Value> = serde_json::from_slice(&history.stdout).unwrap();
    let kinds: Vec<_> = entries.iter().map(|e| e["kind"].as_str().unwrap()).collect();
    assert_eq!(kinds, [
        "call-enter", "updated", "call-leave",
        "call-enter", "call-leave", // blocked update
        "call-enter", "call-leave", // dry run
        "call-enter", "deleted", "call-leave",
    ]);

    let page = c.ok("stdlib/list", &[("limit", json!(1)), ("sort", json!([{ "field": ["body", "title"] }]))]);
    assert_eq!(page.as_array().unwrap().len(), 1, "{name}: {page}");
    assert_eq!(page[0]["body"]["title"], "a", "{name}: {page}");

    let all = c.ok("stdlib/list", &[]);
    assert_eq!(all.as_array().unwrap().len(), 3);

    // select: applied by the service; `id` and `type` stay.
    let shown = c.ok("stdlib/show", &[("refs", json!([ids[1]])), ("select", json!({ "include": ["/body/title"] }))]);
    let r = &shown["found"][0]["resource"];
    assert_eq!(r["body"], json!({ "title": "b" }), "{name}: {shown}");
    assert!(r["id"].is_object() && r["type"] == "issue/Task", "{name}: {shown}");
    assert!(r.get("metadata").is_none() && r.get("createdAt").is_none(), "{name}: only the included subtree: {shown}");
    let omitted = c.ok("stdlib/list", &[("select", json!({ "omit": ["/body"] }))]);
    assert!(omitted.as_array().unwrap().iter().all(|i| i.get("body").is_none()), "{name}: {omitted}");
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
fn stdlib_over_postgres() {
    let Ok(conn) = std::env::var("BDP_PG") else { return };
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async move {
            let name = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
            let pg = bdp_postgres::PgScope::connect(&conn, format!("stdlib-{name}")).await.unwrap();
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            tx.send(format!("http://{}", listener.local_addr().unwrap())).unwrap();
            let _ = Server::new(pg).serve(listener).await;
        });
    });
    exercise("pg", &rx.recv().unwrap());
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
    assert_eq!(run(&["--output-format=json", "count"]), run(&["count", "--output-format", "json"]));
    assert_eq!(run(&["count", "--output-format", "json"]), run(&["count", "--output-mode=json"]));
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

#[test]
fn git_committed_versions_survive_edits_deletions_and_reuse() {
    let dir = tmp("git-history");
    let git = |args: &[&str]| {
        let out = Command::new("git").current_dir(&dir)
            .args(["-c","user.name=Fixture","-c","user.email=fixture@example.org","-c","commit.gpgSign=false","-c","core.hooksPath=/dev/null"])
            .args(args).output().unwrap();
        assert!(out.status.success(), "{args:?}: {}",String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    };
    git(&["init","-q"]);
    let file = dir.join("a note.md");
    let commit = || {
        git(&["add","-A"]);
        git(&["commit","-qm","fixture"]);
        git(&["rev-parse","HEAD"])
    };
    std::fs::write(&file,"one").unwrap();
    let first = commit();
    std::fs::write(&file,"two").unwrap();
    std::fs::write(dir.join("binary"),[255,0]).unwrap();
    let second = commit();
    std::fs::remove_file(&file).unwrap();
    let deleted = commit();
    let snapshot = bdp_fs::GitScope::open(dir.clone()).unwrap();
    std::fs::write(&file,"new").unwrap();
    let last = commit();
    std::fs::write(&file,"dirty").unwrap();
    let c = Client::connect("git-old",&serve(move ||snapshot));
    let id = "files/a note.md";
    let versions = c.ok("stdlib/versions",&[("ref",json!({"id":id}))]);
    assert_eq!(versions.as_array().unwrap().len(),3,"{versions}");
    assert_eq!(versions[0]["id"]["rev"],first);
    assert_eq!(versions[1]["id"]["rev"],second);
    assert_eq!(versions[2]["id"]["rev"],deleted);
    assert_eq!(versions[2]["retired"],true);
    assert!(versions[2]["body"].is_null());
    let rows = c.ok("stdlib/list",&[]);
    assert_eq!(rows.as_array().unwrap().len(),1);
    assert_eq!(rows[0]["body"]["content"],"/wA=");
    let c = Client::connect("git-new",&serve(move ||bdp_fs::GitScope::open(dir).unwrap()));
    let members = c.ok("stdlib/reflect",&[]);
    let names:Vec<_> = members.as_array().unwrap().iter().map(|m|m["body"]["memberName"].as_str().unwrap()).collect();
    assert!(names.contains(&"git/File") && names.contains(&"stdlib/versions"));
    assert!(!names.contains(&"stdlib/create"));
    let found = c.ok("stdlib/show",&[("refs",json!([{"id":id},{"id":id,"rev":first}]))]);
    assert_eq!(found["found"][0]["resource"]["id"]["rev"],last,"{found}");
    assert_eq!(found["found"][0]["resource"]["body"]["content"],"new");
    assert_eq!(found["found"][1]["resource"]["body"]["content"],"one");
    let result=c.run(&["versions",id]);
    assert!(result.status.success(),"{}",String::from_utf8_lossy(&result.stderr));
    assert_eq!(serde_json::from_slice::<Value>(&result.stdout).unwrap().as_array().unwrap().len(),4);
}
