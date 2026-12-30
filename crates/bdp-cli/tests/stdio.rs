//! Drive the real child, including discovery and the BdpScope boundary.
use bdp_primitives::{self as p, BdpScope};
use bdp_protocol::RemoteScope;
use bytes::Bytes;
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_bdp");

#[tokio::test]
async fn writes_pins_and_concurrent_reads_share_one_child() {
    let mut cmd = tokio::process::Command::new(BIN);
    cmd.env_clear().args(["serve", "--stdio"]);
    exercise(RemoteScope::connect_stdio(cmd).await.unwrap()).await;
}

#[cfg(unix)]
#[tokio::test]
async fn socket_pair_pins_and_concurrent_reads_share_one_child() {
    let mut cmd = tokio::process::Command::new(BIN);
    cmd.env_clear().arg("serve");
    exercise(RemoteScope::connect_usp(cmd).await.unwrap()).await;
}

async fn exercise(scope: RemoteScope) {
    let id = p::ResourceId::head(p::Scope::This, p::Id("note-1".into()));
    let body = |value: &'static [u8]| p::CreateBody {
        authority: Some(p::ResourceId::head(
            p::Scope::This,
            p::Id("pkg:test".into()),
        )),
        r#type: p::Kind("issue/task".into()),
        body: p::RawJson(Bytes::from_static(value)),
        metadata: None,
    };
    let old = scope
        .put(id.clone(), body(br#"{"n":1}"#), p::Guards::default())
        .await
        .unwrap()
        .value
        .unwrap();
    assert!(old.rev.is_some());
    scope
        .put(id.clone(), body(br#"{"n":2}"#), p::Guards::default())
        .await
        .unwrap();
    let (a, b) = tokio::join!(scope.get(&old, None), scope.get(&id, None));
    assert_eq!(a.unwrap().value.unwrap().body.0.as_ref(), br#"{"n":1}"#);
    assert_eq!(b.unwrap().value.unwrap().body.0.as_ref(), br#"{"n":2}"#);
    scope.close().await.unwrap();
}

#[test]
fn native_and_reflected_commands_ignore_ambient_scope() {
    for (verb, expected) in [
        ("service", "http://stdio.invalid/"),
        ("list", "sys/capabilities"),
        ("show", "sys/capabilities"),
    ] {
        let mut cmd = Command::new(BIN);
        cmd.env("BDP_REMOTE", "rust:inmem:").args([
            "--remote",
            &format!("stdio:'{BIN}' serve --stdio --rc7"),
            "--output-format",
            "json",
            verb,
        ]);
        if verb == "show" {
            cmd.arg("sys/capabilities");
        }
        let out = cmd.output().unwrap();
        assert!(
            out.status.success(),
            "{verb}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert!(json.to_string().contains(expected), "{json}");
    }
}

#[test]
fn refuses_ambiguous_activation() {
    for args in [
        vec!["--remote", "stdio:/bin/false", "--store", "inmem:", "list"],
        vec!["--remote", "stdio:relative", "service"],
        vec!["--remote", "stdio:'unfinished", "list"],
        vec!["serve", "--stdio", "--bind", "127.0.0.1:0"],
    ] {
        let expected = if args.contains(&"--store") {
            "unexpected option --store"
        } else {
            "stdio"
        };
        let out = Command::new(BIN).args(args).output().unwrap();
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains(expected),
            "{out:?}"
        );
    }
}

#[tokio::test]
async fn early_exit_is_a_transport_error() {
    let mut cmd = tokio::process::Command::new(BIN);
    cmd.env_clear().arg("--version");
    let err = RemoteScope::connect_stdio(cmd).await.err().unwrap();
    assert!(
        matches!(err, p::BdpError::Backend(ref msg) if msg.contains("child HTTP/2")),
        "{err:?}"
    );
}

#[cfg(unix)]
#[test]
fn pipe_keeps_noisy_stdout_and_stdin_off_the_wire() {
    use std::io::Write;
    use std::process::Stdio;
    // A deliberately noisy provider reads a line, checks literal argv and
    // execs the real server. Only this fixture explicitly asks for a shell.
    let endpoint = format!(
        r#"pipe:/bin/sh -c 'read line && echo "banner $line $1" && exec "$2" serve --rc7' fixture "two words" "{BIN}""#
    );
    let mut child = Command::new(BIN)
        .args([
            "--remote",
            &endpoint,
            "--output-format",
            "json",
            "show",
            "sys/capabilities",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(b"hello\n").unwrap();
    let out = child.wait_with_output().unwrap();
    let diagnostics = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{diagnostics}");
    assert!(
        diagnostics.contains("banner hello two words"),
        "{diagnostics}"
    );
    let doc: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["id"]["id"], "sys/capabilities");
}

#[cfg(unix)]
#[test]
fn rejects_invalid_inherited_descriptor() {
    for fd in ["0", "1", "2", "garbage", "9999999"] {
        let out = Command::new(BIN)
            .env("BDP_USP_FD", fd)
            .arg("serve")
            .output()
            .unwrap();
        assert!(!out.status.success());
        assert!(String::from_utf8_lossy(&out.stderr).contains("BDP_USP_FD"));
    }
}

#[cfg(unix)]
#[tokio::test]
async fn uds_attaches_to_existing_listener() {
    let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().simple().to_string());
    std::os::unix::fs::DirBuilderExt::mode(&mut std::fs::DirBuilder::new(), 0o700)
        .create(&dir)
        .unwrap();
    let path = dir.join("s");
    let listener = tokio::net::UnixListener::bind(&path).unwrap();
    let server = bdp_protocol::Server::new(bdp_inmem::InMemScope::new("uds"));
    let mut cmd = tokio::process::Command::new(BIN);
    cmd.args([
        "--remote",
        &format!("uds:{}", path.display()),
        "service",
        "--output-format",
        "json",
    ]);
    let out = tokio::select! {
        res=server.serve_uds(listener)=>panic!("{res:?}"),
        out=cmd.output()=>out.unwrap(),
        _=tokio::time::sleep(std::time::Duration::from_secs(10))=>panic!("UDS timed out")
    };
    std::fs::remove_file(&path).unwrap();
    std::fs::remove_dir(dir).unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let doc: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["base"], bdp_protocol::usp::UDS_BASE);
}

#[test]
fn prototype_spelling_reports_the_replacement() {
    let out = Command::new(BIN)
        .args(["--remote", "usp:/unused", "service"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("use pipe:"));
}

#[cfg(unix)]
#[test]
fn pipe_is_only_activated_explicitly() {
    let scope = format!("pipe:'{BIN}' serve");
    let out = Command::new(BIN)
        .env("BDP_REMOTE", scope)
        .arg("service")
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("explicit selection"));
    for scope in ["pipe:3", "pipe:relative --flag", "uds:relative"] {
        let out = Command::new(BIN)
            .args(["--remote", scope, "service"])
            .output()
            .unwrap();
        assert!(!out.status.success());
        assert!(String::from_utf8_lossy(&out.stderr).contains("absolute"));
    }
}
