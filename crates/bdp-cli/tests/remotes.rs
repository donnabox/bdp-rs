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
