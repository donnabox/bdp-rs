//! The asdesired corpus, driven through the REFLECTION path (donnabox/bdp-rs#51).
//!
//! `fixtures/asdesired/members.json` is the asdesired package (gastownhall/bdp#871) lowered from
//! its generated catalog to the member beads `stdlib/reflect` answers
//! (`scripts/asdesired-fixture/gen.py`; `fixtures/asdesired/SOURCE.md` names the commits).
//! `fixtures/asdesired/cases.jsonl` is the projection corpus from donnabox/beads#392: 93 command
//! lines, each with the exact call the generated-catalog client (`asdesired-cli/bd`) makes, or its
//! refusal.
//!
//! Each case invokes the installed-style command line against a loopback scope.
//! The echo records the exact reflected operation address and arguments received.
//!
//! Every difference is listed in [`KNOWN`] with its reason and where it is tracked. A difference
//! not listed fails the test, and so does a listed one that no longer happens.

use std::path::PathBuf;
use std::process::{Command, Output};

use bdp_cli::project::Catalog;
use bdp_primitives::BdpScope;
use bdp_protocol::testing::MembersScope;
use bdp_protocol::Server;
use serde_json::{json, Map, Value};

/// The differences between the two clients, each a decision or a filed gap. `argv` as joined by
/// spaces; the reason says which client is right, or that the spec has not ruled.
const KNOWN: &[(&str, &str)] = &[
    (
        "list --priority-min P1 --priority-max 3",
        "`P1` is the generated-catalog client's spelling of asdesired's `Priority`, which it knows \
         BY NAME. Reflection serves the type structurally (an integer, 0 to 4), so a client that \
         ships no package knowledge (bdp-cli §6) has nothing that says `P1` means 1. `1` works. \
         Same class as the `convention` cases: the spec does not say how a client spells a value.",
    ),
    (
        "list --json --long",
        "bd's printing flags. G3 (`cli-printing-not-here`): a flag that only changes how a client \
         prints is not a hint and stays in that client; bdp's printing flag is `--output-mode` \
         (bdp-cli §2), so bdp refuses `--json`. Not a gap.",
    ),
];


