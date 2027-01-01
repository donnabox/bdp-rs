//! Offline trust input for versioned anonymous development scopes. An operator
//! attests exact local bytes. Neither the digest nor an ID is learned via HTTP.
mod inline;
mod resolve;
mod placement;
pub use placement::published_paths;
mod visible;
pub use visible::{Addressed, Reflection, Route, Selected, Selection};
mod verify;
use super::{VERSION, binding::Member, id_path};
use crate::server::operation::unique_names;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct File {
    scope: String,
    version: String,
    core: String,
    records: Vec<Value>,
    type_refs: Vec<Value>,
}

#[derive(Clone)]
pub struct Operator {
    scope: String,
    core: String,
    points: BTreeMap<String, Value>,
    types: BTreeMap<String, Value>,
    package_path: Option<String>,
    inline_types: Option<BTreeMap<String, Value>>,
}

fn text(v: &Value) -> Result<&str, String> {
    v.as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "missing binding field".into())
}

fn reference(v: &Value) -> Result<String, String> {
    let id = text(&v["id"])?;
    id_path(id)?;
    let mut expected = json!({"id":id});
    if let Some(rev) = v.get("rev") {
        expected["rev"] = json!(text(rev)?);
    }
    if &expected != v {
        return Err("expected a local reference".into());
    }
    Ok(id.to_owned())
}

fn exact<'a>(
    points: &'a BTreeMap<String, Value>,
    id: &Value,
    kind: &str,
) -> Result<&'a Value, String> {
    let r = points
        .get(&reference(id)?)
        .ok_or("missing package or definition")?;
    if r["type"] != kind || r["id"] != *id || id.get("rev").is_none() {
        return Err("wrong declaration pin".into());
    }
    Ok(r)
}

const MODEL_TYPES: [&str; 9] = [
    "Bead",
    "PackageMember",
    "Type",
    "GraphType",
    "BeadType",
    "RelationshipType",
    "Operation",
    "PackageDefinition",
    "Package",
];

fn complete(name: &str, members: &serde_json::Map<String, Value>) -> bool {
    match name {
        "core" => {
            members.len() == 12 + usize::from(members.contains_key("invoke"))
                && members.contains_key("Alias")
        }
        "model" => {
            MODEL_TYPES.iter().all(|key| members.contains_key(*key))
                && members.len()
                    == MODEL_TYPES.len() + usize::from(members.contains_key("Relationship"))
        }
        _ => false,
    }
}

fn durable(row: &Value) -> bool {
    row.get("storageClass").is_none_or(|c| c == "durable")
}

impl Operator {
    /// Validate independently approved bytes for the exact scope argument.
    /// A digest obtained alongside an untrusted file is not an approval.
    pub fn load(scope: &str, bytes: &[u8], digest: &str) -> Result<Self, String> {
        if bytes.len() > 4 * 1024 * 1024
            || super::catalog::digest(bytes) != digest
            || !unique_names(bytes)
        {
            return Err("invalid operator file or digest".into());
        }
        let raw: Value = serde_json::from_slice(bytes).map_err(|_| "invalid operator file")?;
        let url = url::Url::parse(scope).map_err(|_| "invalid operator scope")?;
        if raw["scope"] != scope
            || url.port().is_none_or(|p| p == 0)
            || !matches!(url.path(), "/" | "/v-bdp/")
            || scope != format!("http://127.0.0.1:{}{}", url.port().unwrap(), url.path())
        {
            return Err("wrong operator scope or version".into());
        }
        if raw.get("installation").is_some() {
            return Self::inline_installation(raw);
        }
        let f: File = serde_json::from_value(raw).map_err(|_| "invalid operator file")?;
        if f.version != VERSION {
            return Err("wrong operator scope or version".into());
        }
        let mut points = BTreeMap::new();
        for r in f.records {
            if points.insert(reference(&r["id"])?, r).is_some() {
                return Err("duplicate binding".into());
            }
        }
        let mut types = BTreeMap::new();
        for r in f.type_refs {
            let id = reference(&r)?;
            if points.contains_key(&id) || types.insert(id, r).is_some() {
                return Err("ambiguous type placement".into());
            }
        }
        let value = Self {
            scope: f.scope,
            core: f.core,
            points,
            types,
            package_path: None,
            inline_types: None,
        };
        value.validate()?;
        Ok(value)
    }

