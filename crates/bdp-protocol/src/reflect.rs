//! `call /sys/packages/stdlib/reflect` — the stdlib member-introspection op, answered by the binding for every
//! scope it serves.
//!
//! Follows gastownhall/bdp#653 ("BDP Reflection V1", merged to bdp main at 893a9ed6):
//! `docs/design/reflection-beadtype.md` §0/§6 and the `reflect` op in
//! `specs/src/packs/stdlib/stdlib.lumen` §3.6:
//!
//! ```text
//! fn reflect(authority?: Authority, memberType?: "type" | "operation" | "channel") -> [ PackageMember ]
//! ```
//!
//! The readings of its ambiguities are listed below; they were first recorded on
//! gastownhall/bdp#687, when this was served ahead of the spec.
//!
//! THE SHAPE (through the ordinary `call` route `POST /sys/packages/stdlib/reflect/-/call`):
//!
//! * Request: core.lumen#Request with two OPTIONAL arguments, by their spec names.
//!   - `memberType`: `"type"` | `"operation"` | `"channel"`; absent ⇒ all three. This binding hosts
//!     Operation members only, so `"type"` and `"channel"` answer an EMPTY list, not an error.
//!   - `authority`: an `Authority` (= `ResourceRef`), matched against each member's
//!     `packageAuthority`. Accepted as the ResourceRef object (`{"scope":"uri","id":<url>,"rev"?}`)
//!     or — leniently, since the design calls it "a URL" and a CLI `--arg` sends a string — as the
//!     bare URL string. Matches on `id`; a `rev` in the argument must match too.
//!   - Anything else (another argument name, a repeat, another `memberType` value, an `authority`
//!     of another JSON kind) is a PRE-dispatch `400 invalid-parameter`.
//! * Reply: `outcome.kind = "success"`, `outcome.value` = a JSON ARRAY of BARE `PackageMember`
//!   bodies — the literal reading of `-> [ PackageMember ]` (a body type, not `rep<…>`). Each
//!   Operation item is `{ packageAuthority, memberName, signature, pure?, safe?, idempotent?,
//!   atomic? }` in core's field layout; an absent marker is the spec's "unknown".
//!   `reflect` itself is a member (`memberName` `reflect` under [`STDLIB_AUTHORITY_URL`]) and comes
//!   first, then the scope's operations in the scope's order.
//!
//! ADDRESSING: a member is CALLED at its `/sys/packages/<binding>/<name…>` address (#653 §5;
//! Donna's ruling, gastownhall/bdp#727): `/sys/packages/stdlib/reflect`, and bd's as-built v0
//! operations at `/sys/packages/asbuilt/<operationId>`. The binding NODES at
//! `/sys/packages/<binding>` are not served (deferred to 0.2.4).
//!
//! Reflect never contacts an upstream service: it reads [`p::BdpScope::operations`], which a scope
//! answers from what it already holds.

use bdp_primitives as p;
use bytes::Bytes;

use crate::wire::WireResourceId;

/// The call address: the member's `/sys/packages/<binding>/<name>` address (gastownhall/bdp#727).
pub const REFLECT_OP: &str = "sys/packages/stdlib/reflect";

/// Reflect's own `memberName`.
pub const REFLECT_MEMBER: &str = "reflect";

/// The stdlib `query` op's call address and member name (gastownhall/bdp#806). Like `reflect`, it
/// is a BINDING member — the binding answers it for every scope it serves — so it is listed here
/// rather than coming from the scope's own `operations()`.
pub const QUERY_OP: &str = "sys/packages/stdlib/query";
pub const QUERY_MEMBER: &str = "query";

/// The stdlib `count` op (gastownhall/bdp#810). A binding member like `query`: it reads the current
/// state against an optional `QueryExpr` (`where`) and answers the number of matches.
pub const COUNT_OP: &str = "sys/packages/stdlib/count";
pub const COUNT_MEMBER: &str = "count";

/// The stdlib `showResources` op (gastownhall/bdp#810) — the batch read, `getMany` renamed with Core's
/// `get`→`show` (Donna, 12-10). A binding member: it `show`s each `ref` and partitions the answer
/// into `found` and `missing`.
pub const SHOW_RESOURCES_OP: &str = "sys/packages/stdlib/showResources";
pub const SHOW_RESOURCES_MEMBER: &str = "showResources";