fn fixture(name: &str) -> String {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/asdesired").join(name);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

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

fn bdp(home: &PathBuf, args: &[String]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_bdp")).arg("--output-mode=json")
        .env("BDP_HOME", home)
        .env_remove("BDP_SCOPE")
        .args(args)
        .output()
        .expect("running bdp")
}

fn ok_json(o: &Output, what: &str) -> Value {
    assert_eq!(o.status.code(), Some(0), "{what}: stderr {}", String::from_utf8_lossy(&o.stderr));
    serde_json::from_slice(&o.stdout).unwrap_or_else(|e| panic!("{what}: stdout is not JSON: {e}"))
}

/// The case's expected arguments, with a placeholder (`"<now + 2 days, RFC 3339>"`) in a
/// `convention` case matched by any string.
fn same(expected: &Value, got: &Value) -> bool {
    match (expected, got) {
        (Value::String(e), Value::String(_)) if e.starts_with('<') && e.ends_with('>') => true,
        (Value::Object(a), Value::Object(b)) => a.len() == b.len() && a.iter().all(|(k, v)| b.get(k).is_some_and(|w| same(v, w))),
        (Value::Array(a), Value::Array(b)) => a.len() == b.len() && a.iter().zip(b).all(|(v, w)| same(v, w)),
        // 1 and 1.0 are one JSON number.
        (Value::Number(a), Value::Number(b)) => a.as_f64() == b.as_f64(),
        (a, b) => a == b,
    }
}

#[test]
fn the_asdesired_corpus_projects_from_reflect_alone() {
    check_corpus("root", &[]);
}

#[test]
fn the_same_corpus_runs_under_asdesired() {
    check_corpus("asdesired", &["asdesired"]);
}

fn check_corpus(name: &str, prefix: &[&str]) {
    let members: Value = serde_json::from_str(&fixture("members.json")).unwrap();
    let url = serve(MembersScope::from_members(&members));
    let home = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("bdp-project-home-{name}-{}", std::process::id()));
    ok_json(&bdp(&home, &["connect".into(), url]), "connect");
    let run = |args: &[String]| Command::new(env!("CARGO_BIN_EXE_bdp"))
        .env("BDP_HOME", &home).env_remove("BDP_SCOPE").env("BDP_DEFAULT_TYPE", "issue/task")
        .arg("--output-mode=json").args(prefix).args(args).output().unwrap();

    let graph = home.join("graph.json");
    std::fs::write(&graph, r#"{"nodes":[],"edges":[]}"#).unwrap();
    let echo = ok_json(&run(&["create".into(), "--graph".into(), graph.display().to_string()]), "graph");
    assert_eq!(echo["operation"], "sys/packages/stdlib/createGraph");
    assert_eq!(echo["request"]["arguments"], json!([{"name":"plan","value":{"nodes":[],"edges":[]}}]));

    let signed = ok_json(&run(&["comment".into(), "bd-1".into(), "hello".into(), "--principal".into(), "urn:test".into()]), "comment");
    assert_eq!(signed["request"]["provenance"], json!({"principals":[{"id":"urn:test"}]}));
    assert!(echo["request"].get("provenance").is_none());

    let mut diffs: Vec<(String, String)> = Vec::new();
    let mut report = Vec::new();
    for line in fixture("cases.jsonl").lines().filter(|l| !l.trim().is_empty()) {
        let mut case: Value = serde_json::from_str(line).unwrap();
        // The corpus spells refs as CLI ids. Only lift fields declared ref<T>
        // or ref<T>[] in the signature. All other objects compare strictly.
        if let Some(op) = members.as_array().unwrap().iter().find(|m| m["body"]["memberName"] == case["path"]) {
            for p in op["body"]["signature"]["parameters"].as_array().unwrap() {
                let Some(v) = case["arguments"].get_mut(p["name"].as_str().unwrap()) else { continue };
                let ty = &p["type"];
                if ty["kind"] == "ref" && v.is_string() {
                    *v = json!({"id":v});
                } else if ty["kind"] == "array" && ty["element"]["kind"] == "ref" {
                    for id in v.as_array_mut().unwrap().iter_mut().filter(|x| x.is_string()) {
                        *id = json!({"id":id});
                    }
                }
            }
        }
        let argv: Vec<String> = case["argv"].as_array().unwrap().iter().map(|a| a.as_str().unwrap().to_string()).collect();
        let key = argv.join(" ");
        let wants_refusal = case["refused"] == true;
        let out = run(&argv);
        let diff = if !out.status.success() {
            assert_eq!(out.status.code(), Some(1), "{key}: {}", String::from_utf8_lossy(&out.stderr));
            let error = String::from_utf8_lossy(&out.stderr);
            if wants_refusal {
                report.push(format!("ok      {key}  -> refused: {}", error.trim()));
                None
            } else {
                Some(format!("refused ({})", error.trim()))
            }
        } else {
            let echo = ok_json(&out, &key);
            let args: Map<String, Value> = echo["request"]["arguments"].as_array().unwrap().iter()
                .map(|a| (a["name"].as_str().unwrap().to_string(), a["value"].clone())).collect();
            let arrived = Value::Object(args);
            if wants_refusal {
                Some(format!("called {} instead of refusing", echo["operation"]))
            } else if echo["operation"] != format!("sys/packages/{}", case["path"].as_str().unwrap()) {
                Some(format!("called {}; expected {}", echo["operation"], case["path"]))
            } else if !same(&case["arguments"], &arrived) {
                Some(format!("sent {arrived}; expected {}", case["arguments"]))
            } else {
                report.push(format!("ok      {key}  -> {} {arrived}", echo["operation"]));
                None
            }
        };
        if let Some(d) = diff {
            report.push(format!("DIFF    {key}  -> {d}"));
            diffs.push((key, d));
        }
    }
    for (args, expected) in [
        ("create bug --help", "sys/packages/issue/create"),
        ("help create task", "--priority"),
        ("update --help", "--claim"),
        ("dep --help", if prefix.is_empty() { "dep add" } else { "Add a dependency." }),
        ("list -h", "--status"),
        ("export --help", "sys/packages/stdlib/export"),
        ("import --help", "sys/packages/stdlib/import"),
    ] {
        let result = run(&args.split_whitespace().map(str::to_owned).collect::<Vec<_>>());
        let help = String::from_utf8_lossy(&result.stdout);
        assert!(result.status.success() && help.contains(expected), "{args}: {help} {}", String::from_utf8_lossy(&result.stderr));
    }
    let out = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}-corpus-report.txt"));
    std::fs::write(&out, report.join("\n") + "\n").unwrap();
    println!("{}\nreport: {}", report.join("\n"), out.display());

    let unexplained: Vec<&(String, String)> = diffs.iter().filter(|(k, _)| !KNOWN.iter().any(|(kk, _)| kk == k)).collect();
    let stale: Vec<&str> = KNOWN.iter().map(|(k, _)| *k).filter(|k| !diffs.iter().any(|(d, _)| d == k)).collect();
    assert!(
        unexplained.is_empty() && stale.is_empty(),
        "{} unexplained difference(s):\n{}\n{} KNOWN entr(ies) that no longer differ: {stale:?}",
        unexplained.len(),
        unexplained.iter().map(|(k, d)| format!("  {k}  -> {d}")).collect::<Vec<_>>().join("\n"),
        stale.len()
    );
}