    fn validate(&self) -> Result<(), String> {
        let core = self.points.get(&self.core).ok_or("missing Core")?;
        let model_ref = &core["body"]["imports"]["model"];
        let model = exact(&self.points, model_ref, "Package")?;
        let ca = text(&core["body"]["packageAuthority"])?;
        let ma = text(&model["body"]["packageAuthority"])?;
        let mut seen = BTreeSet::new();
        for (pkg, name, authority, imports) in [
            (core, "core", ca, json!({"model":model_ref})),
            (model, "model", ma, json!({})),
        ] {
            let body = &pkg["body"];
            let def = exact(&self.points, &body["definition"], "PackageDefinition")?;
            let sha = text(&def["body"]["documentSha256"])?;
            if !seen.insert(reference(&pkg["id"])?)
                || !seen.insert(reference(&def["id"])?)
                || !durable(pkg)
                || !durable(def)
                || pkg["type"] != "Package"
                || pkg["id"].get("rev").is_none()
                || pkg["authority"] != ma
                || def["authority"] != ma
                || def["body"]["packageAuthority"] != authority
                || body["name"] != name
                || body["version"] != "0.2.3"
                || body["imports"] != imports
                || sha.len() != 64
                || !sha
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            {
                return Err("invalid package or import closure".into());
            }
            let members = body["members"].as_object().ok_or("missing members")?;
            if name == "core" {
                for key in [
                    "show",
                    "list",
                    "create",
                    "update",
                    "delete",
                    "export",
                    "import",
                    "changes",
                    "types",
                    "operations",
                    "revisions",
                ] {
                    if !members
                        .get(key)
                        .and_then(|v| v["id"].as_str())
                        .is_some_and(|id| self.points.contains_key(id))
                    {
                        return Err("missing Core operation".into());
                    }
                }
            }
            if !complete(name, members) {
                return Err("incomplete member set".into());
            }
            for (key, r) in members {
                let id = reference(r)?;
                if r.get("rev").is_some() || !seen.insert(id.clone()) {
                    return Err("ambiguous member placement".into());
                }
                if self.types.contains_key(&id) && key != "invoke" {
                    continue;
                }
                let row = self.points.get(&id).ok_or("missing operation")?;
                let op = &row["body"];
                if key == "Alias"
                    || name != "core"
                    || row["type"] != "Operation"
                    || !op["signature"].is_object()
                    || row
                        .get("storageClass")
                        .is_some_and(|v| v != "durable" && v != "intrinsic")
                    || row["authority"] != ma
                    || op["memberName"] != *key
                    || op["definition"] != def["id"]
                    || op["packageAuthority"] != ca
                    || (row["storageClass"] == "intrinsic") != row["id"].get("rev").is_none()
                {
                    return Err("invalid operation placement".into());
                }
            }
        }
        if seen.len() != self.points.len() + self.types.len() {
            return Err("unbound operator entry".into());
        }
        for (name, member) in [
            ("show", Member::Show),
            ("list", Member::List),
            ("create", Member::Create),
            ("update", Member::Update),
            ("delete", Member::Delete),
        ] {
            let id = text(&core["body"]["members"][name]["id"])?;
            let op = &self.points.get(id).ok_or("missing ordinary member")?["body"];
            if op["safe"] != member.safe()
                || (!member.safe() && op["atomic"] != true)
                || !member.matches_named(&op["signature"], ca, ma)
                || matches!(member, Member::Update | Member::Delete | Member::List)
                    && (op["limitsFor"] != "0.2.3" || !op["limits"].is_object())
            {
                return Err(format!("incompatible {name} declaration"));
            }
        }
        Ok(())
    }

