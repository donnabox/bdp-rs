//! asdesired's `stdlib/*` operations (gastownhall/bdp#871), served by this binding for EVERY scope.
//!
//! Each operation is composed from Core primitives the scope already has (`get`, `list`,
//! `create`, `patch`, `delete`, `revisions`), so inmem, fs, pg, dolt, terminus, the as-built
//! bridge, a remote and the GitHub head all answer it the same way. A scope that implements an
//! operation itself DECLARES it (`BdpScope::operations`) and answers it through its own `call`, and
//! the binding defers to that, so a backend can push a query down to its index. A remote declares
//! nothing, so it is composed here over the upstream's primitives, and its lists open this
//! binding's channels, which `pull` here reads.
//!
//! Where asdesired leaves an operation's meaning open, this module says so at the place it
//! decides, and the decision is agreed with the bd serve side so the two services answer alike.
//!
//! The typed surface is [`args`]: one struct per operation, read from the `Request` with unknown
//! arguments refused, so a parameter the spec renames fails a test here rather than being dropped.

pub mod args;
pub mod cond;
mod ops;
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
        "stdlib/list" | "stdlib/count" => caps.iter().any(|c| matches!(c, List(_))),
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
    SERVED.iter().copied().find(|m| *m == member)
}

/// The asdesired catalog's stdlib members this binding serves, as `reflect` declares them. Lowered
/// from `specs/generated/callables/asdesired.callables.json` by
/// `scripts/asdesired-fixture/gen.py --stdlib`; `SOURCE.md` beside it names the commit.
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
            served(name)?;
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

/// A `Request`'s `arguments` (`[{ name, value }]`) as one object, each name at most once.
pub fn arguments(request: &[u8]) -> Result<Map<String, Value>, Fault> {
    let body: Value =
        serde_json::from_slice(request).map_err(|e| Fault::param("arguments", format!("not JSON: {e}")))?;
    let mut out = Map::new();
    for a in body.get("arguments").and_then(Value::as_array).into_iter().flatten() {
        let name = a.get("name").and_then(Value::as_str).ok_or_else(|| Fault::param("arguments", "an argument has no `name`"))?;
        let value = a.get("value").cloned().unwrap_or(Value::Null);
        if out.insert(name.to_string(), value).is_some() {
            return Err(Fault::param(name, "given more than once"));
        }
    }
    Ok(out)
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

/// Answer `member` over `scope`, every resource in its wire form against `base`.
///
/// `pager` cuts a list's first window from every value it holds, opening a Core channel when more
/// remain, so the answer's `cursor` resumes through `pull` and a first answer carries `channel`.
pub async fn answer<S: p::BdpScope>(
    scope: &S,
    base: &str,
    pager: &(dyn Fn(Vec<Value>, Option<u32>) -> Value + Sync),
    member: &str,
    request: &[u8],
) -> Result<p::Outcome<p::CallValue, p::Refusal>, Fault> {
    let a = arguments(request)?;
    this_scope(a.get("scope"), base)?;
    let ctx = ops::Ctx { scope, base, pager };
    let v = match member {
        "stdlib/show" => ctx.show(args::parse(a)?).await?,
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
