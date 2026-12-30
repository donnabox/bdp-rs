#![cfg(unix)]
use std::{
    path::PathBuf,
    process::{Command, Output},
};
const BIN: &str = env!("CARGO_BIN_EXE_bdp");
struct Home(PathBuf);
impl Home {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir(&dir).unwrap();
        Self(dir)
    }
    fn cli(&self) -> Command {
        let mut c = Command::new(BIN);
        c.env_clear().env("BDP_HOME", &self.0);
        c
    }
    fn run(&self, args: &[&str]) -> Output {
        let o = self.cli().args(args).output().unwrap();
        assert!(
            o.status.success(),
            "{args:?} {}",
            String::from_utf8_lossy(&o.stderr)
        );
        o
    }
}
impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn named_child_help_list_and_ordered_reads() {
    let h = Home::new();
    for (name, endpoint) in [
        ("one", format!("pipe:'{BIN}' serve --rc7")),
        ("two", format!("stdio:'{BIN}' serve --stdio --rc7")),
    ] {
        h.run(&["remote", "add", name, &endpoint]);
        assert_eq!(
            h.run(&["-R", name, "--help"]).stdout,
            h.run(&["remote", name, "--help"]).stdout
        );
        let out = h.run(&[
            "--remote",
            name,
            "list",
            "--limit",
            "1",
            "--output-format",
            "json",
        ]);
        let rows: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(rows.as_array().unwrap().len(), 1);
    }
    let out = h.run(&[
        "show",
        "//one/sys/capabilities",
        "//two/sys/packages/core/list",
        "//one/sys/capabilities@current",
        "--output-format",
        "jsonl",
    ]);
    let ids: Vec<_> = String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap()["id"]["id"].clone())
        .collect();
    assert_eq!(
        ids,
        [
            "sys/capabilities",
            "sys/packages/core/list",
            "sys/capabilities"
        ]
    );
    let out = h
        .cli()
        .args([
            "show",
            "//one/sys/capabilities",
            "//two/missing@r1",
            "--output-format",
            "json",
        ])
        .output()
        .unwrap();
    assert!(!out.status.success() && out.stdout.is_empty());
}

#[test]
fn activation_requires_a_personal_entry_or_explicit_remote() {
    let h = Home::new();
    let marker = h.0.join("invoked");
    let endpoint = format!("pipe:/usr/bin/touch '{}'", marker.display());
    h.run(&["remote", "add", "local", &endpoint]);
    h.run(&["remote", "rename", "local", "ext"]);
    h.run(&["remote", "default", "ext"]);
    h.run(&["remote", "list"]);
    let out = h
        .cli()
        .env("BDP_REMOTE", &endpoint)
        .arg("service")
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(!h
        .cli()
        .args(["remote", "remove", "ext"])
        .status()
        .unwrap()
        .success());
    h.run(&["remote", "remove", "ext", "--force"]);
    assert!(!marker.exists());
}

#[tokio::test]
async fn named_socket() {
    let h = Home::new();
    let path = h.0.join("s");
    let listener = tokio::net::UnixListener::bind(&path).unwrap();
    let server = bdp_protocol::Server::new(bdp_inmem::InMemScope::new("uds"));
    h.run(&["remote", "add", "sock", &format!("uds:{}", path.display())]);
    let mut c = tokio::process::Command::from(h.cli());
    c.args(["-R", "sock", "service", "--output-format", "json"]);
    let out = tokio::select! {
    res=server.serve_uds(listener)=>panic!("{res:?}"),
    out=c.output()=>out.unwrap(),
    _=tokio::time::sleep(std::time::Duration::from_secs(10))=>panic!("timeout")
    };
    assert!(out.status.success(), "{:?}", out.stderr);
    let doc: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["base"], bdp_protocol::usp::UDS_BASE);
}

