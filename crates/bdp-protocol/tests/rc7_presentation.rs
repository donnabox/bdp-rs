use bdp_inmem::InMemScope;
use bdp_primitives::{RawJson, TypeDecl};
use bdp_protocol::{
    http::{HttpRequest, HttpResponse},
    Server,
};
use serde_json::{json, Value};

fn member(address: &str, flag: &str) -> TypeDecl {
    TypeDecl {
        address: Some(address.into()),
        package_authority: None,
        member_name: "Same [title]".into(),
        about: Some("Brief\n# [evil](https://example.invalid)".into()),
        is_abstract: None,
        refines: None,
        body_schema: RawJson("{}".into()),
        metadata: Some(RawJson(json!({"rc7":{(flag):true}}).to_string().into())),
    }
}
async fn get(s: &Server<InMemScope>, path: &str, accepts: &[&str]) -> HttpResponse {
    s.handle(HttpRequest {
        method: "GET".into(),
        raw_path: path.into(),
        path: path.into(),
        query: Default::default(),
        headers: accepts
            .iter()
            .map(|v| ("accept".into(), v.to_string()))
            .collect(),
        body: vec![],
    })
    .await
}

#[tokio::test]
async fn indexes_only_link_visible_installations_by_actual_address() {
    let s = Server::new(InMemScope::new("test").with_types(vec![
        member("sys/packages/a/one #é", "visible"),
        member("other/b/two", "visible"),
        member("sys/packages/a/secret", "hidden"),
        member("sys/packages/a/scratch", "transient"),
    ]))
    .with_rc7(true)
    .with_public_base("https://host/x/y/");
    let path = "/x/y/-/types";
    let md = String::from_utf8(get(&s, path, &[]).await.body).unwrap();
    assert_eq!(md.matches(r"Same \[title\]").count(), 2);
    assert!(!md.contains("[evil]("));
    assert!(!md.contains("\n# ["));
    for addr in ["sys/packages/a/one%20%23%C3%A9", "other/b/two"] {
        assert!(md.contains(&format!("(https://host/x/y/{addr})")));
        assert_eq!(get(&s, &format!("/x/y/{addr}"), &[]).await.status, 200);
    }
    for addr in ["secret", "scratch"] {
        assert_eq!(
            get(&s, &format!("/sys/packages/a/{addr}"), &[])
                .await
                .status,
            404
        )
    }
    for media in ["text/markdown", "application/json", "application/jsonl"] {
        let r = get(&s, path, &[media]).await;
        let text = String::from_utf8(r.body).unwrap();
        assert!(!text.contains("secret") && !text.contains("scratch"));
    }
    let r = get(
        &s,
        path,
        &["application/*;q=0.9,application/json;q=0", "text/*;q=0.1"],
    )
    .await;
    assert_eq!(r.header_value("Content-Type"), Some("application/jsonl"));
    let rows: Vec<Value> = String::from_utf8(r.body)
        .unwrap()
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    assert_eq!(
        rows.iter()
            .filter(|r| r["body"]["memberName"] == "Same [title]")
            .count(),
        2
    );
}

#[tokio::test]
async fn only_absence_selects_default_and_denials_are_not_markdown() {
    let s = Server::new(InMemScope::new("test"))
        .with_rc7(true)
        .with_discovery_experiment(false, true);
    for path in ["/-/types", "/-/operations"] {
        let md = get(&s, path, &[]).await;
        assert!(String::from_utf8(md.body).unwrap().contains("No installed"));
        assert_eq!(get(&s, path, &["*/*"]).await.body, b"[]");
        assert_eq!(get(&s, path, &["application/jsonl"]).await.body, b"");
        for range in ["*/*;q=0", "text/markdown;q=0,application/*;q=0,*/*", ""] {
            let refused = get(&s, path, &[range]).await;
            assert_eq!(refused.status, 406);
            assert_eq!(refused.header_value("Vary"), Some("Accept"));
        }
    }
    let missing = get(&s, "/missing", &[]).await;
    assert_eq!(missing.status, 404);
    assert_eq!(
        missing.header_value("Content-Type"),
        Some("application/problem+json")
    );
}
