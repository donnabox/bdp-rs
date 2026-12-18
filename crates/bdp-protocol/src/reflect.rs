//! `call /sys/packages/stdlib/reflect` — the stdlib member-introspection op, answered by the binding for every
//! scope it serves.
//!
//! Follows gastownhall/bdp#653 ("BDP Reflection V1", merged to bdp main at 893a9ed6):
//! `docs/design/reflection-beadtype.md` §0/§6 and the `reflect` op in
//! `specs/src/packs/stdlib/stdlib.lumen` §3.6:
//!
//! ```text
//! fn reflect(authority?: Authority, memberType?: "type" | "operation") -> [ PackageMember ]
//! ```
//!
//! The readings of its ambiguities are listed below; they were first recorded on
//! gastownhall/bdp#687, when this was served ahead of the spec.
//!
//! THE SHAPE (through the ordinary `call` route `POST /sys/packages/stdlib/reflect/-/call`):
//!
//! * Request: core.lumen#Request with two OPTIONAL arguments, by their spec names.
//!   - `memberType`: "type" or "operation". Omission selects both.
//!   - `authority`: an `Authority` (= `ResourceRef`), matched against each member's
//!     `packageAuthority`. Accepted as the ResourceRef object (`{"scope":"uri","id":<url>,"rev"?}`)
//!     or — leniently, since the design calls it "a URL" and a CLI `--arg` sends a string — as the
//!     bare URL string. Matches on `id`; a `rev` in the argument must match too.
//!   - Anything else (another argument name, a repeat, another `memberType` value, an `authority`
//!     of another JSON kind) is a PRE-dispatch `400 invalid-parameter`.
//! * Reply: `outcome.kind = "success"`, `outcome.value` = a JSON ARRAY of WHOLE `PackageMember`
//!   BEADS (stdlib `[reflect-result]`), each `{ id, type, authority, storageClass, body,
//!   metadata? }`. Until donnabox/bdp-rs#51 this answered
//!   bare bodies (the `-> [ PackageMember ]` reading recorded on #687); a bare body has no carrier
//!   for the operation bead's `metadata`, where bdp-cli §6.1 puts an operation's `extern.cli`
//!   hints, so the result is the bead. An Operation's `body` is `{ packageAuthority, memberName,
//!   about?, signature, pure?, safe?, idempotent?, atomic? }`, each parameter carrying its `about`
//!   and `metadata` when declared; an absent marker is the spec's "unknown". A BeadType's is
//!   `{ packageAuthority, memberName, about?, refines?, abstract?, bodySchema, supertypes }`.
//!   `reflect` itself is a member (`memberName` `reflect` under [`STDLIB_AUTHORITY_URL`]) and comes
//!   first, then the scope's operations in the scope's order, then its types.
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

/// The stdlib package's authority, which every binding-served stdlib member carries.
pub fn stdlib_authority() -> p::ResourceId {
    p::ResourceId { scope: p::Scope::Web, id: p::Id(STDLIB_AUTHORITY_URL.into()), rev: None }
}

