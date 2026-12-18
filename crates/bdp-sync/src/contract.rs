//! Pinned Issue 0.2.3 declarations shared by experimental endpoints.
use bdp_primitives::*;
use serde_json::{json, Value};
pub const REVISION: &str = "7d581486a0f4aea5fe69a1b78128886891479a3e";
pub fn schema(v: Value) -> RawJson {
    RawJson(
        json!({"kind":"json-type","jsonSchema":{"kind":"inline","text":v.to_string()}})
            .to_string()
            .into(),
    )
}
pub fn operations(prefix: &str, limits_for: impl Fn(&str) -> Value) -> Vec<OperationDecl> {
    let reference = json!({"type":"object","properties":{"id":{"type":"string","minLength":1}},"required":["id"],"additionalProperties":false});
    let mut fields =
        json!({"type":"object","additionalProperties":false,"properties":field_properties()});
    let deps = json!({"type":"array","uniqueItems":true,"items":{"type":"object","required":["kind","direction","peer"],"additionalProperties":false,"properties":{"kind":{"enum":["Blocks","ParentChild","Related","Duplicates"]},"direction":{"enum":["incoming","outgoing"]},"peer":reference}}});
    let mut read_fields = fields.clone();
    read_fields["required"] = json!(["title", "description", "status"]);
    let mut resolved = reference.clone();
    resolved["properties"]["rev"] = json!({"type":"string","minLength":1});
    let issue = json!({"type":"object","additionalProperties":false,"required":["ref","fields"],"properties":{
 "ref":resolved,"updatedAt":{"type":"string"},"fields":read_fields,"dependencies":deps,"url":{"type":"string"},"identifier":{"type":"string"}}});
    let mut create_fields = fields.clone();
    create_fields["required"] = json!(["title"]);
    fields["minProperties"] = json!(1);
    let mut ops = vec![];
    for (name, args) in [
        ("fetchIssue", vec![("target", reference.clone(), true)]),
        (
            "fetchIssues",
            vec![("since", json!({"type":"string"}), false)],
        ),
        (
            "createIssue",
            vec![
                ("fields", create_fields, true),
                ("dependencies", deps.clone(), false),
            ],
        ),
        (
            "updateIssue",
            vec![
                ("target", reference, true),
                ("fields", fields, false),
                ("addDependencies", deps.clone(), false),
                ("removeDependencies", deps, false),
                ("ifRevision", json!({"type":"string"}), false),
            ],
        ),
    ] {
        let limits = limits_for(name);
        ops.push(OperationDecl {
            package_authority: Some(ResourceId {
                scope: Scope::Web,
                id: Id("https://pkg.gastownhall.dev/issue".into()),
                rev: Some(Rev(REVISION.into())),
            }),
            member_name: format!("sync/{name}"),
            address: Some(format!("{prefix}{name}")),
            parameters: args
                .into_iter()
                .map(|(key, ty, req)| ParameterDecl {
                    name: key.into(),
                    ty: schema(ty),
                    required: Some(req),
                    metadata: None,
                    about: None,
                })
                .collect(),
            success: Some(schema(if name == "fetchIssues" {
                json!({"type":"array","items":issue})
            } else {
                issue.clone()
            })),
            limits_for: Some("0.2.3".into()),
            limits: Some(RawJson(limits.to_string().into())),
            response_format: Some(vec!["json".into()]),
            safe: Some(name.starts_with("fetch")),
            pure: Some(false),
            ..Default::default()
        });
    }
    ops
}
// Only canonical UTC seconds are comparable as strings. Check calendar
// validity separately because RFC3339 also allows offsets and leap seconds.
pub fn utc_second(value: &str) -> bool {
    let b = value.as_bytes();
    b.len() == 20
        && b[10] == b'T'
        && b[19] == b'Z'
        && !value.starts_with("0000")
        && b[17] < b'6'
        && time::OffsetDateTime::parse(value, &time::format_description::well_known::Rfc3339)
            .is_ok()
}

pub fn valid(name: &str, a: &Value) -> bool {
    // Validate the same closed contract we publish, then enforce installed limits.
    static CHECKS: std::sync::OnceLock<std::collections::HashMap<String, jsonschema::Validator>> =
        std::sync::OnceLock::new();
    let checks=CHECKS.get_or_init(||operations("", |_|Value::Null).into_iter().map(|op|{
        let mut properties=json!({});
        let mut required=Vec::new();
        for p in op.parameters{
            let ty:Value=serde_json::from_slice(&p.ty.0).unwrap();
            properties[&p.name]=serde_json::from_str(ty["jsonSchema"]["text"].as_str().unwrap()).unwrap();
            if p.required==Some(true){required.push(p.name)}
        }
        let schema=json!({"type":"object","additionalProperties":false,"properties":properties,"required":required});
        (op.member_name,jsonschema::validator_for(&schema).unwrap())
    }).collect());
    checks
        .get(&format!("sync/{name}"))
        .is_some_and(|v| v.is_valid(a))
}

pub fn field_properties() -> Value {
    json!({
 "title":{"type":"string","minLength":1},"description":{"type":["string","null"]},
 "status":{"enum":["open","in_progress","deferred","closed"]},"blocked":{"type":"boolean"},
 "assignee":{"type":["string","null"]},"labels":{"type":"array","uniqueItems":true,"items":{"type":"string"}},
 "priority":{"type":"integer","minimum":0,"maximum":4},
 "issueType":{"enum":["task","bug","feature","story","epic","chore","spike","decision","milestone"]}})
}