/// The stdlib `deleteResources` op (gastownhall/bdp#810) — the batch delete. A binding member: it
/// `delete`s each `ref` (honouring `cascade`/`dryRun`) and answers a per-ref status list.
pub const DELETE_RESOURCES_OP: &str = "sys/packages/stdlib/deleteResources";
pub const DELETE_RESOURCES_MEMBER: &str = "deleteResources";

/// Reflect's `packageAuthority`: the stdlib pack, named by its defining document in the bdp repo
/// (the design's "for now, the defining spec document's own URL"). stdlib.lumen declares no URL of
/// its own; recorded on gastownhall/bdp#687.
pub const STDLIB_AUTHORITY_URL: &str =
    "https://github.com/gastownhall/bdp/blob/main/specs/src/packs/stdlib/stdlib.lumen";

/// The argument names, as the spec spells them.
pub const ARG_MEMBER_TYPE: &str = "memberType";
pub const ARG_AUTHORITY: &str = "authority";

/// The BeadSchema wire form for "any value" (gastownhall/bdp#653): `JsonType { jsonSchema: Inline
/// { text: "{}" } }`, internally tagged with kebab-case `kind`s. Replaces the pre-#653
/// `{"kind":"json-schema","text":"{}"}`, which no longer parses as a BeadSchema.
pub const ANY_SCHEMA: &str = r#"{"kind":"json-type","jsonSchema":{"kind":"inline","text":"{}"}}"#;

fn raw(s: &'static str) -> p::RawJson {
    p::RawJson(Bytes::from_static(s.as_bytes()))
}

/// Reflect's own member, listed first in every unfiltered answer.
pub fn reflect_decl() -> p::OperationDecl {
    p::OperationDecl {
        package_authority: Some(p::ResourceId {
            scope: p::Scope::Web,
            id: p::Id(STDLIB_AUTHORITY_URL.into()),
            rev: None,
        }),
        member_name: REFLECT_MEMBER.to_string(),
        parameters: vec![
            p::ParameterDecl {
                name: ARG_AUTHORITY.to_string(),
                // `Authority` is a structural alias (= ResourceRef) with no nominal TypeRef to
                // cite, and a BeadSchema for it would be invented here; the empty JSON Schema,
                // carried inline through the `JsonType` escape (core.lumen#BeadSchema), claims
                // nothing false. Not `Ref`: that arm is `ref<T>`, and `authority` is not a ref.
                ty: raw(ANY_SCHEMA),
                required: Some(false),
            },
            p::ParameterDecl {
                name: ARG_MEMBER_TYPE.to_string(),
                ty: raw(
                    r#"{"kind":"union","options":[{"kind":"literal","value":"type"},{"kind":"literal","value":"operation"},{"kind":"literal","value":"channel"}]}"#,
                ),
                required: Some(false),
            },
        ],
        // stdlib.lumen declares it `fn` (⇒ pure) and calls it "Pure/safe".
        pure: Some(true),
        safe: Some(true),
        idempotent: None,
        atomic: None,
        async_mode: Some("no"),
    }
}

