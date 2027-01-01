//! Resolve the two built-in authorities without assuming their placement.
//! This check produces a candidate only. A Call still verifies all visible
//! inventories and individual current and pinned points on the target scope.
use super::*;
use crate::rc811::catalog::{
    placed,
    protected::{Context, matches_record},
};

pub(in crate::rc811::operator) const MODEL: &str =
    "urn:bdp:rc7:7073a5cac4917afd3ac9159e5b7e446cd20b090255fadf7e09dcd03b17060bf4:model";
pub(in crate::rc811::operator) const CORE: &str =
    "urn:bdp:rc7:7073a5cac4917afd3ac9159e5b7e446cd20b090255fadf7e09dcd03b17060bf4:core";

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

// A durable revision is opaque. Resolve each edge using the independently
// derived target ID, never the reference supplied by the referring row.
// Each observed identity must subsequently pass both point reads.
fn durable_template(
    mut expected: Value,
    rows: &BTreeMap<String, &Value>,
    versioned: bool,
) -> Result<Value, String> {
    let bind = |pin: &mut Value| -> Result<(), String> {
        let target = rows.get(text(&pin["id"])?).ok_or("missing local target")?;
        if !versioned {
            if target["id"].get("rev").is_some() {
                return Err("unexpected revision on unversioned binding".into());
            }
        } else if text(&target["id"]["rev"])?.trim().is_empty() {
            return Err("empty local pin".into());
        }
        *pin = target["id"].clone();
        Ok(())
    };
    bind(&mut expected["id"])?;
    expected.as_object_mut().unwrap().remove("storageClass");
    if let Some(def) = expected["body"].get_mut("definition") {
        bind(def)?;
    }
    if let Some(imports) = expected["body"]
        .get_mut("imports")
        .and_then(Value::as_object_mut)
    {
        for pin in imports.values_mut() {
            bind(pin)?;
        }
    }
    if expected["type"] == "Operation" {
        // Native durable projection retains the original parameter descriptions
        // alongside about. Presence selects the independently rendered
        // path, never a spelling copied from the service.
        let actual = rows[text(&expected["id"]["id"])?];
        let meta = expected["metadata"].as_object_mut().unwrap();
        if actual["metadata"].get("bdp.cli.paths").is_none() {
            meta.remove("bdp.cli.paths");
        }
        if meta.is_empty() {
            expected.as_object_mut().unwrap().remove("metadata");
        }
        let body = &mut expected["body"];
        for param in body["signature"]["parameters"].as_array_mut().unwrap() {
            if let Some(description) = param.get("about").cloned() {
                param["metadata"]["description"] = description;
            }
        }
        if body["safe"] == false {
            body.as_object_mut().unwrap().remove("safe");
        }
        if versioned
            || matches!(
                body["memberName"].as_str(),
                Some("show" | "list" | "create" | "update" | "delete")
            )
        {
            body["idempotency"] = json!(false);
        }
    }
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
        Self::anchored_for(scope, packages, types, operations, true, false)
    }

    pub(in crate::rc811::operator) fn anchored_for(
        scope: &str,
        packages: &[Value],
        types: &[Value],
        operations: &[Value],
        versioned: bool,
        resolved_read: bool,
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
                // Alternative mounts do not participate in explicit path
                // resolution. They cannot supply any trusted point.
                if resolved_read
                    && pkg == "core"
                    && kind == "Package"
                    && text(&body["name"])? != "core"
                {
                    continue;
                }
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
        let local = rows.values().all(|row| durable(row));
        if !versioned && !local {
            return Err("unversioned installation requires durable bindings".into());
        }
        let expected = if local {
            if packages
                .iter()
                .filter(|row| row["type"] == "Package" && row["body"]["name"] == "core")
                .count()
                != 1
            {
                return Err("ambiguous Core binding".into());
            }
            crate::rc811::catalog::durable_placement(doc("model")?, doc("core")?, address)?
        } else {
            placed(doc("model")?, doc("core")?, address)?
        };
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
            if local {
                let expected = durable_template(template, &rows, versioned)?;
                if !versioned {
                    if row != &expected {
                        return Err(format!("unverified unversioned declaration at {id}"));
                    }
                } else if !crate::rc811::catalog::protected::matches_installation(
                    &expected,
                    row,
                    Context::Point,
                ) || when.get_or_insert_with(|| row["createdAt"].clone())
                    != &row["createdAt"]
                {
                    return Err(format!("unverified durable declaration at {id}"));
                }
            } else if protected(&template) {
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
    #[ignore = "requires BDP_ALTERNATE_CATALOG from an independent native provider"]
    fn alternate_native_projection() {
        let file = std::env::var_os("BDP_ALTERNATE_CATALOG").unwrap();
        let rows: Vec<Value> = serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
        let (mut packages, mut types, mut ops) = (vec![], vec![], vec![]);
        for mut row in rows {
            match row["type"].as_str().unwrap() {
                "Operation" => ops.push(row),
                "BeadType" => types.push(row),
                "Package" | "PackageDefinition" => {
                    let t = "2026-01-01T00:00:01Z";
                    row["createdAt"] = json!(t);
                    row["provenance"] = json!({"inception":"create","committedAt":t,"principals":[],"creation":{"committedAt":t,"principals":[]}});
                    packages.push(row)
                }
                _ => panic!("unexpected member"),
            }
        }
        let index = ops
            .iter()
            .position(|v| v["body"]["memberName"] == "update")
            .unwrap();
        for scope in ["http://127.0.0.1:3100/", "http://127.0.0.1:3100/v-bdp/"] {
            let check = |rows: &[Value]| Operator::anchored(scope, &packages, &types, rows);
            let map = check(&ops).unwrap();
            for name in ["list", "show", "create", "update", "delete"] {
                assert_eq!(
                    map.address(name).unwrap(),
                    format!("sys/packages/core/{name}")
                );
            }
            for field in [
                "/metadata/extern.cli/longHelp",
                "/metadata/bdp.path",
                "/body/about",
                "/body/signature/parameters/0/type/arguments/0/kind",
            ] {
                let mut bad = ops.clone();
                let row = &mut bad[index];
                *row.pointer_mut(field).unwrap() = json!("changed");
                row["id"].as_object_mut().unwrap().remove("rev");
                row["id"]["rev"] = json!(digest(row.to_string().as_bytes()));
                assert!(check(&bad).is_err(), "{field}");
            }
        }
    }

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
    #[test]
    #[ignore = "set BDP_SOURCE_DOCUMENTS to scripts/rc811-documents.py --source-sections output"]
    fn opaque_versioned_installation() {
        let dir = std::path::PathBuf::from(std::env::var_os("BDP_SOURCE_DOCUMENTS").unwrap());
        let read = |p: &str| std::fs::read_to_string(dir.join(p)).unwrap();
        let docs = (read("model.md"), read("core.md"));
        assert!(fixed(&docs.0, &docs.1).is_err()); // server provisioning unchanged
        let templates = crate::rc811::catalog::durable_placement(&docs.0, &docs.1, |p, k, n| {
            Ok(format!(
                "other/{p}/{k}/{}",
                if k == "Package" || k == "PackageDefinition" {
                    "local"
                } else {
                    n
                }
            ))
        })
        .unwrap();
        let mut rows: Vec<_> = templates.into_values().collect();
        let t = json!("2026-12-31T12:00:00Z");
        let pin = |id: &Value| json!(format!("opaque + {}", id["id"].as_str().unwrap()));
        for row in &mut rows {
            row["id"]["rev"] = pin(&row["id"]);
            row.as_object_mut().unwrap().remove("storageClass");
            row["createdAt"] = t.clone();
            row["provenance"] = json!({"inception":"create","committedAt":t,"principals":[],"creation":{"committedAt":t,"principals":[]}});
            if let Some(edge) = row["body"].get_mut("definition") {
                edge["rev"] = pin(edge)
            }
            if let Some(imports) = row["body"].get_mut("imports") {
                for edge in imports.as_object_mut().unwrap().values_mut() {
                    edge["rev"] = pin(edge)
                }
            }
            if row["type"] == "Operation" {
                row["metadata"]
                    .as_object_mut()
                    .unwrap()
                    .remove("bdp.cli.paths");
                row["body"]["idempotency"] = json!(false);
                if row["body"]["safe"] == false {
                    row["body"].as_object_mut().unwrap().remove("safe");
                }
                for p in row["body"]["signature"]["parameters"]
                    .as_array_mut()
                    .unwrap()
                {
                    if let Some(d) = p.get("about").cloned() {
                        p["metadata"]["description"] = d;
                    }
                }
            }
        }
        let index = |s: &str| {
            rows.iter()
                .position(|r| r["id"]["id"].as_str().unwrap().ends_with(s))
                .unwrap()
        };
        let list = index("/Operation/list");
        let core = index("core/Package/local");
        let doc = index("core/PackageDefinition/local");
        let model = index("model/PackageDefinition/local");
        for scope in ["http://127.0.0.1:5080/", "http://127.0.0.1:5080/v-bdp/"] {
            let check = |set: &[Value]| {
                let group = |names: &[&str]| {
                    set.iter()
                        .filter(|row| names.contains(&row["type"].as_str().unwrap()))
                        .cloned()
                        .collect::<Vec<_>>()
                };
                Operator::anchored(
                    scope,
                    &group(&["Package", "PackageDefinition"]),
                    &group(&["BeadType"]),
                    &group(&["Operation"]),
                )
            };
            let mut bare = rows.clone();
            for row in &mut bare {
                for field in ["createdAt", "provenance"] {
                    row.as_object_mut().unwrap().remove(field);
                }
                row["id"].as_object_mut().unwrap().remove("rev");
                let body = &mut row["body"];
                if let Some(def) = body.get_mut("definition") {
                    def.as_object_mut().unwrap().remove("rev");
                }
                if let Some(imports) = body.get_mut("imports") {
                    for edge in imports.as_object_mut().unwrap().values_mut() {
                        edge.as_object_mut().unwrap().remove("rev");
                    }
                }
                if !matches!(
                    body["memberName"].as_str(),
                    Some("show" | "list" | "create" | "update" | "delete")
                ) {
                    body.as_object_mut().unwrap().remove("idempotency");
                }
            }
            let unversioned = |set: &[Value]| {
                let group = |names: &[&str]| {
                    set.iter()
                        .filter(|r| names.contains(&r["type"].as_str().unwrap()))
                        .cloned()
                        .collect::<Vec<_>>()
                };
                Operator::anchored_for(
                    scope,
                    &group(&["Package", "PackageDefinition"]),
                    &group(&["BeadType"]),
                    &group(&["Operation"]),
                    false,
                    false,
                )
            };
            assert!(check(&bare).is_err());
            assert!(unversioned(&rows).is_err());
            // A service may publish the independently derived path on
            // all, some or none of the durable descriptors.
            for (mut set, versioned) in [(rows.clone(), true), (bare.clone(), false)] {
                let verify = |r: &[Value]| if versioned { check(r) } else { unversioned(r) };
                for i in 0..set.len() {
                    if set[i]["type"] == "Operation" {
                        let name = set[i]["body"]["memberName"].clone();
                        set[i]["metadata"]["bdp.cli.paths"] =
                            json!([{"words":["core",name],"outside":false}]);
                    }
                }
                assert!(verify(&set).is_ok());
                set[list]["metadata"]
                    .as_object_mut()
                    .unwrap()
                    .remove("bdp.cli.paths");
                assert!(verify(&set).is_ok());
                for paths in [
                    json!(null),
                    json!([]),
                    json!([{"words":["core","show"],"outside":false}]),
                    json!([{"words":["core","list"],"outside":true}]),
                ] {
                    set[list]["metadata"]["bdp.cli.paths"] = paths;
                    assert!(verify(&set).is_err());
                }
            }
            let current = unversioned(&bare).unwrap();
            for name in ["list", "show"] {
                assert!(current.ordinary(&current.address(name).unwrap()).is_ok());
            }
            assert!(
                current
                    .ordinary(&current.address("update").unwrap())
                    .is_err()
            );
            for value in [Value::Null, json!("r")] {
                for i in [core, list, doc] {
                    let mut bad = bare.clone();
                    bad[i]["id"]["rev"] = value.clone();
                    assert!(unversioned(&bad).is_err());
                }
                let mut bad = bare.clone();
                bad[list]["body"]["definition"]["rev"] = value;
                assert!(unversioned(&bad).is_err());
            }
            let map = check(&rows).unwrap();
            assert_eq!(map.address("list").unwrap(), "other/core/Operation/list");
            assert!(map.ordinary(&map.address("update").unwrap()).is_err());
            for (i, path, value) in [
                (
                    list,
                    "/body/definition/rev",
                    rows[model]["id"]["rev"].clone(),
                ),
                (core, "/body/imports/model/rev", json!("stale")),
                (core, "/body/members/list/id", json!("wrong")),
                (doc, "/body/document", json!(format!("{} ", docs.1))),
                (model, "/id/rev", json!("stale")),
                (list, "/body/limits/sort", json!("true")),
                (list, "/body/limitsFor", json!("other")),
                (list, "/body/about", json!("changed")),
                (list, "/body/signature/success/kind", json!("any")),
                (list, "/body/packageAuthority", json!("urn:other")),
                (list, "/id/rev", json!("")),
            ] {
                let mut bad = rows.clone();
                *bad[i].pointer_mut(path).unwrap() = value;
                assert!(check(&bad).is_err(), "{path}");
            }
            let mut bad = rows.clone();
            bad[core]["body"]["definition"]["scope"] = json!("https://other.invalid/");
            assert!(check(&bad).is_err());
            let mut other = rows[core].clone();
            other["id"]["id"] = json!("other/alias");
            other["body"]["packageAuthority"] = json!("urn:unrelated");
            bad = rows.clone();
            bad.push(other);
            assert!(check(&bad).is_err());
        }
    }
}
