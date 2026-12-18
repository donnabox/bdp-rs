use std::{net::TcpListener, process::Command};

#[test]
fn root_help_and_version_are_local() {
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

    // Drop any attempted connection immediately so a regression cannot hang.
    // Finish with a positive control proving reflected help still uses the service.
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
            .env_remove("BDP_SCOPE")
            .args(args)
            .output()
            .unwrap()
    };
    for flag in ["--help", "-h", "help", "--version", "-V"] {
        for args in [&[flag][..], &["--scope", &url, flag][..]] {
            let result = run(args);
            assert!(result.status.success(), "{args:?}: {result:?}");
            assert!(result.stderr.is_empty());
            let text = String::from_utf8(result.stdout).unwrap();
            if matches!(flag, "--version" | "-V") {
                assert_eq!(text.trim(), concat!("bdp ", env!("CARGO_PKG_VERSION")));
            } else {
                assert!(text.contains("bdp core --help") && text.contains("bdp reflected --help"));
            }
            assert!(rx.try_recv().is_err());
        }
    }
    assert!(!run(&["reflected", "--help"]).status.success());
    rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap();
    std::fs::remove_dir_all(home).unwrap();
}