#[test]
fn local_aliases_share_storage_without_sending_the_launch_spec() {
    let h = Home::new();
    let root = h.0.join("test store");
    std::fs::create_dir(&root).unwrap();
    for (alias, scheme, mode) in [("ext", "pipe", ""), ("pipe", "stdio", "--stdio")] {
        let endpoint = format!(
            "{scheme}:'{BIN}' serve --store 'rust:fs:{}' --rc7 {mode}",
            root.display()
        );
        h.run(&["remote", "add", alias, &endpoint]);
    }
    h.run(&[
        "-R",
        "ext",
        "create",
        "--type",
        "note",
        "--requested-id",
        r#"{"kind":"exact","value":"foo/bar"}"#,
        "--body",
        r#"{"title":"via pipe"}"#,
        "--output-format",
        "json",
    ]);
    let out = h.run(&[
        "show",
        "//ext/foo/bar",
        "//pipe/foo/bar",
        "--output-format",
        "json",
    ]);
    let pair: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(pair[0], pair[1]);
    assert_eq!(pair[0]["body"]["title"], "via pipe");
    assert!(!String::from_utf8(out.stdout).unwrap().contains(BIN));
}

#[test]
fn public_entries_hide_private_arguments_and_track_both_placements() {
    let h = Home::new();
    let result = h.run(&[
        "remote",
        "add",
        "Dev",
        "pipe:/bin/echo private-marker",
        "--json",
    ]);
    let row: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(row["uri"], "pipe:");
    assert_eq!(row["directoryDefault"], false);
    h.run(&["connect", "Dev"]);
    assert_eq!(row["userDefault"], false);
    h.run(&["remote", "default", "Dev"]);
    for args in [vec!["remote", "show", "Dev"], vec!["remote", "list"]] {
        let row = h.run(&args);
        assert!(!String::from_utf8(row.stdout)
            .unwrap()
            .contains("private-marker"));
    }
    let output = h.run(&["remote", "remove", "Dev", "--force", "--json"]);
    let removal: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(removal["userDefault"], true);
    assert_eq!(removal["directories"].as_array().unwrap().len(), 1);
}

#[test]
fn invalid_destinations_and_untrusted_provider_inputs_are_refused() {
    let h = Home::new();
    for uri in [
        "https://example.test/a%2Fb",
        "https://example.test/a/../b",
        "https://user:secret@example.test",
        "https://example.test?access_token=secret",
    ] {
        let o = h
            .cli()
            .args(["remote", "add", "bad", uri])
            .output()
            .unwrap();
        assert!(!o.status.success());
        assert!(!String::from_utf8(o.stderr).unwrap().contains("secret"));
    }
    h.run(&["remote", "add", "west", "pipe:/bin/false"]);
    for args in [
        vec!["remote", "login", "west", "--token-env", "HOME"],
        vec!["remote", "login", "--all", "--with-token"],
        vec!["remote", "login", "west", "--device", "--browser"],
        vec!["remote", "login", "west", "--all"],
        vec![
            "remote",
            "login",
            "west",
            "--provider",
            "bearer",
            "--with-token",
        ],
        vec!["-R", "west", "remote", "whoami"],
    ] {
        assert!(!h.cli().args(args).output().unwrap().status.success());
    }
}

#[test]
fn private_provider_enumeration_does_not_launch_or_accept_network_channels() {
    use std::os::unix::fs::PermissionsExt;
    let h = Home::new();
    let path = h.0.join("authn.json");
    let marker = h.0.join("marker");
    for endpoint in [
        format!("pipe:/usr/bin/touch {}", marker.display()),
        "uds:/tmp/provider".into(),
        "https://example.test".into(),
    ] {
        let data = serde_json::json!([{"id":"work","endpoint":endpoint,"sha256":"untrusted",
            "methods":["provision"],"resources":["https://example.test"]}]);
        std::fs::write(&path, data.to_string()).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        let o = h
            .cli()
            .args(["remote", "providers", "--json"])
            .output()
            .unwrap();
        assert!(!o.status.success());
        assert!(!String::from_utf8(o.stdout).unwrap().contains("touch"));
        assert!(!marker.exists());
    }
}

