//! Exercise generated help through the binary and the HTTP reflection binding.
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use bdp_primitives as p;
use bdp_protocol::{Server, testing::MembersScope};
use serde_json::{Value, json};

// The binding answers reflect itself. Any call that reaches the provider
// would mean asking for help executed a package operation.
struct HelpScope {
    members: MembersScope,
    calls: Arc<AtomicUsize>,
}

impl p::BdpScope for HelpScope {
    fn capabilities(&self) -> Vec<p::PrimitiveCapabilities> { self.members.capabilities() }
    fn scope_capabilities(&self) -> p::ScopeCapabilities { self.members.scope_capabilities() }
    fn operations(&self) -> Vec<p::OperationDecl> { self.members.operations() }
    fn types(&self) -> Vec<p::TypeDecl> { self.members.types() }

    async fn get(&self, id: &p::ResourceId, selector: Option<&p::Selector>) -> Result<p::BdpResult<p::Resource>, p::BdpError> {
        self.members.get(id, selector).await
    }

    async fn call(&self, op: &p::ResourceId, _: p::Request) -> Result<p::BdpResult<p::CallReply>, p::BdpError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if op.id.0.ends_with("/cancelTest") {
            return Ok(p::BdpResult::ok(p::CallReply::bare(p::Outcome::Canceled)));
        }
        Err(p::BdpError::NotFound(op.clone()))
    }
}

async fn serve(members: Value, calls: &Arc<AtomicUsize>) -> String {
    let scope = HelpScope { members: MembersScope::from_members(&members), calls: calls.clone() };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { Server::new(scope).serve(listener).await.unwrap() });
    url
}

fn help(url: &str, words: &str) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_bdp"))
        .env("BDP_REMOTE", url)
        .env_remove("BDP_DEFAULT_TYPE")
        .arg("asdesired")
        .args(words.split_whitespace())
        .output().unwrap();
    assert!(out.status.success(), "bdp asdesired {words}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).unwrap()
}

