//! Opt-in Core installation from BDP 0f52b3a4. The outer server owns replay.
use crate::{
    stdlib,
    wire::{WireRep, WireResourceId},
};
use bdp_primitives::{
    self as p, BdpError as Error, BdpScope, Guards, Id, RequestedId, ResourceId, Write,
};
use serde_json::{json, Value};
use std::{collections::BTreeMap, sync::OnceLock};
type Result<T> = std::result::Result<T, Error>;
fn invalid(detail: impl ToString) -> Error {
    Error::InvalidParameter {
        param: "arguments".into(),
        detail: detail.to_string(),
    }
}
fn be(e: impl ToString) -> Error {
    Error::Backend(e.to_string())
}
fn raw(v: &Value) -> p::RawJson {
    p::RawJson(v.to_string().into())
}
fn decode<T: serde::de::DeserializeOwned>(v: &Value) -> Result<T> {
    serde_json::from_value(v.clone()).map_err(invalid)
}

pub(super) const PREFIX: &str = "sys/packages/core/";
const MAX: u64 = 50;
const CONDITIONS: [&str; 2] = ["compare", "is-type"];

struct Catalog {
    ops: Vec<p::OperationDecl>,
    checks: BTreeMap<(String, String), jsonschema::Validator>,
}
fn catalog() -> &'static Catalog {
    static CACHE: OnceLock<Catalog> = OnceLock::new();
    CACHE.get_or_init(|| {
        let data: Value = serde_json::from_str(include_str!("rc51.json")).unwrap();
        let auth: WireResourceId = decode(&data["authority"]).unwrap();
        let mut checks = BTreeMap::new();
        let mut ops = Vec::new();
        for (name, body) in data["members"].as_object().unwrap() {
            let list = name == "list";
            let read = list || name == "show";
            let parameters = body["parameters"]
                .as_array()
                .unwrap()
                .iter()
                .map(|f| {
                    let key = f["name"].as_str().unwrap().to_owned();
                    let schema: Value =
                        serde_json::from_str(f["type"]["jsonSchema"]["text"].as_str().unwrap())
                            .unwrap();
                    checks.insert(
                        (name.clone(), key.clone()),
                        jsonschema::validator_for(&schema).unwrap(),
                    );
                    p::ParameterDecl {
                        name: key,
                        ty: raw(&f["type"]),
                        required: f["required"].as_bool(),
                        metadata: None,
                        about: None,
                    }
                })
                .collect();
            ops.push(p::OperationDecl {
                package_authority: Some(auth.to_trait()),
                member_name: name.clone(),
                metadata: Some(raw(&json!({"extern":{"cli":{"mount":"core"}}}))),
                address: Some(format!("{PREFIX}{name}")),
                parameters,
                success: Some(raw(&body["success"])),
                response_format: Some(vec!["json".into()]),
                limits_for: list.then(|| "0.2.3".into()),
                limits: list.then(|| {
                    raw(&json!({"conditions":CONDITIONS,"selector":false,"maxLimit":MAX}))
                }),
                safe: Some(read),
                pure: Some(false),
                atomic: Some(!read),
                ..Default::default()
            });
        }
        Catalog { ops, checks }
    })
}
pub(super) fn installed(scope: &impl BdpScope, name: &str) -> bool {
    match name {
        "show" => true,
        "list" => stdlib::supported("stdlib/list", &scope.capabilities()),
        "create" | "update" => scope.supports_core_write() || scope.external_core_writer(),
        "delete" => scope.supports_core_write(),
        _ => false,
    }
}
pub(super) fn operations(scope: &impl BdpScope) -> Vec<p::OperationDecl> {
    let mut ops = scope.operations();
    ops.extend(
        catalog()
            .ops
            .iter()
            .filter(|op| installed(scope, &op.member_name))
            .cloned(),
    );
    {
        let kind = scope.primary_resource_type();
        for op in ops
            .iter_mut()
            .filter(|op| op.call_address().starts_with(PREFIX))
        {
            op.metadata = Some(raw(
                &json!({"extern":{"cli":{"mount":"","aliases":[format!("core/{}",op.member_name)]}}}),
            ));
            for param in &mut op.parameters {
                let meta = match param.name.as_str() {
                    "target" => {
                        json!({"lumen":{"type":"ResourceRef"},"extern":{"cli":{"positional":0,"flag":"target"}}})
                    }
                    "type" if op.member_name == "create" && kind.is_some() => {
                        json!({"lumen":{"type":"PathString"},"extern":{"cli":{"default":kind}}})
                    }
                    "type" => json!({"lumen":{"type":"PathString"}}),
                    "dryRun" | "cascade" | "upsert" => json!({"lumen":{"type":"bool"}}),
                    "ifRevision" => json!({"lumen":{"type":"Rev"}}),
                    _ => continue,
                };
                param.metadata = Some(raw(&meta));
            }
        }
    }
    {
        for mut member in crate::standard::stdlib_members() {
            let Some(name) = member.member_name.strip_prefix("stdlib/") else {
                continue;
            };
            if !stdlib::supported(&member.member_name, &scope.capabilities())
                || ops
                    .iter()
                    .any(|d| d.call_address() == member.call_address())
            {
                continue;
            }
            member.parameters.retain(|p| p.name != "scope");
            if member.response_format.is_none(){
                member.metadata = Some(raw(&json!({"extern":{"cli":{"mount":"stdlib"}}})));
                member.safe = Some(matches!(name, "show" | "list" | "versions"));
            }
            member.member_name = name.to_string();
            ops.push(member);
        }
    }
    if scope.external_core_writer() {
        for op in &mut ops {
            if matches!(op.member_name.as_str(), "create" | "update") {
                op.atomic = None;
            }
        }
    }
    ops
}
pub(super) fn check_parameter(name: &str, key: &str, v: &Value) -> Result<()> {
    if !catalog()
        .checks
        .get(&(name.to_owned(), key.to_owned()))
        .is_some_and(|c| c.is_valid(v))
    {
        return Err(invalid(format!("invalid Core {name}.{key}")));
    }
    Ok(())
}
pub(super) fn validate(name: &str, a: &Value, base: &str, rc6: bool) -> Result<()> {
    let decl = catalog()
        .ops
        .iter()
        .find(|d| d.member_name == name)
        .ok_or_else(|| invalid("unknown operation"))?;
    for param in &decl.parameters {
        if param.required == Some(true) && a.get(&param.name).is_none() {
            return Err(invalid(format!("missing {}", param.name)));
        }
    }
    for (k, v) in a
        .as_object()
        .ok_or_else(|| invalid("expected named arguments"))?
    {
        check_parameter(name, k, v)?;
    }
    if let Some(target) = a.get("target") {
        local(target, base, true)?;
    }
    if name == "list" {
        if a.get("select").is_some() {
            return Err(invalid("selection unavailable"));
        }
        if a.get("limit")
            .is_some_and(|v| !v.as_u64().is_some_and(|n| n <= MAX))
        {
            return Err(invalid("limit outside installed bounds"));
        }
        for cond in a["where"].as_array().into_iter().flatten() {
            if !cond["kind"]
                .as_str()
                .is_some_and(|k| CONDITIONS.contains(&k) || (rc6 && k == "missing"))
            {
                return Err(invalid("unsupported condition"));
            }
        }
    }
    Ok(())
}

