//! Identify installed Stdlib query bindings. Lumen owns text-to-QueryExpr conversion.
#[cfg(not(bdp_lumen))]
pub fn lower(_: &str) -> Result<Value, String> {
    Err("Lumen expressions require the Lumen client build".into())
}
#[cfg(bdp_lumen)]
pub use lumen_bdp::query::from_source as lower;
#[cfg(all(test, bdp_lumen))]
use serde_json::json;
use serde_json::Value;

#[cfg(bdp_lumen)]
pub fn installed(body: &Value) -> bool {
    let authority = &body["packageAuthority"];
    matches!(body["memberName"].as_str(), Some("query" | "stdlib/query"))
        && authority["scope"] == "uri"
        && authority["id"] == "https://pkg.gastownhall.dev/stdlib"
        && body["signature"]["parameters"]
            .as_array()
            .is_some_and(|params| {
                params.iter().any(|p| {
                    if p["name"] != "where" || p["type"]["kind"] != "json-type" {
                        return false;
                    }
                    let schema = &p["type"]["jsonSchema"];
                    schema["kind"] == "inline"
                        && schema["text"]
                            .as_str()
                            .and_then(|s| serde_json::from_str::<Value>(s).ok())
                            .is_some_and(|root| root["$ref"] == "#/$defs/stdlib.QueryExpr")
                })
            })
}

#[cfg(bdp_lumen)]
#[test]
fn matches_prototype() {
    let cases: Vec<Value> =
        serde_json::from_str(include_str!("../tests/fixtures/query-client.json")).unwrap();
    assert_eq!(cases.len(), 18);
    for case in cases {
        let source = case["source"].as_str().unwrap();
        let actual = lower(source);
        if let Some(expected) = case.get("where") {
            assert_eq!(actual.as_ref().unwrap(), expected, "{source}")
        } else {
            assert!(actual.is_err(), "{source}: {actual:?}")
        }
    }
}

#[cfg(bdp_lumen)]
#[test]
fn access_syntax_does_not_change_query_path_semantics() {
    for source in [
        "body.items[0].name == null",
        "body.items.0.name == null",
        "body?.items?.[0] == null",
        "body?.items == null",
        "body.items?.[\"key\"] == null",
        "body.items[body.key] == null",
        "body.active == true && has(body.items[0])",
    ] {
        assert!(lower(source).is_err(), "{source}");
    }
    let tree = lower(r#"body.items["0"].name == null"#).unwrap();
    assert_eq!(
        tree["condition"]["field"],
        json!(["body", "items", "0", "name"])
    );
}

#[cfg(bdp_lumen)]
#[test]
fn query_roots_follow_lumen_bdp() {
    assert_eq!(
        lower("has(retired)").unwrap(),
        json!({"kind":"cond","condition":{"kind":"has","field":["retired"]}})
    );
    assert!(lower("has(computed.current)").is_err());
}