#[test]
fn ambient_connection_is_independent_of_same_url_aliases() {
    let h = Home::new();
    std::fs::write(
        h.0.join("connection.json"),
        r#"{"store":"remote:http://127.0.0.1:1","connectedAt":"2026-01-01T00:00:00Z"}"#,
    )
    .unwrap();
    let out = h.run(&["remote", "whoami", "--json"]);
    let rows: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        rows,
        serde_json::json!([{"state":"unknown","loginState":"signedOut"}])
    );
    let out = h.run(&["remote", "whoami", "--all", "--json"]);
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap(),
        serde_json::json!([])
    );
}

#[test]
fn directory_selection_is_exact_and_keeps_user_and_legacy_fallbacks() {
    let h = Home::new();
    let child = h.0.join("child");
    std::fs::create_dir(&child).unwrap();
    let run = |dir: &std::path::Path, args: &[&str]| {
        let o = h.cli().current_dir(dir).args(args).output().unwrap();
        assert!(
            o.status.success(),
            "{args:?} {}",
            String::from_utf8_lossy(&o.stderr)
        );
        String::from_utf8(o.stdout).unwrap()
    };
    for name in ["Work", "work"] {
        run(&h.0, &["remote", "add", name, "pipe:/bin/false"]);
    }
    for args in [
        &["remote", "add", "More", "pipe:/bin/false", "--default"][..],
        &["remote", "default", "Work", "--local"],
        &["remote", "default", "Work", "--for", "directory"],
        &["remote", "default", "Work", "--for", "user"],
    ] {
        assert!(!h.cli().args(args).output().unwrap().status.success());
    }
    run(&h.0, &["remote", "default", "work"]);
    run(&h.0, &["connect", "Work"]);
    let show = ["connect", "--output-format=json"];
    let selected = |dir: &std::path::Path| {
        serde_json::from_str::<serde_json::Value>(&run(dir, &show)).unwrap()
    };
    assert_eq!(selected(&child)["name"], "Work");
    run(&child, &["connect", "work"]);
    assert_eq!(selected(&child)["name"], "work");
    assert_eq!(selected(&h.0)["name"], "Work");
    assert!(!h
        .cli()
        .current_dir(&child)
        .args(["connect", "missing"])
        .output()
        .unwrap()
        .status
        .success());
    assert_eq!(selected(&child)["name"], "work");
    run(&child, &["disconnect"]);
    assert_eq!(selected(&child)["name"], "Work");
    let rows: serde_json::Value =
        serde_json::from_str(&run(&h.0, &["remote", "list", "--json"])).unwrap();
    assert_eq!(rows[0]["name"], "Work");
    assert_eq!(rows[0]["directoryDefault"], true);
    assert_eq!(rows[1]["name"], "work");
    assert_eq!(rows[1]["userDefault"], true);
    let legacy = h.0.join("connection.json");
    let saved = r#"{"store":"inmem:previous","connectedAt":"now"}"#;
    std::fs::write(&legacy, saved).unwrap();
    run(&h.0, &["disconnect"]);
    assert_eq!(selected(&h.0), "inmem:previous");
    assert_eq!(std::fs::read_to_string(&legacy).unwrap(), saved);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&run(&child, &["remote", "default", "--json"]))
            .unwrap()["name"],
        "work"
    );
    std::fs::write(&legacy, "{").unwrap();
    assert!(!h
        .cli()
        .current_dir(&child)
        .arg("scope")
        .output()
        .unwrap()
        .status
        .success());
}

