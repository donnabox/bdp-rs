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
            "--output-mode",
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
        "--output-mode",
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
            "--output-mode",
            "json",
        ])
        .output()
        .unwrap();
    assert!(!out.status.success() && out.stdout.is_empty());
}

#[test]
fn activation_requires_a_personal_entry_or_explicit_scope() {
    let h = Home::new();
    let marker = h.0.join("invoked");
    let endpoint = format!("pipe:/usr/bin/touch '{}'", marker.display());
    h.run(&["remote", "add", "local", &endpoint]);
    h.run(&["remote", "rename", "local", "ext"]);
    h.run(&["remote", "default", "ext"]);
    h.run(&["remote", "list"]);
    for key in ["BDP_REMOTE", "BDP_SCOPE"] {
        let out = h.cli().env(key, &endpoint).arg("service").output().unwrap();
        assert!(!out.status.success());
    }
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
    c.args(["-R", "sock", "service", "--output-mode", "json"]);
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
            "{scheme}:'{BIN}' --scope 'rust:fs:{}' serve --rc7 {mode}",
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
        "--output-mode",
        "json",
    ]);
    let out = h.run(&[
        "show",
        "//ext/foo/bar",
        "//pipe/foo/bar",
        "--output-mode",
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
        "--default",
        "directory",
        "--json",
    ]);
    let row: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(row["uri"], "pipe:");
    assert_eq!(row["directoryDefault"], true);
    assert_eq!(row["userDefault"], false);
    h.run(&["remote", "default", "Dev", "--for", "user"]);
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
        assert_eq!(o.status.success(), endpoint.starts_with("pipe:"));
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
    assert_eq!(rows, serde_json::json!([{"state":"unknown"}]));
    let out = h.run(&["remote", "whoami", "--all", "--json"]);
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap(),
        serde_json::json!([])
    );
}

#[test]
fn directory_selection_is_exact_and_does_not_replace_a_connection() {
    let h = Home::new();
    let child = h.0.join("child");
    std::fs::create_dir(&child).unwrap();
    for name in ["Work", "work"] {
        h.run(&["remote", "add", name, "pipe:/bin/false"]);
    }
    let run = |dir: &std::path::Path, args: &[&str]| {
        h.cli().current_dir(dir).args(args).output().unwrap()
    };
    assert!(
        run(&h.0, &["remote", "default", "Work", "--for", "directory"])
            .status
            .success()
    );
    let clear = [
        "remote",
        "default",
        "--clear",
        "--for",
        "directory",
        "--json",
    ];
    let result = run(&child, &clear);
    assert!(result.status.success());
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&result.stdout).unwrap(),
        serde_json::json!({"placement":"directory"})
    );
    let list = run(&h.0, &["remote", "list", "--json"]);
    let rows: serde_json::Value = serde_json::from_slice(&list.stdout).unwrap();
    assert_eq!(rows[0]["name"], "Work");
    assert_eq!(rows[0]["directoryDefault"], true);
    assert_eq!(rows[1]["name"], "work");
    assert_eq!(rows[1]["directoryDefault"], false);
    std::fs::write(
        h.0.join("connection.json"),
        r#"{"store":"remote:http://127.0.0.1:1","connectedAt":"now"}"#,
    )
    .unwrap();
    for args in [
        &clear[..],
        &["remote", "default", "work", "--for", "directory"],
        &[
            "remote",
            "add",
            "More",
            "pipe:/bin/false",
            "--default",
            "directory",
        ],
    ] {
        let out = run(&child, args);
        assert!(!out.status.success());
        assert!(String::from_utf8_lossy(&out.stderr).contains("connect --clear"));
    }
    assert!(!run(&child, &["remote", "show", "More"]).status.success());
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