/// The stdlib `query` member, listed by `reflect` after itself (gastownhall/bdp#806). `query`
/// reads the current state against a `QueryExpr` (`where`, required) and returns a first page plus
/// an optional channel; `sort`/`limit`/`select`/`scope` shape the page. Pure and safe like a read.
///
/// `where`/`sort`/`select`/`scope` carry the "any value" JSON Schema escape (the same `JsonType`
/// escape `reflect`'s `authority` uses) rather than an invented structural `BeadSchema`; `limit` is
/// a plain integer. The one thing `bd` reads from this member is that `query` EXISTS as an
/// operation under the stdlib authority — which is what lets it address `/sys/packages/stdlib/query/-/call`.
pub fn query_decl() -> p::OperationDecl {
    let any = |name: &str, required: bool| p::ParameterDecl {
        name: name.to_string(),
        ty: raw(ANY_SCHEMA),
        required: Some(required),
    };
    p::OperationDecl {
        package_authority: Some(p::ResourceId {
            scope: p::Scope::Web,
            id: p::Id(STDLIB_AUTHORITY_URL.into()),
            rev: None,
        }),
        member_name: QUERY_MEMBER.to_string(),
        parameters: vec![
            any(ARG_WHERE, true),
            any(ARG_SORT, false),
            p::ParameterDecl {
                name: ARG_LIMIT.to_string(),
                ty: raw(r#"{"kind":"scalar","of":"integer"}"#),
                required: Some(false),
            },
            any(ARG_SELECT, false),
            any(ARG_SCOPE, false),
        ],
        pure: Some(true),
        safe: Some(true),
        idempotent: None,
        atomic: None,
        async_mode: Some("no"),
    }
}

/// `query`'s argument names, as `bd` and the stand-in spell them.
pub const ARG_WHERE: &str = "where";
pub const ARG_SORT: &str = "sort";
pub const ARG_LIMIT: &str = "limit";
pub const ARG_SELECT: &str = "select";
pub const ARG_SCOPE: &str = "scope";

/// The batch ops' argument names. `resources` is the list of targets (Brianna's package-design
/// decision, 12-10: one plural-named op per command, for one id or many — `refs` renamed).
pub const ARG_RESOURCES: &str = "resources";
pub const ARG_CASCADE: &str = "cascade";
pub const ARG_DRY_RUN: &str = "dryRun";

/// The `count` member (gastownhall/bdp#810): one optional `where` (a `QueryExpr`, the same escape
/// `query` uses). Pure and safe like a read. `groupBy` is deliberately NOT declared — this build
/// answers an ungrouped total only.
pub fn count_decl() -> p::OperationDecl {
    p::OperationDecl {
        package_authority: Some(p::ResourceId {
            scope: p::Scope::Web,
            id: p::Id(STDLIB_AUTHORITY_URL.into()),
            rev: None,
        }),
        member_name: COUNT_MEMBER.to_string(),
        parameters: vec![p::ParameterDecl {
            name: ARG_WHERE.to_string(),
            ty: raw(ANY_SCHEMA),
            required: Some(false),
        }],
        pure: Some(true),
        safe: Some(true),
        idempotent: None,
        atomic: None,
        async_mode: Some("no"),
    }
}

/// The `showResources` member (gastownhall/bdp#810): a required `resources` list and an optional
/// `select` (accepted and ignored, as `query`'s is — this build projects nothing). Pure and safe.
pub fn show_resources_decl() -> p::OperationDecl {
    p::OperationDecl {
        package_authority: Some(p::ResourceId {
            scope: p::Scope::Web,
            id: p::Id(STDLIB_AUTHORITY_URL.into()),
            rev: None,
        }),
        member_name: SHOW_RESOURCES_MEMBER.to_string(),
        parameters: vec![
            p::ParameterDecl { name: ARG_RESOURCES.to_string(), ty: raw(ANY_SCHEMA), required: Some(true) },
            p::ParameterDecl { name: ARG_SELECT.to_string(), ty: raw(ANY_SCHEMA), required: Some(false) },
        ],
        pure: Some(true),
        safe: Some(true),
        idempotent: None,
        atomic: None,
        async_mode: Some("no"),
    }
}

/// The `deleteResources` member (gastownhall/bdp#810): a required `resources` list and optional
/// `cascade`/`dryRun` flags. A WRITE — not pure, not safe — but idempotent, as `delete` is.
pub fn delete_resources_decl() -> p::OperationDecl {
    let flag = |name: &str| p::ParameterDecl {
        name: name.to_string(),
        ty: raw(r#"{"kind":"scalar","of":"boolean"}"#),
        required: Some(false),
    };
    p::OperationDecl {
        package_authority: Some(p::ResourceId {
            scope: p::Scope::Web,
            id: p::Id(STDLIB_AUTHORITY_URL.into()),
            rev: None,
        }),
        member_name: DELETE_RESOURCES_MEMBER.to_string(),
        parameters: vec![
            p::ParameterDecl { name: ARG_RESOURCES.to_string(), ty: raw(ANY_SCHEMA), required: Some(true) },
            flag(ARG_CASCADE),
            flag(ARG_DRY_RUN),
        ],
        pure: Some(false),
        safe: Some(false),
        idempotent: Some(true),
        atomic: None,
        async_mode: Some("no"),
    }
}

/// One member, as a bare core.lumen#Operation body.
pub fn decl_to_wire(d: &p::OperationDecl) -> serde_json::Value {
    let params: Vec<serde_json::Value> = d
        .parameters
        .iter()
        .map(|pd| {
            let ty: serde_json::Value = serde_json::from_slice(&pd.ty.0).unwrap_or(serde_json::Value::Null);
            let mut o = serde_json::json!({ "name": pd.name, "type": ty });
            if let Some(r) = pd.required {
                o["required"] = r.into();
            }
            o
        })
        .collect();
    let mut signature = serde_json::json!({ "parameters": params });
    if let Some(a) = d.async_mode {
        signature["async"] = a.into();
    }
    let mut body = serde_json::Map::new();
    if let Some(a) = &d.package_authority {
        body.insert(
            "packageAuthority".into(),
            serde_json::to_value(WireResourceId::from_trait(a)).expect("json"),
        );
    }
    body.insert("memberName".into(), d.member_name.clone().into());
    body.insert("signature".into(), signature);
    for (name, v) in [("pure", d.pure), ("safe", d.safe), ("idempotent", d.idempotent), ("atomic", d.atomic)] {
        if let Some(b) = v {
            body.insert(name.into(), b.into());
        }
    }
    serde_json::Value::Object(body)
}

fn bad(param: &str, detail: impl Into<String>) -> p::BdpError {
    p::BdpError::InvalidParameter { param: param.to_string(), detail: detail.into() }
}

/// The `authority` argument, read as `(id, rev?)`.
fn authority_arg(v: &serde_json::Value) -> Result<(String, Option<String>), p::BdpError> {
    match v {
        serde_json::Value::String(s) => Ok((s.clone(), None)),
        serde_json::Value::Object(o) => {
            let id = o
                .get("id")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| bad(ARG_AUTHORITY, "an Authority object needs a string `id`"))?;
            let rev = match o.get("rev") {
                None | Some(serde_json::Value::Null) => None,
                Some(serde_json::Value::String(r)) => Some(r.clone()),
                Some(_) => return Err(bad(ARG_AUTHORITY, "`rev` must be a string")),
            };
            Ok((id.to_string(), rev))
        }
        _ => Err(bad(ARG_AUTHORITY, "an Authority is a URL string or a ResourceRef object")),
    }
}

fn authority_matches(member: &Option<p::ResourceId>, want: &(String, Option<String>)) -> bool {
    let Some(a) = member else { return false };
    &*a.id.0 == want.0
        && match &want.1 {
            None => true,
            Some(r) => a.rev.as_ref().is_some_and(|ar| *ar.0 == **r),
        }
}

/// Answer one reflect call over `scope_ops` (the scope's [`p::BdpScope::operations`]). `request`
/// is the raw `Request` body; the caller has already checked it is an object with an `arguments`
/// array. `Err` is pre-dispatch (a bare Problem); `Ok` always settles `success`.
pub fn answer(
    scope_ops: &[p::OperationDecl],
    request: &[u8],
) -> Result<p::Outcome<p::CallValue, p::Refusal>, p::BdpError> {
    let body: serde_json::Value =
        serde_json::from_slice(request).map_err(|e| bad("arguments", format!("call body is not JSON: {e}")))?;
    let args = body.get("arguments").and_then(serde_json::Value::as_array).cloned().unwrap_or_default();
    let mut member_type: Option<String> = None;
    let mut authority: Option<(String, Option<String>)> = None;
    let mut seen: Vec<String> = Vec::new();
    for a in &args {
        let name = a.get("name").and_then(serde_json::Value::as_str).unwrap_or_default();
        let value = a.get("value").cloned().unwrap_or(serde_json::Value::Null);
        if seen.iter().any(|s| s == name) {
            return Err(bad(name, "given more than once"));
        }
        seen.push(name.to_string());
        match name {
            ARG_MEMBER_TYPE => match value.as_str() {
                Some(t @ ("type" | "operation" | "channel")) => member_type = Some(t.to_string()),
                _ => {
                    return Err(bad(
                        ARG_MEMBER_TYPE,
                        format!("`memberType` is \"type\", \"operation\" or \"channel\", not {value}"),
                    ))
                }
            },
            ARG_AUTHORITY => authority = Some(authority_arg(&value)?),
            other => {
                return Err(bad(
                    other,
                    format!("`{REFLECT_OP}` declares `{ARG_AUTHORITY}?` and `{ARG_MEMBER_TYPE}?` only"),
                ))
            }
        }
    }

    // This binding hosts Operation members only: no BeadType, no Channel.
    let items: Vec<serde_json::Value> = match member_type.as_deref() {
        Some("type") | Some("channel") => Vec::new(),
        _ => {
            // The BINDING members come first, in this order, then the scope's own operations, with
            // any that would shadow a binding member dropped. `count`/`showResources`/`deleteResources` join
            // `reflect`/`query` as stdlib ops the binding answers for every scope (#810).
            let binding = [
                reflect_decl(),
                query_decl(),
                count_decl(),
                show_resources_decl(),
                delete_resources_decl(),
            ];
            let shadows = |d: &&p::OperationDecl| {
                binding.iter().any(|b| {
                    d.member_name == b.member_name && d.package_authority == b.package_authority
                })
            };
            binding
                .iter()
                .chain(scope_ops.iter().filter(|d| !shadows(d)))
                .filter(|d| authority.as_ref().map_or(true, |w| authority_matches(&d.package_authority, w)))
                .map(decl_to_wire)
                .collect()
        }
    };
    let value = serde_json::Value::Array(items);
    Ok(p::Outcome::Ok(p::CallValue::Reply(p::Reply(p::RawJson(Bytes::from(
        serde_json::to_vec(&value).expect("json"),
    ))))))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(args: serde_json::Value) -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({ "arguments": args, "idempotencyKey": "k" })).unwrap()
    }

    fn items(o: p::Outcome<p::CallValue, p::Refusal>) -> Vec<serde_json::Value> {
        match o {
            p::Outcome::Ok(p::CallValue::Reply(p::Reply(v))) => serde_json::from_slice(&v.0).unwrap(),
            other => panic!("expected success, got {other:?}"),
        }
    }

    fn uri(url: &str, rev: Option<&str>) -> Option<p::ResourceId> {
        Some(p::ResourceId { scope: p::Scope::Web, id: p::Id(url.into()), rev: rev.map(|r| p::Rev(r.into())) })
    }

    fn stub() -> Vec<p::OperationDecl> {
        vec![
            p::OperationDecl {
                package_authority: uri("https://example.test/a", None),
                member_name: "x/one".into(),
                parameters: vec![],
                pure: None,
                safe: None,
                idempotent: None,
                atomic: None,
                async_mode: None,
            },
            p::OperationDecl {
                package_authority: uri("https://example.test/b", Some("r2")),
                member_name: "two".into(),
                parameters: vec![p::ParameterDecl {
                    name: "x".into(),
                    ty: raw(r#"{"kind":"scalar","of":"string"}"#),
                    required: None,
                }],
                pure: None,
                safe: Some(false),
                idempotent: None,
                atomic: Some(true),
                async_mode: Some("optional"),
            },
        ]
    }

    fn names(v: &[serde_json::Value]) -> Vec<&str> {
        v.iter().map(|i| i["memberName"].as_str().unwrap()).collect()
    }

    #[test]
    fn reflect_is_a_bare_operation_member_under_stdlib() {
        let got = items(answer(&[], &req(serde_json::json!([]))).unwrap());
        // `reflect` first, then the binding's other members, in order.
        assert_eq!(names(&got), ["reflect", "query", "count", "showResources", "deleteResources"]);
        assert_eq!(
            got[0],
            serde_json::json!({
                "packageAuthority": { "scope": "uri", "id": STDLIB_AUTHORITY_URL },
                "memberName": "reflect",
                "signature": {
                    "parameters": [
                        { "name": "authority", "type": {"kind": "json-type", "jsonSchema": {"kind": "inline", "text": "{}"}}, "required": false },
                        { "name": "memberType", "type": {"kind": "union", "options": [
                            {"kind": "literal", "value": "type"},
                            {"kind": "literal", "value": "operation"},
                            {"kind": "literal", "value": "channel"}
                        ]}, "required": false }
                    ],
                    "async": "no"
                },
                "pure": true,
                "safe": true
            })
        );
    }

    #[test]
    fn query_is_listed_as_a_binding_member_under_stdlib() {
        let got = items(answer(&[], &req(serde_json::json!([]))).unwrap());
        assert_eq!(got[1]["memberName"], "query");
        assert_eq!(got[1]["packageAuthority"]["id"], STDLIB_AUTHORITY_URL);
        assert_eq!(got[1]["signature"]["parameters"][0]["name"], "where");
        assert_eq!(got[1]["signature"]["parameters"][0]["required"], true);
    }

    #[test]
    fn stub_members_follow_reflect_in_order_and_unknown_markers_are_absent() {
        let got = items(answer(&stub(), &req(serde_json::json!([{"name": "memberType", "value": "operation"}]))).unwrap());
        assert_eq!(names(&got), ["reflect", "query", "count", "showResources", "deleteResources", "x/one", "two"]);
        assert_eq!(
            got[5],
            serde_json::json!({
                "packageAuthority": {"scope": "uri", "id": "https://example.test/a"},
                "memberName": "x/one",
                "signature": { "parameters": [] }
            })
        );
        assert_eq!(
            got[6],
            serde_json::json!({
                "packageAuthority": {"scope": "uri", "id": "https://example.test/b", "rev": "r2"},
                "memberName": "two",
                "signature": {
                    "parameters": [{"name": "x", "type": {"kind": "scalar", "of": "string"}}],
                    "async": "optional"
                },
                "safe": false,
                "atomic": true
            })
        );
        // Absent memberType = all three kinds = the same operations here.
        assert_eq!(items(answer(&stub(), &req(serde_json::json!([]))).unwrap()), got);
    }

    #[test]
    fn type_and_channel_are_empty_not_errors() {
        for t in ["type", "channel"] {
            let got = items(answer(&stub(), &req(serde_json::json!([{"name": "memberType", "value": t}]))).unwrap());
            assert!(got.is_empty(), "{t}: {got:?}");
        }
    }

    #[test]
    fn authority_filters_on_package_authority_as_url_or_resource_ref() {
        for a in [
            serde_json::json!("https://example.test/b"),
            serde_json::json!({"scope": "uri", "id": "https://example.test/b"}),
            serde_json::json!({"scope": "uri", "id": "https://example.test/b", "rev": "r2"}),
        ] {
            let got = items(answer(&stub(), &req(serde_json::json!([{"name": "authority", "value": a}]))).unwrap());
            assert_eq!(names(&got), ["two"], "{a}");
        }
        // A pinned rev that does not match, and an authority no member has: nothing.
        for a in [
            serde_json::json!({"scope": "uri", "id": "https://example.test/b", "rev": "r1"}),
            serde_json::json!("https://example.test/none"),
        ] {
            let got = items(answer(&stub(), &req(serde_json::json!([{"name": "authority", "value": a}]))).unwrap());
            assert!(got.is_empty(), "{a}: {got:?}");
        }
        let got = items(
            answer(&stub(), &req(serde_json::json!([{"name": "authority", "value": STDLIB_AUTHORITY_URL}]))).unwrap(),
        );
        // Every binding member lives under the stdlib authority.
        assert_eq!(names(&got), ["reflect", "query", "count", "showResources", "deleteResources"]);
    }

    #[test]
    fn a_scope_cannot_list_a_binding_member_twice() {
        // A scope that declares its own binding members is shadowed by the binding's: each appears
        // once, in binding order, and the scope's duplicates are dropped.
        let got = items(
            answer(
                &[reflect_decl(), query_decl(), count_decl(), show_resources_decl(), delete_resources_decl()],
                &req(serde_json::json!([])),
            )
            .unwrap(),
        );
        assert_eq!(names(&got), ["reflect", "query", "count", "showResources", "deleteResources"]);
    }

    #[test]
    fn every_other_input_is_a_pre_dispatch_invalid_parameter() {
        for (args, param) in [
            (serde_json::json!([{"name": "memberType", "value": "bogus"}]), "memberType"),
            (serde_json::json!([{"name": "memberType", "value": 1}]), "memberType"),
            (
                serde_json::json!([
                    {"name": "memberType", "value": "operation"},
                    {"name": "memberType", "value": "operation"}
                ]),
                "memberType",
            ),
            (serde_json::json!([{"name": "authority", "value": 7}]), "authority"),
            (serde_json::json!([{"name": "authority", "value": {"scope": "uri"}}]), "authority"),
            // The earlier provisional spelling is not an alias.
            (serde_json::json!([{"name": "member-type", "value": "operation"}]), "member-type"),
        ] {
            match answer(&[], &req(args.clone())) {
                Err(p::BdpError::InvalidParameter { param: got, .. }) => assert_eq!(got, param, "{args}"),
                other => panic!("{args}: expected invalid-parameter, got {other:?}"),
            }
        }
    }
}