#[test]
fn failed_directory_target_never_falls_through_to_a_working_default() {
    let h = Home::new();
    h.run(&[
        "remote",
        "add",
        "good",
        &format!("pipe:'{BIN}' serve --rc7"),
    ]);
    h.run(&["remote", "add", "bad", "pipe:/bin/false"]);
    h.run(&["remote", "default", "good"]);
    h.run(&["connect", "bad"]);
    for args in [&["service"][..], &["list"], &["-R", "missing", "service"]] {
        assert!(!h.cli().args(args).output().unwrap().status.success());
    }
    h.run(&["-R", "good", "service"]);
    h.run(&["disconnect"]);
    h.run(&["service"]);
    h.run(&["remote", "default", "--clear"]);
}

#[test]
fn invalid_private_arguments_are_not_echoed() {
    let h = Home::new();
    for args in [
        vec!["remote", "login", "work", "--with-token=PRIVATE_MARKER"],
        vec!["remote", "login", "work", "--token", "PRIVATE_MARKER"],
        vec!["remote", "login", "PRIVATE_MARKER", "--with-token"],
        vec!["remote", "add", "work", "pipe:/bin/false", "PRIVATE_MARKER"],
    ] {
        let out = h.cli().args(args).output().unwrap();
        assert!(!out.status.success());
        assert!(!String::from_utf8_lossy(&out.stdout).contains("PRIVATE_MARKER"));
        assert!(!String::from_utf8_lossy(&out.stderr).contains("PRIVATE_MARKER"));
    }
}

#[test]
fn directory_boundaries_conflicts_and_explicit_overrides() {
    let h = Home::new();
    h.run(&[
        "remote",
        "add",
        "fallback",
        &format!("pipe:'{BIN}' serve --rc7"),
    ]);
    h.run(&["remote", "add", "broken", "pipe:/bin/false"]);
    h.run(&["remote", "default", "fallback"]);
    let run = |cwd: &std::path::Path, args: &[&str]| {
        h.cli().current_dir(cwd).args(args).output().unwrap()
    };
    assert!(run(&h.0, &["connect", "broken"]).status.success());
    let out = run(&h.0, &["connect", "http://127.0.0.1:1"]);
    assert!(!out.status.success() && String::from_utf8_lossy(&out.stderr).contains("disconnect"));
    for marker in [".git", ".beads"] {
        let nested = h.0.join(&marker[1..]);
        std::fs::create_dir(&nested).unwrap();
        assert!(!run(&nested, &["service"]).status.success());
        assert!(h
            .cli()
            .current_dir(&nested)
            .env("BDP_REMOTE", "fallback")
            .arg("service")
            .output()
            .unwrap()
            .status
            .success());
        assert!(!h
            .cli()
            .current_dir(&nested)
            .env("BDP_REMOTE", "fallback")
            .args(["-R", "broken", "service"])
            .output()
            .unwrap()
            .status
            .success());
        std::fs::create_dir(nested.join(marker)).unwrap();
        assert!(run(&nested, &["service"]).status.success());
    }
}

#[test]
fn inherited_relative_store_stays_at_its_original_root() {
    let h = Home::new();
    let child = h.0.join("nested");
    std::fs::create_dir(&child).unwrap();
    let run = |cwd: &std::path::Path, args: &[&str]| {
        let o = h.cli().current_dir(cwd).args(args).output().unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    };
    run(&h.0, &["connect", "rust:fs:store"]);
    run(&child, &["list"]);
    assert!(h.0.join("store").exists());
    assert!(!child.join("store").exists());
}

#[test]
fn simplified_help_has_no_placement_flags() {
    let h = Home::new();
    for args in [
        &["--help"][..],
        &["remote", "add", "--help"],
        &["remote", "default", "--help"],
    ] {
        let help = String::from_utf8(h.run(args).stdout).unwrap();
        for flag in ["--default", "--for ", "--local"] {
            assert!(!help.contains(flag), "{help}");
        }
    }
    h.run(&["disconnect", "--help"]);
}