/// Type dispatch (asdesired "At the CLI: the type is the subcommand"), on the fixture's members
/// directly: a type word picks its registered create, an issue-only flag picks `issue/update`.
#[test]
fn type_dispatch_follows_registrations() {
    let members: Value = serde_json::from_str(&fixture("members.json")).unwrap();
    let catalog = Catalog::from_members(&members).unwrap().with_default_type(Some("issue/task".into()));
    let run = |line: &str| -> Value {
        let argv: Vec<String> = line.split(' ').map(str::to_string).collect();
        match catalog.parse(&argv) {
            Ok(c) => json!({ "path": c.path, "arguments": c.arguments }),
            Err(e) => json!({ "refused": e.0 }),
        }
    };
    for (line, want) in [
        ("create Fix", json!({"path": "issue/create", "arguments": {"title": "Fix", "type": "issue/task", "priority": 2, "waitsForGate": "all-children"}})),
        ("create bug Fix -p 1", json!({"path": "issue/create", "arguments": {"title": "Fix", "type": "issue/bug", "priority": 1, "waitsForGate": "all-children"}})),
        ("create -- bug", json!({"path": "issue/create", "arguments": {"title": "bug", "type": "issue/task", "priority": 2, "waitsForGate": "all-children"}})),
        ("create Fix -t epic", json!({"path": "issue/create", "arguments": {"title": "Fix", "type": "issue/epic", "priority": 2, "waitsForGate": "all-children"}})),
        ("update bd-1 bd-2", json!({"path": "stdlib/update", "arguments": {"refs": [{"id":"bd-1"}, {"id":"bd-2"}]}})),
        ("update bd-1 --claim -p 1", json!({"path": "issue/update", "arguments": {"refs": [{"id":"bd-1"}], "claim": true, "priority": 1}})),
        ("update bd-1 --type bug", json!({"path": "issue/update", "arguments": {"refs": [{"id":"bd-1"}], "type": "issue/bug"}})),
        // asdesired "Array arguments at the CLI": a CSV comma list per argument; repeats append.
        // A positional element is whole; only flags take comma lists.
        ("update bd-1,bd-2 bd-3", json!({"path": "stdlib/update", "arguments": {"refs": [{"id":"bd-1,bd-2"}, {"id":"bd-3"}]}})),
        ("update bd-1 --add-label \"x,y\",z --add-label w", json!({"path": "issue/update", "arguments": {"refs": [{"id":"bd-1"}], "addLabel": ["x,y", "z", "w"]}})),
    ] {
        assert_eq!(run(line), want, "{line}");
    }
    assert_eq!(run("update a --due  --defer  --parent ")["arguments"], json!({
        "refs":[{"id":"a"}], "unset":[["body","dueAt"],["body","deferUntil"],["body","parent"]]
    }));
    assert_eq!(run("show a --include /body/title --omit /body/notes --expand comments")["arguments"],
        json!({"refs":[{"id":"a"}], "select":{"include":["/body/title"],"omit":["/body/notes"],"expand":["comments"]}}));
    assert_eq!(run("create bug Fix -p=1"), run("create bug Fix --priority=1"));
    assert_eq!(run("create -- --type")["arguments"]["title"], "--type");
    assert_eq!(run("create Fix --type=bug")["arguments"]["type"], "issue/bug");
    assert!(run("create bug Fix -t epic")["refused"].is_string());
    let bare = Catalog::from_members(&members).unwrap();
    let argv: Vec<String> = ["create", "Fix"].map(String::from).to_vec();
    assert!(bare.parse(&argv).unwrap_err().0.contains("needs a type"), "no defaultType refuses");
}

