use std::{net::TcpListener, process::Command};

#[test]
fn version_is_local_and_help_survives_unavailable_saved_target() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let home =
        std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join(uuid::Uuid::new_v4().to_string());
    std::fs::create_dir(&home).unwrap();
    std::fs::write(
        home.join("connection.json"),
        serde_json::json!({
            "store": format!("remote:{url}"), "connectedAt": "2026-12-18T00:00:00Z"
        })
        .to_string(),
    )
    .unwrap();

    // Drop discovery immediately. Offline help must remain available.
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        if let Ok((socket, _)) = listener.accept() {
            tx.send(()).unwrap();
            drop(socket);
        }
    });
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_bdp"))
            .env("BDP_HOME", &home)
            .env_remove("BDP_REMOTE")
            .args(args)
            .output()
            .unwrap()
    };
    for flag in ["--version", "-V", "--help", "-h", "help"] {
        for args in [&[flag][..], &["--remote", &url, flag][..]] {
            let result = run(args);
            assert!(result.status.success(), "{args:?}: {result:?}");
            assert!(result.stderr.is_empty());
            let text = String::from_utf8(result.stdout).unwrap();
            if matches!(flag, "--version" | "-V") {
                assert_eq!(text.trim(), concat!("bdp ", env!("CARGO_PKG_VERSION")));
            } else {
                for command in [
                    "connect",
                    "scope",
                    "create",
                    "show",
                    "list",
                    "update",
                    "delete",
                    "revisions",
                    "changes",
                    "types",
                    "operations",
                    "call",
                    "export",
                    "import",
                    "core",
                ] {
                    let n = text
                        .lines()
                        .filter(|line| {
                            line.trim_start()
                                .strip_prefix("bdp ")
                                .is_some_and(|rest| rest.split_whitespace().next() == Some(command))
                        })
                        .count();
                    assert_eq!(n, 1, "{command}");
                }
                assert!(!text.contains("bdp core show"));
                assert!(text.contains("bdp core --help") && text.contains("bdp reflected --help"));
            }
            if matches!(flag, "--version" | "-V") {
                assert!(rx.try_recv().is_err());
            }
        }
    }
    rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap();
    assert!(!run(&["reflected", "--help"]).status.success());
    std::fs::remove_dir_all(home).unwrap();
}

#[test]
fn offline_current_help() {
    let home =
        std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join(uuid::Uuid::new_v4().to_string());
    for prefix in [vec![], vec!["core"]] {
        for (name, topic) in [
            ("list", "--where"),
            ("show", "--include /id"),
            ("export", "--data-only"),
            ("delete", "--if-affected"),
            ("create", "--id-prefix"),
        ] {
            let r = Command::new(env!("CARGO_BIN_EXE_bdp"))
                .env("BDP_HOME", &home)
                .env_remove("BDP_REMOTE")
                .args(&prefix)
                .args([name, "--help"])
                .output()
                .unwrap();
            assert!(r.status.success(), "{name}: {r:?}");
            let doc = String::from_utf8(r.stdout).unwrap();
            assert!(doc.contains(topic) && !doc.contains("--select"), "{doc}");
        }
    }
    assert!(!home.exists());
}