#[test]
fn qualified_writes_are_single_target_and_ignore_ambient_selection() {
    let h = Home::new();
    for name in ["west", "east"] {
        let dir = h.0.join(name);
        std::fs::create_dir(&dir).unwrap();
        h.run(&[
            "remote",
            "add",
            name,
            &format!(
                "pipe:'{BIN}' serve --store 'rust:fs:{}' --rc7",
                dir.display()
            ),
        ]);
        h.run(&[
            "-R",
            name,
            "create",
            "--type",
            "note",
            "--requested-id",
            r#"{"kind":"exact","value":"folder/doc"}"#,
            "--body",
            r#"{"title":"old"}"#,
            "--json",
        ]);
    }
    let read = |name: &str| {
        let out = h
            .cli()
            .env("BDP_REMOTE", "absent")
            .args(["show", &format!("//{name}/folder/doc"), "--json"])
            .output()
            .unwrap();
        assert!(out.status.success());
        serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap()["body"]["title"].clone()
    };
    let target = "//west/folder/doc";
    let body = r#"{"kind":"replace","value":{"title":"edited"}}"#;
    for args in [
        &["-R", "east", "update", target, "--body", body][..],
        &["delete", target, "//east/folder/doc"],
        &["delete", "//west/folder/doc@missing"],
        &[
            "delete",
            "--target=//west/folder/doc",
            "--target=//east/folder/doc",
        ],
        &[
            "update",
            "--target",
            "//east/folder/doc",
            target,
            "--body",
            body,
        ],
        &["-R", "rust:inmem:", "delete", target],
    ] {
        assert!(
            !h.cli().args(args).output().unwrap().status.success(),
            "{args:?}"
        );
    }
    assert_eq!(read("west"), "old");
    assert_eq!(read("east"), "old");
    let out = h
        .cli()
        .env("BDP_REMOTE", "absent")
        .args(["update", "--body", body, target, "--json"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(read("west"), "edited");
    assert_eq!(read("east"), "old");
    h.run(&["remote", "default", "east"]);
    let out = h.run(&[
        "show",
        "--target=//west/folder/doc",
        "folder/doc",
        target,
        "--json",
    ]);
    let mixed: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(mixed[0]["body"]["title"], "edited");
    assert_eq!(mixed[1]["body"]["title"], "old");
    assert_eq!(mixed[2], mixed[0]);
    assert!(!h
        .cli()
        .args(["core", "delete", target])
        .output()
        .unwrap()
        .status
        .success());
    assert!(!h
        .cli()
        .args(["core", "delete", "//west/folder/doc@r1", "--force"])
        .output()
        .unwrap()
        .status
        .success());
    assert!(String::from_utf8(h.run(&["show", target]).stdout)
        .unwrap()
        .contains("edited"));
    h.run(&["delete", "--target=//west/folder/doc", "--json"]);
    assert!(!h
        .cli()
        .args(["show", target, "--json"])
        .output()
        .unwrap()
        .status
        .success());
    assert_eq!(read("east"), "old");
}

#[test]
fn offline_json_defaults_and_preflight_errors_are_single_public_documents() {
    use serde_json::{json, Value};
    let h = Home::new();
    let run = |args: &[&str], ok: bool| {
        let out = h
            .cli()
            .arg("remote")
            .args(args)
            .arg("--json")
            .output()
            .unwrap();
        assert_eq!(out.status.success(), ok);
        assert!(out.stderr.is_empty());
        assert!(!String::from_utf8_lossy(&out.stdout).contains("private-marker"));
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    let add = ["add", "Work", "http://127.0.0.1:1"];
    run(&add, true);
    assert_eq!(run(&add, false)["error"]["code"], "duplicate");
    assert_eq!(run(&["show", "work"], false)["error"]["code"], "missing");
    assert_eq!(
        run(&["default", "Work", "--clear"], false)["error"]["code"],
        "invalid"
    );
    assert_eq!(
        run(&["add", "Other", "https://private-marker@invalid"], false)["error"]["code"],
        "invalid"
    );
    assert_eq!(run(&["default"], true), json!({}));
    assert_eq!(run(&["default", "Work"], true), json!({"name":"Work"}));
    let refused = run(&["remove", "Work"], false);
    assert_eq!(refused["error"]["code"], "referenced");
    assert_eq!(refused["error"]["userDefault"], true);
    assert_eq!(refused["error"]["directories"], json!([]));
    assert_eq!(run(&["default", "--clear"], true), json!({}));
}

#[cfg(unix)]
fn run_credential_fixture(script: &str) {
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../scripts")
        .join(script);
    let status = std::process::Command::new("python3")
        .arg("-B")
        .arg(fixture)
        .env("BDP_TEST_BINARY", env!("CARGO_BIN_EXE_bdp"))
        .status()
        .expect("credential helper fixture needs Python 3.9+");
    assert!(status.success(), "{script}");
}

#[cfg(unix)]
#[test]
fn credential_helper_loopback() {
    run_credential_fixture("check-authn.py");
}

#[cfg(unix)]
#[test]
fn credential_ini_loopback() {
    run_credential_fixture("check-credential-ini.py");
}

#[cfg(unix)]
#[test]
fn remote_protocol_and_pins() {
    run_credential_fixture("check-remote-pins.py");
}

#[cfg(unix)]
#[test]
fn new_login_loopback() {
    run_credential_fixture("check-new-login.py");
}

#[test]
fn documented_catalog_roundtrips_https_default_port_offline() {
    use std::os::unix::fs::PermissionsExt;
    let h = Home::new();
    let path = h.0.join("authn.json");
    let docs = include_str!("../../../docs/extensions/README.md");
    let catalog = docs
        .split_once("```json\n")
        .unwrap()
        .1
        .split_once("\n```")
        .unwrap()
        .0;
    for (url, data) in [
        ("https://example.test/v-bdp", catalog.to_owned()),
        (
            "https://example.test:443/v-bdp",
            catalog.replace(":443", ""),
        ),
    ] {
        std::fs::write(&path, data).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        h.run(&["remote", "add", "Work", url]);
        let out = h.run(&["remote", "providers", "Work", "--json"]);
        let rows: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(rows[0]["eligible"], true);
        assert_eq!(rows[0]["id"], "work");
        assert!(!rows.to_string().contains("/private/"));
        h.run(&["remote", "remove", "Work"]);
    }
}

#[test]
fn personal_opt_out_is_ambient_only() {
    let h = Home::new();
    h.run(&["remote", "add", "work", "pipe:/bin/false"]);
    h.run(&["remote", "default", "work"]);
    h.run(&["connect", "work"]);
    for value in ["1", " True ", "YES"] {
        let status = h
            .cli()
            .env("BDP_NO_PERSONAL_REMOTES", value)
            .env("BDP_REMOTE", "work")
            .args(["remote", "whoami", "--json"])
            .output()
            .unwrap();
        assert!(!status.status.success());
        assert!(h
            .cli()
            .env("BDP_NO_PERSONAL_REMOTES", value)
            .args(["remote", "whoami", "work", "--json"])
            .output()
            .unwrap()
            .status
            .success());
    }
    assert!(h
        .cli()
        .env("BDP_NO_PERSONAL_REMOTES", "0")
        .args(["remote", "whoami", "--json"])
        .output()
        .unwrap()
        .status
        .success());
    std::fs::write(
        h.0.join("connection.json"),
        r#"{"store":"inmem:previous","connectedAt":"now"}"#,
    )
    .unwrap();
    std::fs::write(h.0.join("remotes.json"), "{").unwrap();
    let local = h
        .cli()
        .env("BDP_REMOTE", "work")
        .env("BDP_NO_PERSONAL_REMOTES", "yes")
        .args(["scope", "--output-format=json"])
        .output()
        .unwrap();
    assert!(local.status.success(), "{local:?}");
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&local.stdout).unwrap()["core"]["changes"]
            ["sse"],
        false
    );
}

#[test]
fn server_uses_only_local_backend_settings() {
    let home = Home::new();
    let trap = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    trap.set_nonblocking(true).unwrap();
    let url = format!("http://{}/", trap.local_addr().unwrap());
    std::fs::write(
        home.0.join("connection.json"),
        serde_json::to_vec(
            &serde_json::json!({"store":format!("remote:{url}"),"connectedAt":"now"}),
        )
        .unwrap(),
    )
    .unwrap();
    std::fs::write(home.0.join("remotes.json"), "{").unwrap();
    let run = |args: &[&str]| {
        home.cli()
            .env("BDP_REMOTE", &url)
            .env("BDP_SCOPE", &url)
            .args(args)
            .output()
            .unwrap()
    };
    for args in [["serve", "--help"], ["help", "serve"], ["serve", "-h"]] {
        let o = run(&args);
        assert!(o.status.success());
        let help = String::from_utf8(o.stdout).unwrap();
        for required in [
            "--bind",
            "--base-url",
            "--store",
            "--stdio",
            "isolated in-memory",
            "rust:inmem:",
        ] {
            assert!(help.contains(required));
        }
        for client in [
            "--scope",
            "--actor",
            "--remote",
            "--output-format",
            "--request-metadata",
        ] {
            assert!(!help.contains(client));
        }
    }
    // Binding to an occupied local port proves admission reached the listener
    // without needing a long-running child or relying on a startup timeout.
    let addr = trap.local_addr().unwrap().to_string();
    for args in [vec!["serve"], vec!["serve", "--store", "inmem:"]] {
        let mut full = args;
        full.extend(["--bind", &addr, "--base-url", &url]);
        let o = run(&full);
        assert!(!o.status.success());
        assert!(
            String::from_utf8_lossy(&o.stderr).contains("binding"),
            "{o:?}"
        );
    }
    for args in [
        vec!["-R", "Work", "serve"],
        vec!["serve", "--store", "rust:remote:localhost"],
        vec!["serve", "--scope", &url],
        vec!["--scope", "rust:inmem:", "serve"],
        vec!["--scope", &url, "scope", "--remote", "Work"],
    ] {
        let o = run(&args);
        assert_eq!(o.status.code(), Some(1), "{args:?} {o:?}");
        assert!(o.stdout.is_empty());
    }
    assert_eq!(
        trap.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[test]
fn retired_selectors_never_choose_a_destination() {
    let home = Home::new();
    let trap = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    trap.set_nonblocking(true).unwrap();
    let url = format!("http://{}/", trap.local_addr().unwrap());
    for flag in ["--scope", "--store"] {
        let inline = format!("{flag}={url}");
        for args in [
            vec![flag, &url, "scope"],
            vec!["scope", &inline],
            vec![flag, "rust:inmem:", "serve"],
        ] {
            let o = home
                .cli()
                .env("BDP_REMOTE", &url)
                .args(&args)
                .output()
                .unwrap();
            assert_eq!(o.status.code(), Some(1), "{args:?} {o:?}");
            assert!(o.stdout.is_empty());
            assert!(!String::from_utf8_lossy(&o.stderr).contains(&url));
        }
    }
    let o = home
        .cli()
        .env("BDP_SCOPE", "rust:inmem:")
        .env_remove("BDP_REMOTE")
        .args(["core", "list"])
        .output()
        .unwrap();
    assert!(!o.status.success(), "{o:?}");
    for args in [
        vec!["-R", "rust:inmem:", "core", "list"],
        vec!["core", "list", "--remote=rust:inmem:"],
        vec!["core", "list"],
    ] {
        let env = if args.len() == 2 { "rust:inmem:" } else { &url };
        let o = home
            .cli()
            .env("BDP_SCOPE", &url)
            .env("BDP_REMOTE", env)
            .args(&args)
            .output()
            .unwrap();
        assert!(o.status.success(), "{args:?} {o:?}");
    }
    assert_eq!(
        trap.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}