pub(super) fn local(v: &Value, base: &str, write: bool) -> Result<ResourceId> {
    let mut r: WireResourceId = decode(v)?;
    if let Some(scope) = r.scope.take() {
        if base.is_empty() || scope != base {
            return Err(invalid("foreign target"));
        }
    }
    if write {
        writable(&r.id)?;
        if v.get("rev").is_some() {
            return Err(invalid("pinned write target"));
        }
    }
    Ok(r.to_trait())
}
fn writable(id: &str) -> Result<()> {
    if id.split('/').any(|s| matches!(s, "" | "." | ".." | "-"))
        || matches!(id.split('/').next(), Some("sys" | "bdp"))
    {
        return Err(invalid("invalid or reserved write id"));
    }
    Ok(())
}
fn wire(rep: &p::Resource, base: &str) -> Result<Value> {
    serde_json::to_value(WireRep::from_trait(rep).served_from(base)).map_err(be)
}
pub(super) async fn run(
    scope: &impl BdpScope,
    base: &str,
    name: &str,
    mut a: Value,
    intrinsics: Option<Vec<Value>>,
) -> Result<Value> {
    match name {
        "list" => {
            let n = a["limit"].as_u64().unwrap_or_default();
            // Ask for one extra row when all matches were requested. Never truncate silently.
            if n == 0 {
                a["limit"] = json!(MAX + 1)
            }
            if let Some(conditions) = a.get("where").and_then(Value::as_array) {
                let mut of = Vec::new();
                for cond in conditions {
                    of.push(json!({"kind":"cond","condition":cond}))
                }
                a["where"] = json!({"kind":"all","of":of})
            }
            a["scope"] = Value::Null;
            let req = serde_json::to_vec(&json!({"arguments":a})).map_err(be)?;
            let p::Outcome::Ok(p::CallValue::Reply(reply)) =
                stdlib::answer_with_catalog(scope, base, "stdlib/list", &req, None, intrinsics)
                    .await
                    .map_err(|e| *e.0)?
            else {
                return Err(Error::Backend("list did not settle".into()));
            };
            let rows: Vec<Value> = serde_json::from_slice(&reply.0 .0).map_err(be)?;
            if rows.len() > MAX as usize {
                return Err(Error::LimitExceeded {
                    capability: "core/list".into(),
                    limit: "maxLimit".into(),
                    detail: format!("more than {MAX} matches"),
                });
            }
            Ok(Value::Array(rows))
        }
        "create" | "update" | "delete" => write(scope, base, name, &a, intrinsics.as_deref()).await,
        _ => Err(invalid("unknown Core operation")),
    }
}