/// Reflect's own member, listed first in every unfiltered answer.
pub fn reflect_decl() -> p::OperationDecl {
    p::OperationDecl {
        package_authority: Some(stdlib_authority()),
        member_name: REFLECT_MEMBER.to_string(),
        parameters: vec![
            p::ParameterDecl {
                name: ARG_AUTHORITY.to_string(),
                // Authority aliases ResourceId, including the scope union and optional revision.
                ty: raw(include_str!("stdlib/authority.json")),
                required: Some(false),
                ..Default::default()
            },
            p::ParameterDecl {
                name: ARG_MEMBER_TYPE.to_string(),
                ty: raw(
                    r#"{"kind":"union","options":[{"kind":"literal","value":"type"},{"kind":"literal","value":"operation"}]}"#,
                ),
                required: Some(false),
                ..Default::default()
            },
        ],
        // stdlib.lumen declares it `fn` (⇒ pure) and calls it "Pure/safe".
        pure: Some(true),
        safe: Some(true),
        // stdlib.lumen: `---extern.cli.name: "reflect"`, served verbatim like any member's bag.
        metadata: Some(raw(r#"{"extern":{"cli":{"name":"reflect"}}}"#)),
        address: Some(REFLECT_OP.to_string()),
        ..Default::default()
    }
}

fn json_of(r: &p::RawJson) -> serde_json::Value {
    serde_json::from_slice(&r.0).unwrap_or(serde_json::Value::Null)
}

/// A member as a WHOLE BEAD (stdlib `[reflect-result]`: "Results are whole member beads"), shaped
///: `id` (its call address), `type`, the core `authority`,
/// `storageClass` `intrinsic`, the PackageMember `body`, and the bead's `metadata` when it has one.
/// The bead's `metadata` is the only carrier for an operation's own `extern.cli` hints (bdp-cli
/// §6.1), which is why a bare body is not enough.
fn member_bead(kind: &str, address: String, body: serde_json::Map<String, serde_json::Value>, metadata: &Option<p::RawJson>) -> serde_json::Value {
    let mut b = serde_json::json!({
        "id": WireResourceId::well_known(&address),
        "type": kind,
        "authority": crate::wire::core_authority(),
        "storageClass": "intrinsic",
        "body": serde_json::Value::Object(body),
    });
    if let Some(m) = metadata {
        b["metadata"] = json_of(m);
    }
    crate::server::stamp_intrinsic(&mut b);
    b
}

fn identity(authority: &Option<p::ResourceId>, name: &str, about: &Option<String>) -> serde_json::Map<String, serde_json::Value> {
    let mut body = serde_json::Map::new();
    if let Some(a) = authority {
        body.insert("packageAuthority".into(), serde_json::to_value(WireResourceId::from_trait(a)).expect("json"));
    }
    body.insert("memberName".into(), name.into());
    if let Some(a) = about {
        body.insert("about".into(), a.clone().into());
    }
    body
}

/// One operation, as a whole `rep<Operation>` bead (see [`member_bead`]).
pub fn decl_to_wire(d: &p::OperationDecl) -> serde_json::Value {
    let params: Vec<serde_json::Value> = d
        .parameters
        .iter()
        .map(|pd| {
            let mut o = serde_json::json!({ "name": pd.name, "type": json_of(&pd.ty) });
            if let Some(r) = pd.required {
                o["required"] = r.into();
            }
            if let Some(a) = &pd.about {
                o["about"] = a.clone().into();
            }
            if let Some(m) = &pd.metadata {
                o["metadata"] = json_of(m);
            }
            o
        })
        .collect();
    let mut body = identity(&d.package_authority, &d.member_name, &d.about);
    body.insert("signature".into(), serde_json::json!({ "parameters": params }));
    if let Some(success) = &d.success { body["signature"]["success"] = json_of(success); }
    if let Some(formats) = &d.response_format { body.insert("responseFormat".into(), serde_json::json!(formats)); }
    if let Some(version) = &d.limits_for { body.insert("limitsFor".into(), version.clone().into()); }
    if let Some(limits) = &d.limits { body.insert("limits".into(), json_of(limits)); }
    for (name, v) in [("pure", d.pure), ("safe", d.safe), ("idempotent", d.idempotent), ("atomic", d.atomic)] {
        if let Some(b) = v {
            body.insert(name.into(), b.into());
        }
    }
    let kind = if d.response_format.is_some() { "package/Operation" } else { "operation" };
    member_bead(kind, d.call_address(), body, &d.metadata)
}

/// One type, as a whole `rep<BeadType>` bead. `supertypes` is service-computed and required on
/// read; with no `refines` chain resolved here it is the empty chain of a root type, and a type
/// that names a parent keeps `refines` and states no ancestors rather than inventing them.
pub fn type_to_wire(t: &p::TypeDecl) -> serde_json::Value {
    let mut body = identity(&t.package_authority, &t.member_name, &t.about);
    if let Some(r) = &t.refines {
        body.insert("refines".into(), json_of(r));
    }
    if let Some(a) = t.is_abstract {
        body.insert("abstract".into(), a.into());
    }
    body.insert("bodySchema".into(), json_of(&t.body_schema));
    body.insert("supertypes".into(), serde_json::json!([]));
    let address = t.address.clone().unwrap_or_else(|| format!("sys/packages/-/{}", t.member_name));
    member_bead("beadtype", address, body, &t.metadata)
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

/// Compose the installed operations once per discovery, honoring native overrides.
pub(crate) fn operations(scope: &impl p::BdpScope) -> Vec<p::OperationDecl> {
    let mut ops = scope.operations();
    let caps = scope.capabilities();
    for m in crate::stdlib::members() {
        if crate::stdlib::supported(&m.member_name, &caps) && !ops.iter().any(|d| d.member_name == m.member_name) {
            ops.push(m);
        }
    }
    ops
}

fn members(
    scope_ops: &[p::OperationDecl],
    scope_types: &[p::TypeDecl],
    member_type: Option<&str>,
    authority: Option<(String, Option<String>)>,
) -> Vec<serde_json::Value> {
    // Operations first, with reflect leading, then types.
    let wanted = |kind: &str| member_type.map_or(true, |t| t == kind);
    let mut items: Vec<serde_json::Value> = Vec::new();
    if wanted("operation") {
        let reflect = reflect_decl();
        items.extend(
            std::iter::once(&reflect)
                .chain(scope_ops.iter().filter(|d| {
                    // A scope cannot shadow the binding's own reflect member.
                    !(d.member_name == reflect.member_name && d.package_authority == reflect.package_authority)
                }))
                .filter(|d| authority.as_ref().map_or(true, |w| authority_matches(&d.package_authority, w)))
                .map(decl_to_wire),
        );
    }
    if wanted("type") {
        items.extend(
            scope_types
                .iter()
                .filter(|t| authority.as_ref().map_or(true, |w| authority_matches(&t.package_authority, w)))
                .map(type_to_wire),
        );
    }
    items
}

/// A snapshot of the intrinsic beads advertised by this binding, shared across a
/// multi-ref show. A package address is authoritative even on a miss. Other ids
/// that do not name a member belong to the store.
pub(crate) struct Catalog(Vec<serde_json::Value>);

impl Catalog {
    pub(crate) fn from_ops(ops:&[p::OperationDecl],types:&[p::TypeDecl])->Self {
        Self(members(ops,types,None,None))
    }
    /// Set 1 resolves descriptor types against Model. The installed member
    /// retains its own defining package in body.packageAuthority.
    pub(crate) fn into_set1(mut self) -> Self {
        self.0.retain(|m| m["id"]["id"] != REFLECT_OP);
        let model = crate::standard::model();
        let parents: Vec<_> = self.0.iter().filter(|m| m["type"] == "beadtype")
            .filter_map(|m| {
                let path = m["id"]["id"].as_str()?.strip_prefix("sys/packages/")?;
                Some((path.to_owned(), m["body"]["packageAuthority"].clone(), m["body"]["refines"].clone()))
            }).collect();
        for member in &mut self.0 {
            let kind = match member["type"].as_str() {
                Some("operation" | "package/Operation") => "Operation",
                Some("beadtype") => "BeadType",
                _ => continue,
            };
            if kind == "BeadType" && member["body"]["refines"].is_object() {
                let mut chain = Vec::new();
                let mut parent = &member["body"]["refines"];
                while parent.is_object() && !chain.contains(parent) {
                    chain.push(parent.clone());
                    let Some((_, _, next)) = parents.iter().find(|(path, authority, _)|
                        parent["type"] == *path &&
                        (parent["authority"].is_null() || parent["authority"] == *authority))
                    else { break };
                    parent = next;
                }
                member["body"]["supertypes"] = serde_json::Value::Array(chain);
            }
            member["type"] = kind.into();
            member["authority"] = model.clone();
            crate::server::stamp_intrinsic(member);
        }
        self
    }
    /// The provider supplies the caller-visible installed catalog. Experimental
    /// adapters may mark private or transient rows and supply effective selectors.
    pub(crate) fn presented(mut self) -> Self {
        self.0.retain(|m| {
            m["metadata"]["rc7"]["hidden"] != true && m["metadata"]["rc7"]["transient"] != true
        });
        for m in &mut self.0 {
            if m["type"] == "BeadType" {
                for key in ["titleProperty", "bodyProperty"] {
                    if let Some(name) = m["metadata"]["rc7"][key].as_str().map(str::to_string) {
                        m["body"][key] = name.into();
                    }
                }
                crate::server::stamp_intrinsic(m);
            }
        }
        self
    }

    pub(crate) fn into_values(self)->Vec<serde_json::Value>{self.0}

    pub fn of(scope: &impl p::BdpScope) -> Self {
        Self(members(&operations(scope), &scope.types(), None, None))
    }

    pub fn lookup(&self, id: &p::ResourceId) -> Result<Option<&serde_json::Value>, p::BdpError> {
        let name = id.id.0.trim_start_matches('/');
        let found = self.0.iter().find(|m| m["id"]["id"] == name);
        let item = if found.is_some() || name.starts_with("sys/packages/") {
            found.ok_or_else(|| p::BdpError::NotFound(id.clone()))?
        } else {
            let mut hits = self.0.iter().filter(|m| m["body"]["memberName"] == name);
            let Some(item) = hits.next() else { return Ok(None) };
            if hits.next().is_some() {
                return Err(bad("id", "ambiguous member name; use the full sys/packages address"));
            }
            item
        };
        if id.rev.is_some() {
            return Err(bad("revision", "an intrinsic resource keeps no revisions; read it unpinned"));
        }
        Ok(Some(item))
    }
}

/// Answer one reflect call over `scope_ops` (the scope's [`p::BdpScope::operations`]). `request`
/// is the raw `Request` body; the caller has already checked it is an object with an `arguments`
/// object. `Err` is pre-dispatch (a bare Problem); `Ok` always settles `success`.
pub fn answer(
    scope_ops: &[p::OperationDecl],
    scope_types: &[p::TypeDecl],
    request: &[u8],
) -> Result<p::Outcome<p::CallValue, p::Refusal>, p::BdpError> {
    let args = p::named_arguments(request)?;
    let mut member_type: Option<String> = None;
    let mut authority: Option<(String, Option<String>)> = None;
    for (key, value) in args {
        let name = key.as_str();
        match name {
            ARG_MEMBER_TYPE => match value.as_str() {
                Some(t @ ("type" | "operation")) => member_type = Some(t.to_string()),
                _ => {
                    return Err(bad(
                        ARG_MEMBER_TYPE,
                        format!("expected type or operation, got {value}"),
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

    let items = members(scope_ops, scope_types, member_type.as_deref(), authority);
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
                ..Default::default()
            },
            p::OperationDecl {
                package_authority: uri("https://example.test/b", Some("r2")),
                member_name: "two".into(),
                parameters: vec![p::ParameterDecl {
                    name: "x".into(),
                    ty: raw(r#"{"kind":"scalar","of":"string"}"#),
                    required: None,
                    ..Default::default()
                }],
                safe: Some(false),
                atomic: Some(true),
                ..Default::default()
            },
        ]
    }

    fn names(v: &[serde_json::Value]) -> Vec<&str> {
        v.iter().map(|i| i["body"]["memberName"].as_str().unwrap()).collect()
    }

    #[test]
    fn reflect_is_a_whole_operation_bead_under_stdlib() {
        let got = items(answer(&[], &[], &req(serde_json::json!({}))).unwrap());
        assert_eq!(got.len(), 1);
        assert_eq!(got[0]["id"]["id"], REFLECT_OP);
        assert_eq!(got[0]["type"], "operation");
        assert_eq!(got[0]["storageClass"], "intrinsic");
        assert_eq!(got[0]["authority"], serde_json::to_value(crate::wire::core_authority()).unwrap());
        assert_eq!(got[0]["metadata"], serde_json::json!({ "extern": { "cli": { "name": "reflect" } } }));
        let authority = &got[0]["body"]["signature"]["parameters"][0]["type"];
        assert_eq!(authority["kind"], "record");
        assert_eq!(authority["open"], false);
        let props = authority["properties"].as_array().unwrap();
        let prop = |name: &str| props.iter().find(|p| p["name"] == name).unwrap();
        assert_eq!(prop("id")["required"], true);
        assert_eq!(prop("id")["type"]["of"], "string");
        assert_eq!(prop("rev")["required"], false);
        assert_eq!(prop("scope")["type"]["kind"], "union");
        assert_eq!(
            vec![got[0]["body"].clone()],
            vec![serde_json::json!({
                "packageAuthority": { "scope": "uri", "id": STDLIB_AUTHORITY_URL },
                "memberName": "reflect",
                "signature": {
                    "parameters": [
                        { "name": "authority", "type": authority, "required": false },
                        { "name": "memberType", "type": {"kind": "union", "options": [
                            {"kind": "literal", "value": "type"},
                            {"kind": "literal", "value": "operation"}
                        ]}, "required": false }
                    ]
                },
                "pure": true,
                "safe": true
            })]
        );
    }

    #[test]
    fn stub_members_follow_reflect_in_order_and_unknown_markers_are_absent() {
        let got = items(answer(&stub(), &[], &req(serde_json::json!({"memberType":"operation"}))).unwrap());
        assert_eq!(names(&got), ["reflect", "x/one", "two"]);
        assert_eq!(got[1]["id"]["id"], "sys/packages/-/x/one", "the local binding by default");
        assert!(got[1].get("metadata").is_none(), "no bag declared, none served: {}", got[1]);
        assert_eq!(
            got[1]["body"],
            serde_json::json!({
                "packageAuthority": {"scope": "uri", "id": "https://example.test/a"},
                "memberName": "x/one",
                "signature": { "parameters": [] }
            })
        );
        assert_eq!(
            got[2]["body"],
            serde_json::json!({
                "packageAuthority": {"scope": "uri", "id": "https://example.test/b", "rev": "r2"},
                "memberName": "two",
                "signature": {
                    "parameters": [{"name": "x", "type": {"kind": "scalar", "of": "string"}}]
                },
                "safe": false,
                "atomic": true
            })
        );
        // Absent memberType = all three kinds = the same operations here.
        assert_eq!(items(answer(&stub(), &[], &req(serde_json::json!({}))).unwrap()), got);
    }

    fn a_type() -> p::TypeDecl {
        p::TypeDecl {
            package_authority: uri("https://example.test/a", None),
            member_name: "pkg/Thing".into(),
            about: Some("A thing.".into()),
            refines: None,
            is_abstract: None,
            body_schema: raw(r#"{"kind":"record","properties":[{"name":"n","type":{"kind":"scalar","of":"integer"},"required":true,"metadata":{"extern":{"cli":{"short":"n"}}}}],"open":false}"#),
            metadata: Some(raw(r#"{"extern":{"cli":{}}}"#)),
            address: None,
        }
    }

    #[test]
    fn bags_are_served_verbatim_on_the_bead_and_each_parameter() {
        let op = p::OperationDecl {
            member_name: "pkg/go".into(),
            about: Some("Go.".into()),
            parameters: vec![p::ParameterDecl {
                name: "far".into(),
                ty: raw(r#"{"kind":"scalar","of":"bool"}"#),
                about: Some("How far.".into()),
                metadata: Some(raw(r#"{"extern":{"cli":{"short":"f","x-unknown":[1,{"k":null}]}}}"#)),
                ..Default::default()
            }],
            metadata: Some(raw(r#"{"extern":{"cli":{"aliases":["/went"]}},"other":"kept"}"#)),
            address: Some("pkg/go".into()),
            ..Default::default()
        };
        let got = items(answer(&[op], &[], &req(serde_json::json!({"memberType":"operation"}))).unwrap());
        assert_eq!(got[1]["id"]["id"], "pkg/go");
        assert_eq!(got[1]["metadata"], serde_json::json!({"extern": {"cli": {"aliases": ["/went"]}}, "other": "kept"}));
        assert_eq!(got[1]["body"]["about"], "Go.");
        assert_eq!(
            got[1]["body"]["signature"]["parameters"][0],
            serde_json::json!({
                "name": "far", "type": {"kind": "scalar", "of": "bool"}, "about": "How far.",
                "metadata": {"extern": {"cli": {"short": "f", "x-unknown": [1, {"k": null}]}}}
            })
        );
    }

    #[test]
    fn types_are_whole_beadtype_beads_after_the_operations() {
        let got = items(answer(&stub(), &[a_type()], &req(serde_json::json!({}))).unwrap());
        assert_eq!(names(&got), ["reflect", "x/one", "two", "pkg/Thing"]);
        let t = &got[3];
        assert_eq!(t["type"], "beadtype");
        assert_eq!(t["id"]["id"], "sys/packages/-/pkg/Thing");
        assert_eq!(t["metadata"], serde_json::json!({"extern": {"cli": {}}}));
        assert_eq!(t["body"]["about"], "A thing.");
        assert_eq!(t["body"]["supertypes"], serde_json::json!([]));
        assert_eq!(t["body"]["bodySchema"]["properties"][0]["metadata"], serde_json::json!({"extern": {"cli": {"short": "n"}}}));
        let only = items(answer(&stub(), &[a_type()], &req(serde_json::json!({"memberType":"type"}))).unwrap());
        assert_eq!(names(&only), ["pkg/Thing"]);
        let by_authority = items(
            answer(&stub(), &[a_type()], &req(serde_json::json!({"authority":"https://example.test/a"}))).unwrap(),
        );
        assert_eq!(names(&by_authority), ["x/one", "pkg/Thing"]);
    }

    #[test]
    fn type_is_empty_without_types() {
        for t in ["type"] {
            let got = items(answer(&stub(), &[], &req(serde_json::json!({"memberType":t}))).unwrap());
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
            let got = items(answer(&stub(), &[], &req(serde_json::json!({"authority":a}))).unwrap());
            assert_eq!(names(&got), ["two"], "{a}");
        }
        // A pinned rev that does not match, and an authority no member has: nothing.
        for a in [
            serde_json::json!({"scope": "uri", "id": "https://example.test/b", "rev": "r1"}),
            serde_json::json!("https://example.test/none"),
        ] {
            let got = items(answer(&stub(), &[], &req(serde_json::json!({"authority":a}))).unwrap());
            assert!(got.is_empty(), "{a}: {got:?}");
        }
        let got = items(
            answer(&stub(), &[], &req(serde_json::json!({"authority":STDLIB_AUTHORITY_URL}))).unwrap(),
        );
        assert_eq!(names(&got), ["reflect"]);
    }

    #[test]
    fn a_scope_cannot_list_reflect_twice() {
        let got = items(answer(&[reflect_decl()], &[], &req(serde_json::json!({}))).unwrap());
        assert_eq!(got.len(), 1);
    }

    #[test]
    fn every_other_input_is_a_pre_dispatch_invalid_parameter() {
        for (args, param) in [
            (serde_json::json!({"memberType":"bogus"}), "memberType"),
            (serde_json::json!({"memberType":1}), "memberType"),

            (serde_json::json!({"authority":7}), "authority"),
            (serde_json::json!({"authority":{"scope": "uri"}}), "authority"),
            // The earlier provisional spelling is not an alias.
            (serde_json::json!({"member-type":"operation"}), "member-type"),
        ] {
            match answer(&[], &[], &req(args.clone())) {
                Err(p::BdpError::InvalidParameter { param: got, .. }) => assert_eq!(got, param, "{args}"),
                other => panic!("{args}: expected invalid-parameter, got {other:?}"),
            }
        }
    }
}
