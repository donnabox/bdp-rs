//! Operations from the proposed package, composed from advertised Core primitives.
//! A native declaration takes precedence. List and versions return arrays.
//! Core enumerate and revisions handle cursor-based paging separately.

pub mod args;
pub mod cond;
mod ops;
mod standard_ops;
pub mod query;
pub mod select;

use bdp_primitives as p;
use serde_json::{Map, Value};

/// The operations this binding answers, by their member path. `reflect` advertises exactly these
/// (with [`members`]), so a client projects no command the service cannot run.
pub const SERVED: &[&str] = &[
    "stdlib/show",
    "stdlib/list",
    "stdlib/count",
    "stdlib/create",
    "stdlib/update",
    "stdlib/delete",
    "stdlib/versions",
];

/// Only compose an operation when the provider advertises its underlying primitives.
/// Native operations are independent of these requirements.
pub(crate) fn supported(member: &str, caps: &[p::PrimitiveCapabilities]) -> bool {
    use p::PrimitiveCapabilities::*;
    let get = caps.iter().any(|c| matches!(c, Get(_)));
    match member {
        "stdlib/show" => get,
        "stdlib/search" | "stdlib/graph" |
        "stdlib/query" | "stdlib/list" | "stdlib/count" => caps.iter().any(|c| matches!(c, List(_))),
        "stdlib/create" => caps.iter().any(|c| matches!(c, Create(_))),
        "stdlib/update" => get && caps.iter().any(|c| matches!(c, Patch(_))),
        "stdlib/delete" => get && caps.iter().any(|c| matches!(c, Delete(_))),
        "stdlib/versions" => caps.iter().any(|c| matches!(c, Revisions(_))),
        _ => false,
    }
}

/// The call address of a stdlib member (`stdlib/list` is called at `sys/packages/stdlib/list`).
pub fn address(member: &str) -> String {
    format!("sys/packages/{member}")
}

/// The member a call address names, when it is one this binding serves.
pub fn served(op: &str) -> Option<&'static str> {
    let op = op.trim_matches('/');
    let member = op.strip_prefix("sys/packages/").unwrap_or(op);
    for name in ["stdlib/query","stdlib/search","stdlib/graph"] {
        if member==name {return Some(name)}
    }
    SERVED.iter().copied().find(|m| *m == member)
}

/// The asdesired catalog's stdlib members this binding serves, as `reflect` declares them. Lowered
/// from `specs/generated/callables/asdesired.callables.json` by
/// `scripts/asdesired-fixture/gen.py`; `SOURCE.md` beside it names the commit.
const MEMBERS: &str = include_str!("members.json");

pub fn members() -> Vec<p::OperationDecl> {
    let all: Value = serde_json::from_str(MEMBERS).expect("stdlib/members.json is JSON");
    let raw = |v: &Value| p::RawJson(bytes::Bytes::from(serde_json::to_vec(v).expect("JSON")));
    let raw_opt = |v: Option<&Value>| v.filter(|v| !v.is_null()).map(raw);
    let str_opt = |v: Option<&Value>| v.and_then(Value::as_str).map(str::to_string);
    let authority = crate::reflect::stdlib_authority();
    all.as_array()
        .into_iter()
        .flatten()
        .filter(|m| m["type"] == "operation")
        .filter_map(|m| {
            let body = &m["body"];
            let name = body["memberName"].as_str()?;
            if !SERVED.contains(&name) { return None; }
            Some(p::OperationDecl {
                package_authority: Some(authority.clone()),
                member_name: name.to_string(),
                about: str_opt(body.get("about")),
                parameters: body["signature"]["parameters"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|pd| p::ParameterDecl {
                        name: str_opt(pd.get("name")).unwrap_or_default(),
                        ty: raw(&pd["type"]),
                        required: pd.get("required").and_then(Value::as_bool),
                        about: str_opt(pd.get("about")),
                        metadata: raw_opt(pd.get("metadata")),
                    })
                    .collect(),
                pure: body.get("pure").and_then(Value::as_bool),
                safe: body.get("safe").and_then(Value::as_bool),
                idempotent: body.get("idempotent").and_then(Value::as_bool),
                atomic: body.get("atomic").and_then(Value::as_bool),
                metadata: raw_opt(m.get("metadata")),
                address: Some(address(name)),
                ..Default::default()
            })
        })
        .collect()
}

/// Why a stdlib call makes no answer: a fault in the whole request, as a bare Problem.
#[derive(Debug)]
pub struct Fault(pub Box<p::BdpError>);