fn edit(old: Option<Value>, change: Option<&Value>) -> Result<Value> {
    let Some(change) = change else {
        return Ok(old.unwrap_or_else(|| json!({})));
    };
    match change["kind"].as_str() {
        Some("replace") => Ok(change["value"].clone()),
        Some("merge") => {
            let mut v = old.unwrap_or_else(|| json!({}));
            v.as_object_mut()
                .ok_or_else(|| invalid("merge requires a record"))?
                .extend(
                    change["value"]
                        .as_object()
                        .ok_or_else(|| invalid("merge value must be a record"))?
                        .clone(),
                );
            Ok(v)
        }
        Some("jsonpatch") => {
            let mut v = old.ok_or_else(|| invalid("patch requires a live value"))?;
            bdp_jsonpatch::apply_patch(&mut v, &change["operations"]).map_err(invalid)?;
            Ok(v)
        }
        _ => Err(invalid("unknown edit")),
    }
}

fn body(a: &Value, old: Option<&p::Resource>, create: bool) -> Result<p::CreateBody> {
    if a.get("type") == Some(&Value::Null) {
        return Err(invalid("type cannot be cleared"));
    }
    let kind = a["type"]
        .as_str()
        .or_else(|| old.map(|r| r.r#type.0.as_ref()))
        .ok_or_else(|| invalid("explicit type required for new state"))?;
    let authority = match a.get("authority") {
        None if old.is_some_and(|r| r.r#type.0.as_ref() == kind) => {
            old.and_then(|r| r.authority.clone())
        }
        None if matches!(kind.split('/').next(), Some("core" | "stdlib")) => {
            return Err(invalid("no matching installed BeadType"));
        }
        None => None,
        Some(Value::Null) => None,
        Some(v) => {
            let auth = decode::<WireResourceId>(v)?;
            if auth.rev.is_some() {
                return Err(invalid(
                    "pinned type authority cannot be preserved by this store",
                ));
            }
            Some(auth.to_trait())
        }
    };
    let parse = |v: &p::RawJson| serde_json::from_slice(&v.0).map_err(be);
    let (data, meta) = if create {
        (
            a.get("body").cloned().unwrap_or_else(|| json!({})),
            a.get("metadata").cloned().unwrap_or_else(|| json!({})),
        )
    } else {
        let previous = old.map(|r| parse(&r.body)).transpose()?;
        let metadata = old
            .and_then(|r| r.metadata.as_ref())
            .map(parse)
            .transpose()?;
        (
            edit(previous, a.get("body"))?,
            edit(metadata, a.get("metadata"))?,
        )
    };
    if !meta.is_object() {
        return Err(invalid("metadata must be a record"));
    }
    Ok(p::CreateBody {
        authority,
        r#type: p::Kind(kind.into()),
        body: raw(&data),
        metadata: Some(raw(&meta)),
    })
}

async fn write(scope: &impl BdpScope, base: &str, name: &str, a: &Value, catalog: Option<&[Value]>) -> Result<Value> {
    let target = a.get("target").map(|t| local(t, base, true)).transpose()?;
    let preview = a["dryRun"] == true;
    let permanent = matches!(scope.scope_capabilities().id_model, p::IdModel::Permanent);
    let mut guards = Guards {
        if_revision: a["ifRevision"].as_str().map(|r| p::Rev(r.into())),
        precondition: a
            .get("precondition")
            .map(|v| stdlib::query::filter(v, "precondition").map_err(|e| *e.0))
            .transpose()?,

        ..Default::default()
    };
    let allow_missing =
        a["upsert"] == true && guards.if_revision.is_none() && guards.precondition.is_none();
    // Keep revision precedence and all other conjuncts in the store. Evaluate
    // type clauses against the very same locked head, including for previews.
    let mut type_checks = p::Filter::default();
    if let (Some(_), Some(filter)) = (catalog, guards.precondition.as_mut()) {
        filter.0.retain(|c| {
            if matches!(c.innermost(), p::ListCondition::IsType { .. }) {
                type_checks.0.push(c.clone());
                return false;
            }
            true
        });
        if filter.0.is_empty() {
            guards.precondition = None;
        }
    }
    let hierarchy = (!type_checks.0.is_empty()).then(|| {
        stdlib::cond::Hierarchy::of(&scope.types()).with_catalog(catalog.unwrap_or_default())
    });
    let (id, receipt) = scope
        .core_write(target.as_ref(), preview, allow_missing, &guards, |old| {
            if let Some(types) = &hierarchy {
                let old = old.ok_or_else(|| invalid("type guard requires a live resource"))?;
                if !stdlib::cond::matches(&wire(old, base)?, &type_checks, types).map_err(invalid)? {
                    return Err(Error::PreconditionFailed {
                        id: old.id.clone(),
                        detail: "current type does not satisfy precondition".into(),
                    });
                }
            }
            let w = if name == "create" {
                let requested = if let Some(req) = a.get("requestedId") {
                    let id = req["value"]
                        .as_str()
                        .ok_or_else(|| invalid("missing requested id"))?;
                    writable(id)?;
                    Some(match req["kind"].as_str() {
                        Some("exact") => RequestedId::Exact(Id(id.into())),
                        Some("prefix") => RequestedId::Prefix(id.into()),
                        _ => return Err(invalid("invalid requestedId")),
                    })
                } else {
                    None
                };
                Write::Create {
                    requested,
                    body: body(a, None, true)?,
                }
            } else {
                let target = target.clone().ok_or_else(|| invalid("target required"))?;
                let upsert = a["upsert"] == true;
                if old.is_none() && !upsert {
                    return Err(Error::NotFound(target));
                }
                let guards = Guards {
                    revive: permanent && upsert && old.is_none(),
                    ..guards.clone()
                };
                if name == "delete" {
                    Write::Delete { target, guards }
                } else {
                    Write::Put {
                        target,
                        body: body(a, old, false)?,
                        guards,
                    }
                }
            };
            Ok(w)
        })
        .await?;
    if let Some(rep) = receipt {
        wire(&rep, base)
    } else {
        Ok(
            json!({"affected":[WireResourceId::from_trait(&id)],"cascadeRequired":false,"dryRun":preview}),
        )
    }
}

pub(super) fn authority() -> Value {
    serde_json::to_value(WireResourceId::from_trait(
        catalog().ops[0].package_authority.as_ref().unwrap(),
    ))
    .unwrap()
}