    fn durable_projection(&self) -> bool {
        self.inline_types.is_some()
            && self
                .points
                .values()
                .any(|row| row["type"] == "Operation" && durable(row))
    }
    pub(super) fn check_backup(&self, name: &str) -> Result<(), String> {
        if self.durable_projection() {
            return Err("durable projection supports reads only".into());
        }
        if !matches!(name, "export" | "import") {
            return Err("unknown backup member".into());
        }
        let id = self.address(name)?;
        let op = &self.points[&id]["body"];
        if op["safe"] != (name == "export")
            || op.get("atomic").is_some_and(|v| v != true)
            || op.get("limits").is_some()
            || op.get("limitsFor").is_some()
        {
            return Err(format!("incompatible Core {name}"));
        }
        // Both inline constructors populate inline_types only after they have
        // compared the entire operation (including its parameter and result
        // schemas) against the fixed documents. Inventory and both point
        // reads must still match the attested rows before transfer.
        if self.inline_types.is_some() {
            return Ok(());
        }
        let core = &self.points[&self.core]["body"];
        let ty = |key: &str| json!({"kind":"type-ref","id":{"authority":core["packageAuthority"],"memberName":key}});
        let records = json!({"kind":"sequence","element":ty("ExportRecord")});
        let boolean = json!({"kind":"scalar","of":"bool"});
        let expected = match name {
            "export" => {
                json!({"parameters":[{"name":"history","type":boolean,"required":false},{"name":"dataOnly","type":boolean,"required":false}],"success":records})
            }
            "import" => json!({"parameters":[
                {"name":"records","type":records,"required":true},
                {"name":"dryRun","type":boolean,"required":false},
                {"name":"conflict","type":ty("ImportPolicy"),"required":false}],
                "success":ty("ImportReport")}),
            _ => return Err("unknown backup member".into()),
        };
        if op["signature"] != expected {
            return Err(format!("incompatible Core {name}"));
        }
        Ok(())
    }

    pub fn scope(&self) -> &str {
        &self.scope
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const BASE: &str = "http://127.0.0.1:12457/v-bdp/";
    fn read(data: &[u8]) -> Result<Operator, String> {
        Operator::load(BASE, data, &super::super::catalog::digest(data))
    }
    #[test]
    fn reject_bad_input_before_resolution() {
        let raw=br#"{"scope":"http://127.0.0.1:12457/v-bdp/","version":"0.2.3-rc.8.1.3","core":"k","records":[],"typeRefs":[]}"#;
        let sha = super::super::catalog::digest(raw);
        assert_eq!(read(raw).err().unwrap(), "missing Core");
        for base in ["http://127.0.0.1:12457/", "http://127.0.0.1:12458/v-bdp/"] {
            assert_eq!(
                Operator::load(base, raw, &sha).err().unwrap(),
                "wrong operator scope or version"
            );
        }
        assert!(Operator::load(BASE, raw, &"0".repeat(64)).is_err());
        let dup = br#"{"scope":"a","sc\u006fpe":"b"}"#;
        assert_eq!(read(dup).err().unwrap(), "invalid operator file or digest");
        for v in [
            json!({"id":"a","rev":null}),
            json!({"id":"a","scope":BASE}),
            json!({"id":"a/-"}),
            json!({"id":"a","rev":""}),
        ] {
            assert!(reference(&v).is_err());
        }
    }
    #[test]
    fn definition_and_import_pins() {
        let key = json!({"id":"model","rev":"local"});
        let mut points = BTreeMap::new();
        points.insert("model".into(), json!({"id":key,"type":"Package"}));
        assert!(exact(&points, &key, "Package").is_ok());
        assert!(exact(&points, &key, "PackageDefinition").is_err());
        for v in [json!({"id":"model"}), json!({"id":"model","rev":"old"})] {
            assert!(exact(&points, &v, "Package").is_err());
        }
    }

    #[test]
    fn required_types_and_durable_identity() {
        let mut m = serde_json::Map::new();
        for key in MODEL_TYPES {
            m.insert(key.into(), json!({}));
        }
        assert!(complete("model", &m));
        m.insert("Relationship".into(), json!({}));
        assert!(complete("model", &m));
        for key in MODEL_TYPES {
            let mut bad = m.clone();
            bad.remove(key);
            assert!(!complete("model", &bad));
        }
        let mut core: serde_json::Map<_, _> = (0..11).map(|i| (i.to_string(), json!({}))).collect();
        assert!(!complete("core", &core));
        core.insert("Alias".into(), json!({}));
        assert!(complete("core", &core));
        core.insert("invoke".into(), json!({}));
        assert!(complete("core", &core));
        assert!(durable(&json!({})) && durable(&json!({"storageClass":"durable"})));
        for class in [Value::Null, json!("intrinsic"), json!("transient")] {
            assert!(!durable(&json!({"id":{"rev":"r"},"storageClass":class})));
        }
    }
}