fn contains(page: &str, fields: &[&str]) {
    for field in fields {
        let found = if field.starts_with('-') {
            page.split_whitespace().any(|word| word.trim_end_matches(',') == *field)
        } else {
            page.contains(field)
        };
        assert!(found, "missing {field:?} in\n{page}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn native_inline_scope_is_supplied_by_the_connection() {
    use bdp_cli::project::Catalog;
    let calls = Arc::new(AtomicUsize::new(0));
    let members = json!([{
        "id":{"id":"sys/packages/sample/search"}, "type":"operation",
        "body":{"memberName":"search", "signature":{"parameters":[
            {"name":"scope", "required":true, "type":{"kind":"union","options":[
                {"kind":"literal","value":null},
                {"kind":"scalar","of":"string","constraints":{"format":"uri"}},
                {"kind":"literal","value":"uri"}
            ]}},
            {"name":"text", "required":true, "type":{"kind":"scalar","of":"string"},
             "metadata":{"extern":{"cli":{"positional":0}}}}
        ]}}
    }]);
    let url = serve(members.clone(), &calls).await;
    let page = help(&url, "search --help");
    assert!(!page.contains("--scope"), "{page}");
    assert_eq!(page.matches("--remote").count(), 1, "{page}");
    assert!(page.contains("-R, --remote <TARGET>") && page.contains("search <text>"), "{page}");
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    let args = ["search".into(), "example".into()];
    let catalog = Catalog::from_members(&members).unwrap();
    let call = catalog.parse(&args).unwrap();
    assert_eq!(Value::Object(call.arguments), json!({"text":"example","scope":null}));

    let mut domain = members;
    domain[0]["body"]["signature"]["parameters"][0]["type"]["options"][2]["value"] = json!("other");
    let catalog = Catalog::from_members(&domain).unwrap();
    assert!(catalog.parse(&args).unwrap_err().to_string().contains("scope"));
}

#[test]
fn relationship_types_appear_in_generated_type_help() {
    use bdp_cli::project::Catalog;
    let members = json!([
        {"id":{"id":"sys/packages/stdlib/create"}, "type":"operation",
         "body":{"memberName":"create","signature":{"parameters":[]}}},
        {"id":{"id":"sys/packages/sample/blocks"}, "type":"beadtype/relationship-type",
         "body":{"memberName":"blocks","bodySchema":{"kind":"record","properties":[]}}}
    ]);
    let catalog = Catalog::from_members(&members).unwrap();
    let page = catalog.surface_help(&["create".into()]).unwrap();
    contains(&page, &["Types:", "sample/blocks"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn help_walks_the_reflected_command_tree_without_invoking_it() {
    let calls = Arc::new(AtomicUsize::new(0));
    let members = serde_json::from_str(include_str!("fixtures/asdesired/members.json")).unwrap();
    let url = serve(members, &calls).await;
    let root = help(&url, "--help");
    let alias = Command::new(env!("CARGO_BIN_EXE_bdp")).env("BDP_REMOTE", &url)
        .args(["reflected", "--help"]).output().unwrap();
    assert!(alias.status.success());
    assert_eq!(String::from_utf8(alias.stdout).unwrap(), root.replace("bdp asdesired", "bdp reflected"));
    contains(&root, &["bdp asdesired", "dep", "list", "Show resources.", "-R", "--remote", "--output-format"]);
    assert!(!root.contains("--scope"), "{root}");
    assert!(!root.contains("create-issue"), "hidden command in\n{root}");

    let group = help(&url, "dep --help");
    contains(&group, &["bdp asdesired dep", "add", "Add a dependency.", "remove", "Remove a dependency."]);
    let add = help(&url, "dep add --help");
    assert_eq!(add, help(&url, "help dep add"));
    contains(&add, &[
        "bdp asdesired dep add <source> <target>", "Add a dependency.",
        "--blocked-by", "--depends-on", "-t", "--type", "blocks", "--principal", "--output-format",
    ]);
    contains(&help(&url, "dep rm -h"), &["dep remove", "dep rm", "Remove a dependency."]);
    contains(&help(&url, "list --help"), &["-n", "--limit", "default 50", "--status"]);
    contains(&help(&url, "close --help"), &["--reason-file", "--resolution", "-r", "--reason"]);
    contains(&help(&url, "create --help"), &["--graph"]);
    let typed = help(&url, "create bug --help");
    contains(&typed, &["create bug [<title>]", "--body-file", "-d", "--description", "-p", "--priority", "default 2"]);
    assert!(!typed.contains("--defer"), "hidden flag in\n{typed}");
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn the_same_operation_can_advertise_different_help_at_each_endpoint() {
    let calls = Arc::new(AtomicUsize::new(0));
    let declaration = |flag: &str, short: &str, default: u32| json!([{
        "id":{"id":"sys/packages/sample/lookup"}, "type":"operation",
        "metadata":{"extern":{"cli":{"name":"stock inspect","aliases":["/stock/check"]}}},
        "body":{"memberName":"sample/lookup", "about":"Inspect a bin.", "signature":{"parameters":[
            {"name":"bin", "type":{"kind":"scalar","of":"string"}, "required":true,
             "metadata":{"extern":{"cli":{"positional":0}}}},
            {"name":"depth", "type":{"kind":"scalar","of":"integer"}, "about":"Bins to inspect.",
             "metadata":{"extern":{"cli":{"flag":flag,"short":short,"default":default}}}},
            {"name":"internalOnly", "type":{"kind":"scalar","of":"bool"},
             "metadata":{"extern":{"cli":{"hidden":true}}}}
        ]}}
    }]);
    let first = serve(declaration("levels", "l", 17), &calls).await;
    let second = serve(declaration("steps", "s", 23), &calls).await;
    contains(&help(&first, "--help"), &["stock"]);
    let before = help(&first, "stock inspect --help");
    contains(&before, &["bdp asdesired stock inspect <bin>", "Inspect a bin.", "--levels", "-l", "17", "Bins to inspect."]);
    assert!(!before.contains("--steps") && !before.contains("--internal-only"));
    let after = help(&second, "help stock check");
    contains(&after, &["stock inspect", "stock check", "--steps", "-s", "23"]);
    assert!(!after.contains("--levels") && !after.contains("--internal-only"));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

/// Exercise every declared route, including hidden commands, independently
/// of which commands the root listing happens to contain.
#[test]
fn every_signature_has_a_help_page_and_every_visible_command_is_reachable() {
    use bdp_cli::project::{Catalog, dashed, derived_words};
    use std::collections::{BTreeMap, BTreeSet};

    let members: Value = serde_json::from_str(include_str!("fixtures/asdesired/members.json")).unwrap();
    let catalog = Catalog::from_members(&members).unwrap();
    let ops = members.as_array().unwrap().iter().filter(|m| m["type"] == "operation");
    let mut groups = BTreeMap::<Vec<String>, BTreeSet<String>>::new();
    for m in ops {
        let path = m["body"]["memberName"].as_str().unwrap();
        let hints = &m["metadata"]["extern"]["cli"];
        let mode = &hints["modeOf"];
        let words = if let Some(parent) = mode["of"].as_str() {
            let mut parent = derived_words(parent);
            parent.push(format!("--{}", mode["flag"].as_str().unwrap()));
            parent
        } else if let Some(name) = hints["name"].as_str() {
            name.split_whitespace().map(str::to_owned).collect()
        } else {
            derived_words(path)
        };
        if hints["hidden"] != true && mode.is_null() {
            for i in 0..words.len() {
                groups.entry(words[..i].to_vec()).or_default().insert(words[i].clone());
            }
        }
        let page = catalog.surface_help(&words).unwrap();
        let address = m["id"]["id"].as_str().unwrap();
        contains(&page, &[address]);
        for alias in hints["aliases"].as_array().into_iter().flatten() {
            let alias: Vec<_> = alias.as_str().unwrap().trim_matches('/').split('/').map(str::to_owned).collect();
            contains(&catalog.surface_help(&alias).unwrap(), &[address]);
        }
        let flags: BTreeSet<_> = page.lines().filter_map(|line| {
            line.split_whitespace().take(2).find_map(|word| word.strip_prefix("--"))
        }).collect();
        for param in m["body"]["signature"]["parameters"].as_array().unwrap() {
            let cli = &param["metadata"]["extern"]["cli"];
            let name = dashed(param["name"].as_str().unwrap());
            if cli["hidden"] == true || !cli["filters"].is_null() || param["metadata"]["lumen"]["type"] == "Scope" {
                continue;
            }
            if !cli["positional"].is_null() {
                contains(&page, &[&format!("<{name}>")]);
            }
            if cli["flag"].is_string() || (cli["positional"].is_null() && cli["source"].is_null()) {
                let flag = cli["flag"].as_str().unwrap_or(&name);
                assert!(flags.contains(flag), "{path} missing --{flag}");
            }
            for extra in cli["aliases"].as_array().into_iter().flatten().chain(cli["source"].get("file")) {
                assert!(flags.contains(extra.as_str().unwrap()), "{path} missing flag {extra}");
            }
        }
    }
    for (group, expected) in groups {
        let help = catalog.surface_help(&group).unwrap();
        let commands = help.split_once("Available Commands:\n").unwrap().1.split("\n\n").next().unwrap();
        let actual = commands.lines().map(|row| row.split_whitespace().next().unwrap().to_owned()).collect::<BTreeSet<_>>();
        assert_eq!(actual, expected, "{group:?}");
    }
}

#[test]
fn create_accepts_an_ad_hoc_positional_type_without_a_type_catalog() {
    use bdp_cli::project::Catalog;
    let members = json!([{
        "id":{"id":"sys/packages/stdlib/create"}, "type":"operation",
        "body":{"memberName":"create","signature":{"parameters":[
            {"name":"type","required":true,"type":{"kind":"scalar","of":"string"},
             "metadata":{"extern":{"cli":{"positional":0}}}}
        ]}}
    }]);
    let catalog = Catalog::from_members(&members).unwrap();
    let call = catalog.parse(&["create".into(), "note".into()]).unwrap();
    assert_eq!(call.arguments["type"], "note");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn projected_cancellation_is_terminal_and_problems_are_json() {
    let calls = Arc::new(AtomicUsize::new(0));
    let members: Vec<_> = ["cancelTest", "missing"].iter().map(|name| json!({
        "id":{"id":format!("sys/packages/sample/{name}")},"type":"operation",
        "body":{"memberName":name,"signature":{"parameters":[]}}
    })).collect();
    let url = serve(Value::Array(members), &calls).await;
    for (command, exit) in [("cancel-test", 0), ("missing", 4)] {
        let out = Command::new(env!("CARGO_BIN_EXE_bdp")).env("BDP_REMOTE", &url)
            .args(["reflected", command, "--json"]).output().unwrap();
        assert_eq!(out.status.code(), Some(exit), "{}", String::from_utf8_lossy(&out.stderr));
        let body: Value = serde_json::from_slice(&out.stdout).unwrap();
        if exit == 0 {
            assert_eq!(body["outcome"]["kind"], "canceled");
            assert!(out.stderr.is_empty());
        } else {
            assert_eq!(body["code"], "resource-not-found");
        }
    }
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}