impl Fault {
    pub fn param(param: &str, detail: impl Into<String>) -> Self {
        Fault(Box::new(p::BdpError::InvalidParameter { param: param.into(), detail: detail.into() }))
    }
    pub fn unprocessable(detail: impl Into<String>) -> Self {
        Fault(Box::new(p::BdpError::Unprocessable(detail.into())))
    }
}

impl From<p::BdpError> for Fault {
    fn from(e: p::BdpError) -> Self {
        Fault(Box::new(e))
    }
}

/// Decode before binding to the member's signature.
pub fn arguments(request: &[u8]) -> Result<Map<String, Value>, Fault> {
    p::named_arguments(request).map_err(|e| Fault(Box::new(e)))
}

/// A `scope` argument must name the scope the call was sent to (asdesired "How a service answers
/// stdlib", bdp#871 d7dfb716): absent or `null`, or this service's own scope URL. Another scope is
/// forwarded where a service can; this binding cannot, so it refuses rather than answer for the
/// wrong place.
fn this_scope(v: Option<&Value>, base: &str) -> Result<(), Fault> {
    let same = |u: &str| u.trim_end_matches('/') == base.trim_end_matches('/');
    match v {
        None | Some(Value::Null) => Ok(()),
        Some(Value::String(u)) if same(u) => Ok(()),
        Some(other) => Err(Fault::param(
            "scope",
            format!("{other} is not the scope this call was sent to ({base}); this service does not forward"),
        )),
    }
}

/// The answer, as a successful `call` outcome.
pub fn success(v: &Value) -> p::Outcome<p::CallValue, p::Refusal> {
    let bytes = serde_json::to_vec(v).expect("a stdlib answer serializes");
    p::Outcome::Ok(p::CallValue::Reply(p::Reply(p::RawJson(bytes::Bytes::from(bytes)))))
}

/// Refuse invalid arguments before opening a write frame. Reads never open one.
pub(crate) fn validate_write(member: &str, base: &str, request: &[u8]) -> Result<(), Fault> {
    let a = arguments(request)?;
    this_scope(a.get("scope"), base)?;
    match member {
        "stdlib/create" => args::parse::<args::Create>(a).map(drop),
        "stdlib/update" => args::parse::<args::Update>(a).map(drop),
        "stdlib/delete" => {
            let delete = args::parse::<args::Delete>(a)?;
            if delete.cascade == Some(true) { return Err(Fault::param("cascade", "not offered by this scope")); }
            Ok(())
        },
        _ => Err(Fault::param("member", "unknown write")),
    }
}

/// Answer `member` over `scope`, every resource in its wire form against `base`.
pub async fn answer<S: p::BdpScope>(
    scope: &S,
    base: &str,
    member: &str,
    request: &[u8],
) -> Result<p::Outcome<p::CallValue, p::Refusal>, Fault> {
    answer_with_catalog(scope,base,member,request,None,None).await
}

pub(crate) async fn answer_with_catalog<S:p::BdpScope>(
    scope:&S,base:&str,member:&str,request:&[u8],catalog:Option<crate::reflect::Catalog>,
    intrinsics:Option<Vec<Value>>,
)->Result<p::Outcome<p::CallValue,p::Refusal>,Fault>{
    let a = arguments(request)?;
    this_scope(a.get("scope"), base)?;
    let ctx = ops::Ctx { scope, base, intrinsics:intrinsics.as_deref() };
    let v = match member {
        "stdlib/show" => ctx.show(args::parse(a)?,catalog).await?,
        "stdlib/query" => {
            if a.get("where").is_none_or(Value::is_null) {return Err(Fault::param("where","expected query predicate"))}
            ctx.list(args::parse(a)?).await?
        }
        "stdlib/search" | "stdlib/graph" =>
            standard_ops::read(&ctx,member,a).await?,
        "stdlib/list" => ctx.list(args::parse(a)?).await?,
        "stdlib/count" => ctx.count(args::parse(a)?).await?,
        "stdlib/create" => ctx.create(args::parse(a)?).await?,
        "stdlib/update" => ctx.update(args::parse(a)?).await?,
        "stdlib/delete" => ctx.delete(args::parse(a)?).await?,
        "stdlib/versions" => ctx.versions(args::parse(a)?).await?,
        other => return Err(Fault::from(p::BdpError::NotFound(p::ResourceId::head(p::Scope::This, p::Id(address(other).into()))))),
    };
    Ok(success(&v))
}
