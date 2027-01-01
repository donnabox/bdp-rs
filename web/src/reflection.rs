use super::*;
use std::{collections::HashSet, sync::OnceLock};
pub struct Reflection {
    pub base: String,
    pub caps: Value,
    pub rows: Vec<Value>,
    pub packages: Vec<Value>,
}
fn whole(base: &String, doc: &Value, v: &Value) -> bool {
    local_identity(base, &v["id"])
        && v["id"]["id"].as_str().is_some_and(|s| id_path(s).is_ok())
        && v["type"].is_string()
        && match (doc["scope"]["revisionModel"].as_str(), v["id"].get("rev")) {
            (Some("versioned"), Some(pin)) => pin.as_str().is_some_and(|v| !v.is_empty()),
            (Some("versioned"), None) => v["storageClass"] == "intrinsic",
            (_, pin) => pin.is_none(),
        }
        && v.get("body")
            .is_some_and(|body| body.is_null() == (v["retired"] == true))
}

fn local_identity(base: &String, id: &Value) -> bool {
    let scope = &id["scope"];
    scope.is_null() || scope.as_str() == Some(base.as_str())
}

impl Reflection {
    pub fn binding(&self, row: &Value) -> Option<&Value> {
        let op = &row["body"];
        let key = op["memberName"].as_str()?;
        let definition = &op["definition"];
        let local = |id: &Value| {
            id.get("scope")
                .is_none_or(|s| s.as_str() == Some(self.base.as_str()))
        };
        if !local(definition)
            || definition["id"].as_str()?.trim().is_empty()
            || crate::id_path(definition["id"].as_str()?).is_err()
            || definition["rev"].as_str()?.trim().is_empty()
            || op["packageAuthority"].as_str()?.is_empty()
        {
            return None;
        }
        let mut matches = self.packages.iter().filter(|pkg| {
            let body = &pkg["body"];
            body["packageAuthority"] == op["packageAuthority"]
                && body["members"][key]["id"] == row["id"]["id"]
        });
        let pkg = matches.next()?;
        let body = &pkg["body"];
        let pin = &body["definition"];
        let name = body["name"].as_str()?;
        static RESOURCE: OnceLock<jsonschema::Validator> = OnceLock::new();
        static PACKAGE: OnceLock<jsonschema::Validator> = OnceLock::new();
        if matches.next().is_some()
            || pkg["type"] != "Package"
            || pkg["authority"] != MODEL
            || !whole(&self.base, &self.caps, pkg)
            || !RESOURCE
                .get_or_init(|| create::compile("Resource"))
                .is_valid(pkg)
            || !PACKAGE
                .get_or_init(|| {
                    let mut schema: Value = serde_json::from_str(include_str!("contract.json"))
                        .expect("embedded Model contract");
                    schema["$ref"] = serde_json::json!("#/$defs/model.Package");
                    jsonschema::validator_for(&schema).expect("embedded Package schema")
                })
                .is_valid(body)
            || !local(pin)
            || pin["id"] != definition["id"]
            || pin["rev"] != definition["rev"]
            || self.packages.iter().any(|other| {
                !std::ptr::eq(other, pkg)
                    && (other["id"]["id"] == pkg["id"]["id"] || other["body"]["name"] == name)
            })
        {
            return None;
        }
        Some(pkg)
    }

    pub fn domains(&self) -> impl Iterator<Item = &Value> {
        // An ID claimed by a non-domain row cannot become a domain route
        // simply because its other claimant has a visible placement.
        let excluded: HashSet<_> = self
            .rows
            .iter()
            .filter(|r| {
                r["authority"] != MODEL
                    || !r["body"]["packageAuthority"].is_string()
                    || r["body"]["packageAuthority"] == CORE
            })
            .filter_map(|r| r["id"]["id"].as_str())
            .collect();
        self.rows.iter().filter(move |r| {
            r["id"]["id"]
                .as_str()
                .is_some_and(|id| !excluded.contains(id))
        })
    }
}
include!("dispatch.rs");
