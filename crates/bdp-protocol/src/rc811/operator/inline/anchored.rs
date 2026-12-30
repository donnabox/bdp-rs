//! Resolve the two built-in authorities without assuming their placement.
//! This check produces a candidate only. A Call still verifies all visible
//! inventories and individual current and pinned points on the target scope.
use super::*;
use crate::rc811::catalog::{
    placed,
    protected::{Context, matches_record},
};

pub(in crate::rc811::operator) const MODEL: &str =
    "urn:bdp:rc7:5999b9c0cebb08d29e7e9b880f86b759bc4b0afd0c618e287f5fbe02abd33c39:model";
pub(in crate::rc811::operator) const CORE: &str =
    "urn:bdp:rc7:5999b9c0cebb08d29e7e9b880f86b759bc4b0afd0c618e287f5fbe02abd33c39:core";

// Limits are per installation. Validate against the pinned Core schema,
// rederive the descriptor revision locally, and still compare the entire
// descriptor and repeat inventory and point checks before dispatch.
fn with_limits(mut expected: Value, row: &Value) -> Result<Value, String> {
    use crate::rc811::create::compile;
    use std::sync::OnceLock;
    static LIST: OnceLock<jsonschema::Validator> = OnceLock::new();
    static DELETE: OnceLock<jsonschema::Validator> = OnceLock::new();
    static UPDATE: OnceLock<jsonschema::Validator> = OnceLock::new();
    if expected["type"] != "Operation" {
        return Ok(expected);
    }
    let check = match expected["body"]["memberName"].as_str() {
        Some("list") => LIST.get_or_init(|| compile("ListLimits")),
        Some("delete") => DELETE.get_or_init(|| compile("DeleteLimits")),
        Some("update") => UPDATE.get_or_init(|| compile("UpdateLimits")),
        _ => return Ok(expected),
    };
    let limits = &row["body"]["limits"];
    if !check.is_valid(limits) {
        return Err("invalid installed limits".into());
    }
    // Permit only a display hint on the existing where parameter.
    if expected["body"]["memberName"] == "list" {
        for (i, p) in expected["body"]["signature"]["parameters"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .enumerate()
        {
            if p["name"] == "where" {
                let source = &row["body"]["signature"]["parameters"][i]["metadata"]["extern.cli"]["filters"]
                    ["from"];
                if let Some(source) = source.as_str() {
                    p["metadata"] = json!({"extern.cli":{"filters":{"from":source}}});
                }
            }
        }
    }
    expected["body"]["limits"] = limits.clone();
    expected["id"].as_object_mut().unwrap().remove("rev");
    expected["id"]["rev"] = json!(digest(expected.to_string().as_bytes()));
    Ok(expected)
}

impl Operator {
    /// Input must be complete, unique-key decoded whole rows from this scope.
    /// Never expose extension operations or use their declarations as anchors.
    pub fn anchored(
        scope: &str,
        packages: &[Value],
        types: &[Value],
        operations: &[Value],
    ) -> Result<Self, String> {
        let mut names = BTreeMap::new();
        let mut seen = BTreeSet::new();
        let mut rows = BTreeMap::new();
        for (group, index) in [
            ("packages", packages),
            ("types", types),
            ("operations", operations),
        ] {
            for r in index {
                let id = reference(&r["id"])?;
                if !seen.insert(id.clone()) {
                    return Err("duplicate local identity".into());
                }
                let kind = text(&r["type"])?;
                if !matches!(
                    (group, kind),
                    ("packages", "Package" | "PackageDefinition")
                        | ("types", "BeadType" | "RelationshipType")
                        | ("operations", "Operation")
                ) {
                    return Err("wrong inventory".into());
                }
                let body = &r["body"];
                let pkg = match body["packageAuthority"].as_str() {
                    Some(MODEL) => "model",
                    Some(CORE) => "core",
                    _ => continue,
                };
                let member = if group == "packages" {
                    ""
                } else {
                    text(&body["memberName"])?
                };
                if names.insert((pkg, kind, member), id.clone()).is_some() {
                    return Err("ambiguous member".into());
                }
                rows.insert(id, r);
            }
        }
        let address = |pkg: &str, kind: &str, name: &str| {
            names
                .get(&(
                    pkg,
                    kind,
                    if kind == "PackageDefinition" {
                        ""
                    } else {
                        name
                    },
                ))
                .cloned()
                .ok_or_else(|| "missing declaration".to_string())
        };
        let doc =
            |pkg: &str| text(&rows[&address(pkg, "PackageDefinition", "")?]["body"]["document"]);
        let expected = placed(doc("model")?, doc("core")?, address)?;
        if rows.len() != expected.len() {
            return Err("unexpected built-in declaration".into());
        }
        let mut when = None;
        let mut points = BTreeMap::new();
        let mut types = BTreeMap::new();
        let (mut plain, mut alternate) = (true, true);
        for (id, template) in expected {
            let row = rows[&id];
            let template = with_limits(template, row)?;
            if protected(&template) {
                if !matches_record(&template, row, Context::Point)
                    || when.get_or_insert_with(|| row["createdAt"].clone()) != &row["createdAt"]
                {
                    return Err("unverified package or definition".into());
                }
            } else {
                plain &= row == &template;
                alternate &= matches(&template, row)?;
                if !plain && !alternate {
                    return Err("incompatible installed profile".into());
                }
            }
            let mut row = row.clone();
            if row["type"] == "BeadType" {
                types.insert(id, row);
                continue;
            }
            if row["type"] == "PackageDefinition" {
                let b = row["body"].as_object_mut().ok_or("missing body")?;
                let doc = b.remove("document").ok_or("missing document")?;
                b.insert(
                    "documentSha256".into(),
                    json!(digest(text(&doc)?.as_bytes())),
                );
            }
            points.insert(id, row);
        }
        Ok(Self {
            scope: scope.into(),
            core: address("core", "Package", "")?,
            points,
            types: types
                .iter()
                .map(|(k, r)| (k.clone(), r["id"].clone()))
                .collect(),
            package_path: None,
            inline_types: Some(types),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "set BDP_DOCUMENTS to the output of scripts/rc811-documents.py"]
    fn independent_placement() {
        let dir = std::path::PathBuf::from(std::env::var_os("BDP_DOCUMENTS").unwrap());
        let read = |p: &str| std::fs::read_to_string(dir.join(p)).unwrap();
        let mut packages = vec![];
        let mut types = vec![];
        let mut ops = vec![];
        for (_, mut row) in placed(&read("model.md"), &read("core.md"), |p, k, n| {
            Ok(format!(
                "moved/{p}/{k}/{}",
                if n.is_empty() { "package" } else { n }
            ))
        })
        .unwrap()
        {
            match row["type"].as_str().unwrap() {
                "Operation" => ops.push(row),
                "BeadType" => types.push(row),
                _ => {
                    let t = "2026-01-01T00:00:01Z";
                    row["createdAt"] = json!(t);
                    row["provenance"] = json!({"inception":"create","committedAt":t,"principals":[],"creation":{"committedAt":t,"principals":[]}});
                    packages.push(row)
                }
            }
        }
        for scope in ["http://127.0.0.1:80/", "http://127.0.0.1:80/v-bdp/"] {
            let check = |p: &[_], t: &[_], o: &[_]| Operator::anchored(scope, p, t, o);
            let c = check(&packages, &types, &ops).unwrap();
            assert_eq!(c.address("list").unwrap(), "moved/core/Operation/list");
            assert_eq!(c.scope(), scope);
            assert!(check(&packages, &types[1..], &ops).is_err());
            assert!(check(&packages, &types, &ops[1..]).is_err());
            let mut dup = ops.clone();
            dup.push(ops[0].clone());
            assert!(check(&packages, &types, &dup).is_err());
            let list = ops
                .iter()
                .position(|r| r["body"]["memberName"] == "list")
                .unwrap();
            for field in [
                "packageAuthority",
                "definition",
                "memberName",
                "limits",
                "signature",
                "safe",
            ] {
                let mut wrong = ops.clone();
                let row = &mut wrong[list];
                row["body"][field] = json!("substitution");
                row["id"].as_object_mut().unwrap().remove("rev");
                row["id"]["rev"] = json!(digest(row.to_string().as_bytes()));
                assert!(check(&packages, &types, &wrong).is_err(), "{field}");
            }
            for i in 0..packages.len() {
                let mut wrong = packages.clone();
                let r = &mut wrong[i];
                if r["type"] == "PackageDefinition" {
                    r["body"]["document"] = json!("wrong")
                } else {
                    r["body"]["imports"] = json!({"x":{}})
                }
                assert!(check(&wrong, &types, &ops).is_err());
            }
        }
    }
}