#[test]
fn reconnect_changes_projected_commands_and_dispatches_to_the_declared_address() {
    let home = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("bdp-switch-{}", std::process::id()));
    let members = json!([{
        "id":{"id":"sys/packages/demo/lookup"}, "type":"operation",
        "body":{"memberName":"demo/lookup","signature":{"parameters":[{
            "name":"verbose","type":{"kind":"scalar","of":"bool"}
        }]}},
        "metadata":{"extern":{"cli":{"name":"probe"}}}
    }, {
        "id":{"id":"sys/packages/demo/Item"}, "type":"beadtype",
        "body":{"memberName":"demo/Item","bodySchema":{"kind":"record","properties":[],"open":true}}
    }]);
    let url = serve(MembersScope::from_members(&members));
    ok_json(&bdp(&home, &["connect".into(), url]), "connect");
    let help = || String::from_utf8(bdp(&home, &["--help".into()]).stdout).unwrap();
    assert!(help().contains("demo/lookup"));
    assert!(help().contains("demo/Item"));
    let listing = Command::new(env!("CARGO_BIN_EXE_bdp"))
        .env("BDP_HOME", &home).env_remove("BDP_SCOPE").arg("reflect").output().unwrap();
    let text = String::from_utf8(listing.stdout).unwrap();
    assert!(text.lines().any(|s| s.starts_with("BeadType") && s.contains("demo/Item")));
    assert!(text.lines().any(|s| s.starts_with("Operation") && s.contains("demo/lookup")));
    let types = ok_json(&bdp(&home, &["reflect".into(), "--member-type".into(), "type".into()]), "types");
    assert_eq!(types[0]["body"]["bodySchema"]["kind"], "record");
    assert_eq!(types.as_array().unwrap().len(), 1);
    let result = ok_json(&bdp(&home, &["probe".into(), "--verbose".into()]), "probe");
    assert_eq!(result["operation"], "sys/packages/demo/lookup");
    assert_eq!(result["request"]["arguments"], json!([{"name":"verbose","value":true}]));

    let other = serve(bdp_inmem::InMemScope::new("other"));
    ok_json(&bdp(&home, &["connect".into(), other]), "reconnect");
    assert!(!help().contains("demo/lookup"));
    assert_eq!(bdp(&home, &["probe".into()]).status.code(), Some(1));
}

#[test]
fn reflected_members_round_trip_through_show_and_core_get() {
    let home = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("member-show-{}", std::process::id()));
    for provider in ["linear", "github"] {
        let name = format!("{provider}/Issue");
        let address = format!("sys/packages/{name}");
        let members = json!([{
            "id":{"id":address}, "type":"beadtype",
            "body":{"memberName":name,"bodySchema":{"kind":"record","properties":[],"open":true}}
        }, {
            "id":{"id":format!("sys/packages/{provider}/issue")}, "type":"operation",
            "body":{"memberName":format!("{provider}/issue"), "signature":{"parameters":[]}}
        }]);
        let url = serve(MembersScope::from_members(&members));
        let run = |args: &[&str]| ok_json(&bdp(&home, &args.iter().map(|s| s.to_string()).collect::<Vec<_>>()), args[0]);
        run(&["connect", &url]);
        let catalog = run(&["reflect"]);
        for member in catalog.as_array().unwrap() {
            let id = member["id"]["id"].as_str().unwrap();
            let short = member["body"]["memberName"].as_str().unwrap();
            let path = format!("/{id}");
            let shown = run(&["show", short, &path, id]);
            assert_eq!(shown["missing"], json!([]), "{short}: {shown}");
            for i in 0..3 {
                assert_eq!(&shown["found"][i]["resource"], member);
            }
            assert_eq!(&run(&["core", "show", id]), member);
        }
        let caps = run(&["show", "/sys/capabilities"]);
        assert_eq!(caps["found"][0]["resource"]["id"]["id"], "sys/capabilities");
        let absent = run(&["show", "sys/packages/unknown/Issue"]);
        assert_eq!(absent["missing"][0]["ref"]["id"], "sys/packages/unknown/Issue");
    }
}


#[test]
fn usage_exits_one_for_client_core_and_projected_commands() {
    let home = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("usage-{}", std::process::id()));
    let url = serve(bdp_inmem::InMemScope::new("usage"));
    ok_json(&bdp(&home, &["connect".into(), url]), "connect");
    for line in [
        "unknown", "list --unknown", "list --limit nope", "count extra",
        "core unknown", "core show", "core show a b", "core show --bad",
        "core revisions a --limit nope", "call", "pull --transport bogus",
        "list --scope", "list --output-mode invalid",
    ] {
        let args: Vec<_> = line.split_whitespace().map(str::to_owned).collect();
        let out = bdp(&home, &args);
        assert_eq!(out.status.code(), Some(1), "{line}: {}", String::from_utf8_lossy(&out.stderr));
        assert!(out.stdout.is_empty() && !out.stderr.is_empty(), "{line}");
    }
}
