//! Shared Core view of the Issue stores. Relationships stay outside the
//! mutable field record and are never removed by a body replacement.
use crate::contract;
use bdp_primitives::*;
use bdp_protocol::stdlib::cond;
use serde_json::{json, Value};

pub const KIND: &str = "issue/issue";
pub const FIELDS: &[&str] = &[
    "title",
    "description",
    "status",
    "blocked",
    "priority",
    "issueType",
    "assignee",
    "labels",
];
pub fn invalid(detail: &str) -> BdpError {
    BdpError::InvalidParameter {
        param: "arguments".into(),
        detail: detail.into(),
    }
}
pub fn core_mutation(op: &str) -> bool {
    matches!(
        op,
        "sys/packages/core/create"
            | "sys/packages/core/update"
            | "sys/packages/core/delete"
            | "sys/packages/stdlib/create"
            | "sys/packages/stdlib/update"
            | "sys/packages/stdlib/delete"
    )
}
pub fn capabilities(versioned: bool) -> Vec<PrimitiveCapabilities> {
    use ConditionKind::*;
    vec![
        PrimitiveCapabilities::Call(CallCaps {}),
        PrimitiveCapabilities::Create(CreateCaps {
            server_allocates_id: true,
            client_proposed_id: !versioned,
            idempotency_key: false,
        }),
        PrimitiveCapabilities::Patch(PatchCaps {
            if_match: versioned,
            precondition: true,
        }),
        PrimitiveCapabilities::Delete(DeleteCaps {
            if_match: versioned,
            precondition: true,
        }),
        PrimitiveCapabilities::Get(GetCaps { selector: false }),
        PrimitiveCapabilities::List(ListCaps {
            conditions: vec![
                Compare,
                Matches,
                Has,
                Missing,
                Contains,
                ContainsAny,
                Excludes,
                IsType,
                Not,
            ],
            selector: false,
            sort: false,
            max_limit: None,
        }),
    ]
}
pub fn types() -> Vec<TypeDecl> {
    let fields = json!({"type":"object","properties":contract::field_properties(),"required":["title"],"additionalProperties":false});
    vec![TypeDecl {
        package_authority: Some(ResourceId {
            scope: Scope::Web,
            id: Id("https://pkg.gastownhall.dev/issue".into()),
            rev: Some(Rev(contract::REVISION.into())),
        }),
        member_name: "Issue".into(),
        address: Some("sys/packages/issue/Issue".into()),
        about: Some("Issue fields with Markdown description".into()),
        body_schema: contract::schema(fields),
        metadata: None,
        refines: None,
        is_abstract: Some(false),
    }]
}
pub fn resource(row: &Value) -> Resource {
    let id = &row["ref"];
    Rep {
        id: ResourceId {
            scope: Scope::This,
            id: Id(id["id"].as_str().unwrap().into()),
            rev: id["rev"].as_str().map(|r| Rev(r.into())),
        },
        authority: None,
        r#type: Kind(KIND.into()),
        body: RawJson(row["fields"].to_string().into()),
        metadata: None,
        provenance: None,
        created_at: None,
        storage_class: Some(StorageClass::Durable),
        retired: None,
    }
}
pub fn fields(body: CreateBody) -> Result<Value, BdpError> {
    if !matches!(body.r#type.0.as_ref(), KIND | "issue/Issue")
        || body.authority.is_some()
        || body
            .metadata
            .as_ref()
            .is_some_and(|m| serde_json::from_slice::<Value>(&m.0).ok() != Some(json!({})))
    {
        return Err(invalid(
            "expected issue/issue without explicit authority or metadata",
        ));
    }
    let input: Value = serde_json::from_slice(&body.body.0).map_err(|_| invalid("invalid body"))?;
    if !contract::valid("createIssue", &json!({"fields":input})) {
        return Err(invalid("invalid issue fields or missing title"));
    }
    let mut v = json!({"description":null,"status":"open","blocked":false});
    v.as_object_mut()
        .unwrap()
        .extend(input.as_object().unwrap().clone());
    Ok(v)
}
fn matches(row: &Value, filter: &Filter) -> Result<bool, BdpError> {
    let doc = json!({"id":row["ref"],"type":KIND,"body":row["fields"],"storageClass":"durable"});
    cond::matches(&doc, filter, &cond::Hierarchy::of(&types())).map_err(|e| invalid(&e))
}
pub fn guard(row: &Value, g: &Guards) -> Result<(), BdpError> {
    let id = resource(row).id;
    if let Some(expected) = &g.if_revision {
        if id.rev.is_none() {
            return Err(invalid("unversioned store"));
        }
        if id.rev.as_ref() != Some(expected) {
            return Err(BdpError::RevisionMismatch {
                id: id.clone(),
                expected: expected.clone(),
                found: id.rev,
            });
        }
    }
    if let Some(f) = &g.precondition {
        if !matches(row, f)? {
            return Err(BdpError::PreconditionFailed {
                id,
                detail: "issue does not match precondition".into(),
            });
        }
    }
    Ok(())
}
pub fn deletable(row: &Value) -> Result<(), BdpError> {
    if row["dependencies"]
        .as_array()
        .is_some_and(|a| !a.is_empty())
    {
        return Err(BdpError::PreconditionFailed {
            id: resource(row).id,
            detail: "unlink dependencies before deletion".into(),
        });
    }
    Ok(())
}
pub fn list(
    rows: Value,
    f: &Filter,
    sel: Option<&Selector>,
    page: Page,
) -> Result<BdpResult<Vec<Resource>>, BdpError> {
    reject_unsupported_selector(SelectorSite::List, sel, &capabilities(false))?;
    page.reject_from("list")?;
    let after = page
        .after
        .as_ref()
        .map(|c| std::str::from_utf8(&c.0).map_err(|_| invalid("invalid cursor")))
        .transpose()?
        .unwrap_or("");
    let mut result = vec![];
    for row in rows.as_array().unwrap() {
        if row["ref"]["id"].as_str().unwrap() > after && matches(row, f)? {
            result.push(resource(row))
        }
    }
    result.sort_by(|a, b| a.id.id.0.cmp(&b.id.id.0));
    let mut cursor = None;
    if let Some(n) = page.limit.filter(|&n| n > 0 && result.len() > n as usize) {
        result.truncate(n as usize);
        cursor = Some(Cursor(result.last().unwrap().id.id.0.to_string().into()));
    }
    let mut reply = BdpResult::ok(result);
    reply.protocol.head = Some(cursor.is_none());
    reply.protocol.cursor = cursor;
    Ok(reply)
}

// Stdlib uses envelope patches. Plan against the same locked row as Core.
pub fn patched(
    old: Option<&Resource>,
    target: ResourceId,
    patch: JsonPatch,
    guards: Guards,
) -> Result<Write, BdpError> {
    let old = old.ok_or_else(|| BdpError::NotFound(target.clone()))?;
    let body: Value = serde_json::from_slice(&old.body.0).map_err(|_| invalid("invalid issue"))?;
    let mut doc = json!({"type":KIND,"body":body,"authority":null,"metadata":{}});
    let ops = serde_json::from_slice(&patch.0 .0).map_err(|_| invalid("invalid patch"))?;
    bdp_jsonpatch::apply_representation_patch(&mut doc, &ops).map_err(BdpError::Unprocessable)?;
    if doc["type"] != KIND || !doc["authority"].is_null() || doc["metadata"] != json!({}) {
        return Err(invalid("only issue fields can be changed"));
    }
    Ok(Write::Put {
        target,
        guards,
        body: CreateBody {
            r#type: Kind(KIND.into()),
            authority: None,
            metadata: None,
            body: RawJson(doc["body"].to_string().into()),
        },
    })
}
