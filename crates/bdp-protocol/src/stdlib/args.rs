//! One typed struct per stdlib operation, its parameters as asdesired declares them. An argument
//! the operation does not declare is refused (`invalid-parameter`), and a test checks each
//! struct's names against the catalog the binding advertises, so the two cannot drift apart.
//!
//! `scope` is accepted and not read: the connection already names the scope.

use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::{Map, Value};

use super::Fault;

/// Read `T` from a call's arguments.
pub fn parse<T: DeserializeOwned>(a: Map<String, Value>) -> Result<T, Fault> {
    serde_json::from_value(Value::Object(a)).map_err(|e| {
        let msg = e.to_string();
        let param = msg.split('`').nth(1).unwrap_or("arguments").to_string();
        Fault::param(&param, msg)
    })
}

/// A Core `SortKey`: a root-addressed field and a direction.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SortKey {
    pub field: Vec<String>,
    #[serde(default)]
    pub direction: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Show {
    #[serde(default)]
    pub scope: Option<Value>,
    #[serde(default)]
    pub refs: Option<Vec<Value>>,
    #[serde(default)]
    pub current: Option<bool>,
    #[serde(default)]
    pub as_of: Option<String>,
    #[serde(default)]
    pub select: Option<Value>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct List {
    #[serde(default)]
    pub scope: Option<Value>,
    #[serde(default, rename = "where")]
    pub where_: Option<Value>,
    #[serde(default)]
    pub sort: Option<Vec<SortKey>>,
    #[serde(default)]
    pub limit: Option<i64>,
    #[serde(default)]
    pub select: Option<Value>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Count {
    #[serde(default)]
    pub scope: Option<Value>,
    #[serde(default, rename = "where")]
    pub where_: Option<Value>,
    #[serde(default)]
    pub group_by: Option<Vec<String>>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Create {
    #[serde(default)]
    pub scope: Option<Value>,
    #[serde(rename = "type")]
    pub type_: String,
    #[serde(default)]
    pub authority: Option<Value>,
    #[serde(default)]
    pub body: Option<Value>,
    #[serde(default)]
    pub requested_id: Option<Value>,
    #[serde(default)]
    pub metadata: Option<Value>,
    #[serde(default)]
    pub idempotency_key: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Update {
    pub refs: Vec<Value>,
    #[serde(default)]
    pub set: Option<Value>,
    #[serde(default)]
    pub unset: Option<Vec<Vec<String>>>,
    #[serde(default)]
    pub if_revision: Option<String>,
    #[serde(default)]
    pub precondition: Option<Value>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Delete {
    pub refs: Vec<Value>,
    #[serde(default)]
    pub if_revision: Option<String>,
    #[serde(default)]
    pub precondition: Option<Value>,
    #[serde(default)]
    pub cascade: Option<bool>,
    #[serde(default)]
    pub dry_run: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Versions {
    #[serde(default)]
    pub scope: Option<Value>,
    #[serde(rename = "ref")]
    pub ref_: Value,
}

/// Each struct's parameter names, for the drift test against the advertised catalog.
pub const NAMES: &[(&str, &[&str])] = &[
    ("stdlib/show", &["scope", "refs", "current", "asOf", "select"]),
    ("stdlib/list", &["scope", "where", "sort", "limit", "select"]),
    ("stdlib/count", &["scope", "where", "groupBy"]),
    ("stdlib/create", &["scope", "type", "authority", "body", "requestedId", "metadata", "idempotencyKey"]),
    ("stdlib/update", &["refs", "set", "unset", "ifRevision", "precondition"]),
    ("stdlib/delete", &["refs", "ifRevision", "precondition", "cascade", "dryRun"]),
    ("stdlib/versions", &["scope", "ref"]),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reflected_read_parameters_expand_until_recursion() {
        let ops = super::super::members();
        let schema = |op: &str, param: &str| {
            let m = ops.iter().find(|m| m.member_name == op).unwrap();
            let p = m.parameters.iter().find(|p| p.name == param).unwrap();
            serde_json::from_slice::<Value>(&p.ty.0).unwrap()
        };
        let scope = schema("stdlib/show", "scope");
        assert_eq!(scope["kind"], "union");
        assert_eq!(scope["options"][1]["constraints"]["format"], "uri");
        let select = schema("stdlib/list", "select");
        assert_eq!(select["kind"], "record");
        assert_eq!(select["open"], false);
        let sort = schema("stdlib/list", "sort");
        assert_eq!(sort["element"]["kind"], "record");
        let field = schema("stdlib/count", "groupBy");
        assert_eq!(field["kind"], "array");
        assert_eq!(field["element"]["of"], "string");
        assert_eq!(sort["element"]["properties"][0]["type"], field);
        let query = schema("stdlib/list", "where");
        assert_eq!(query["kind"], "d-u");
        let arms = query["arms"].as_array().unwrap();
        let payload = |tag: &str| &arms.iter().find(|a| a["tag"] == tag).unwrap()["payload"];
        let recursive = &payload("all")["properties"][0]["type"]["element"];
        assert_eq!(recursive["kind"], "json-type");
        assert_eq!(recursive["id"], "#/$defs/QueryExpr");
        assert_eq!(payload("cond")["properties"][0]["type"]["kind"], "d-u");
    }

    /// Each served operation's parameters, as the advertised catalog declares them, are exactly the
    /// names its struct reads, and the struct takes every one of them.
    #[test]
    fn each_struct_reads_exactly_the_catalog_parameters() {
        let members = super::super::members();
        assert_eq!(members.len(), super::super::SERVED.len(), "every served operation is in the catalog");
        for m in &members {
            let declared: Vec<&str> = m.parameters.iter().map(|p| p.name.as_str()).collect();
            let (_, names) = NAMES.iter().find(|(n, _)| *n == m.member_name).unwrap_or_else(|| panic!("{} has no struct", m.member_name));
            assert_eq!(&declared[..], *names, "{}", m.member_name);
            for name in declared {
                let one: Map<String, Value> = [(name.to_string(), Value::Null)].into_iter().collect();
                let err = match m.member_name.as_str() {
                    "stdlib/show" => parse::<Show>(one).err(),
                    "stdlib/list" => parse::<List>(one).err(),
                    "stdlib/count" => parse::<Count>(one).err(),
                    "stdlib/create" => parse::<Create>(one).err(),
                    "stdlib/update" => parse::<Update>(one).err(),
                    "stdlib/delete" => parse::<Delete>(one).err(),
                    "stdlib/versions" => parse::<Versions>(one).err(),
                    other => panic!("{other}: add it here"),
                };
                if let Some(Fault(e)) = err {
                    assert!(!format!("{e:?}").contains("unknown field"), "{}: `{name}` is not read: {e:?}", m.member_name);
                }
            }
        }
    }
}
