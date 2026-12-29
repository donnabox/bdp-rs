//! Pinned intrinsic descriptors with inline schemas. Accept only a complete
//! independently attested Model/Core installation of the embedded contract.
//! Keep original rows for exact inventory, current and pinned comparisons.
use super::*;
pub(super) mod anchored;
use crate::rc811::catalog::{digest, fixed, protected::protected};

const MANIFEST: &str = "f8c2817d9d8ed9534f530553587ff5c32ccddede8fff25f5637cb56c98e00122";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Installation {
    scope: String,
    manifest: String,
    installation: Vec<Value>,
}

// Compare decoded JSON schema values, never dereference a supplied $ref.
// The expected renderer serializes each schema in compact sorted order.
fn normalize(v: &mut Value) -> Result<(), String> {
    match v {
        Value::Object(fields) if fields.get("kind").is_some_and(|k| k == "json-type") => {
            let schema = fields.get_mut("jsonSchema").ok_or("missing schema")?;
            let raw = text(&schema["text"])?;
            if !unique_names(raw.as_bytes()) {
                return Err("ambiguous inline schema".into());
            }
            let value: Value = serde_json::from_str(raw).map_err(|_| "invalid schema")?;
            schema["text"] = Value::String(value.to_string());
        }
        Value::Object(fields) => {
            for field in fields.values_mut() {
                normalize(field)?;
            }
        }
        Value::Array(items) => {
            for item in items {
                normalize(item)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn matches(template: &Value, actual: &Value) -> Result<bool, String> {
    if protected(template) {
        return Ok(template == actual);
    }
    let mut row = actual.clone();
    let pin = text(&row["id"]["rev"])?.to_owned();
    row["id"]
        .as_object_mut()
        .ok_or("missing identity")?
        .remove("rev");
    if digest(row.to_string().as_bytes()) != pin {
        return Err("incorrect intrinsic revision".into());
    }
    let mut expected = template.clone();
    expected["id"].as_object_mut().unwrap().remove("rev");
    apply_profile(&mut expected);
    normalize(&mut row["body"])?;
    Ok(row == expected)
}

// This placement family has additional path hints and explicit atomicity.
// Keep these differences out of the checked wire values and fixed catalog.
fn apply_profile(expected: &mut Value) {
    if expected["type"] == "Operation" {
        let name = expected["body"]["memberName"].as_str().unwrap().to_owned();
        expected["metadata"]["bdp.path"] = json!(format!("core/{name}"));
        expected["body"]["atomic"] = json!(!matches!(name.as_str(), "changes" | "invoke"));
        // The alternate renderer builds signatures from argument schemas.
        // Derive its exact annotations locally, never strip peer fields.
        for parameter in expected["body"]["signature"]["parameters"]
            .as_array_mut()
            .unwrap()
        {
            parameter.as_object_mut().unwrap().remove("about");
            match parameter["name"].as_str() {
                Some("includeSystem") => {
                    parameter["about"] =
                        json!("Include visible system resources alongside ordinary resources.");
                }
                Some("select") => parameter["metadata"] = json!({"extern.cli":{"flag":"select"}}),
                Some("dataOnly") => {
                    parameter.as_object_mut().unwrap().remove("metadata");
                }
                _ => {}
            }
        }
        if name == "list" {
            expected["body"]["limits"] =
                json!({"conditions":["compare"],"sort":true,"selector":true,"maxLimit":1000});
        }
        if name == "revisions" {
            expected["body"]["signature"]["parameters"][0]["metadata"] =
                json!({"extern.cli":{"positional":0,"flag":"target"}});
        }
    }
}

impl Operator {
    pub(super) fn inline_installation(raw: Value) -> Result<Self, String> {
        let file: Installation = serde_json::from_value(raw).map_err(|_| "invalid inline map")?;
        if file.manifest != MANIFEST {
            return Err("wrong contract manifest".into());
        }
        let mut rows = BTreeMap::new();
        for row in file.installation {
            if rows.insert(reference(&row["id"])?, row).is_some() {
                return Err("duplicate installation row".into());
            }
        }
        let document = |name: &str| {
            let package = rows
                .get(&format!("sys/packages/{name}"))
                .ok_or("missing package")?;
            let def = exact(&rows, &package["body"]["definition"], "PackageDefinition")?;
            text(&def["body"]["document"])
        };
        let expected = fixed(document("model")?, document("core")?)?;
        let mut points = BTreeMap::new();
        let mut types = BTreeMap::new();
        for (id, template) in expected {
            let mut row = rows.remove(&id).ok_or("incomplete installation")?;
            if !matches(&template, &row)? {
                return Err(format!("unexpected inline declaration at {id}"));
            }
            if row["type"] == "BeadType" {
                types.insert(id, row);
                continue;
            }
            if row["type"] == "PackageDefinition" {
                let body = row["body"].as_object_mut().unwrap();
                let doc = body.remove("document").unwrap();
                body.insert(
                    "documentSha256".into(),
                    json!(digest(text(&doc)?.as_bytes())),
                );
            }
            points.insert(id, row);
        }
        if !rows.is_empty() {
            return Err("extra installation row".into());
        }
        Ok(Self {
            scope: file.scope,
            core: "sys/packages/core".into(),
            points,
            types: types
                .iter()
                .map(|(id, row)| (id.clone(), row["id"].clone()))
                .collect(),
            package_path: None,
            inline_types: Some(types),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pin(row: &mut Value) {
        row["id"].as_object_mut().unwrap().remove("rev");
        row["id"]["rev"] = json!(digest(row.to_string().as_bytes()));
    }

    #[test]
    fn checked_inline_text() {
        let sample = |s: &str| json!({"kind":"json-type","jsonSchema":{"kind":"inline","text":s}});
        let mut row = sample(r#" { "type": "array", "items": {"type":"string"} } "#);
        normalize(&mut row).unwrap();
        assert_eq!(row, sample(r#"{"items":{"type":"string"},"type":"array"}"#));
        for bad in [
            r#"{"type":1,"\u0074ype":2}"#,
            r#"{"items":{"a":1,"a":1}}"#,
            "{",
            "{}{}",
        ] {
            assert!(normalize(&mut sample(bad)).is_err());
        }
    }

    #[test]
    #[ignore = "requires BDP_DOCUMENTS from scripts/rc811-documents.py"]
    fn pinned_inline_closure() {
        let dir = std::path::PathBuf::from(std::env::var_os("BDP_DOCUMENTS").unwrap());
        let read = |name: &str| std::fs::read_to_string(dir.join(name)).unwrap();
        let rows = fixed(&read("model.md"), &read("core.md")).unwrap();
        let mut records: Vec<_> = rows.into_values().collect();
        for r in &mut records {
            if !protected(r) {
                apply_profile(r);
                pin(r);
            }
        }
        let op = records
            .iter()
            .find(|r| r["id"]["id"] == "sys/packages/core/list")
            .unwrap();
        let list = &op["body"];
        let params = list["signature"]["parameters"].as_array().unwrap();
        let param = |name: &str| params.iter().find(|p| p["name"] == name).unwrap();
        assert_eq!(param("select")["metadata"]["extern.cli"]["flag"], "select");
        assert!(param("where").get("about").is_none());
        assert_eq!(
            param("includeSystem")["about"],
            "Include visible system resources alongside ordinary resources."
        );
        assert!(!Member::List.matches_named(
            &list["signature"],
            list["packageAuthority"].as_str().unwrap(),
            op["authority"].as_str().unwrap()
        ));
        for scope in ["http://127.0.0.1:3001/", "http://127.0.0.1:3001/v-bdp/"] {
            let raw = json!({"scope":scope,"manifest":MANIFEST,"installation":records});
            let load = |v: &Value| {
                let bytes = serde_json::to_vec(v).unwrap();
                Operator::load(scope, &bytes, &digest(&bytes))
            };
            let map = load(&raw).unwrap();
            assert_eq!(map.address("list").unwrap(), "sys/packages/core/list");
            map.check_backup("export").unwrap();
            map.check_backup("import").unwrap();
            assert!(map.check_backup("list").is_err());
            for (path, field, wrong) in [
                (
                    "core/list",
                    "/body/signature/parameters/0/required",
                    json!(true),
                ),
                (
                    "core/list",
                    "/body/signature/success/element/jsonSchema/text",
                    json!(r#"{"$ref":"https://example.invalid"}"#),
                ),
                (
                    "core/export",
                    "/body/signature/parameters/0/name",
                    json!("other"),
                ),
                (
                    "core/export",
                    "/body/signature/parameters/0/type/jsonSchema/text",
                    json!(r#"{"type":"string"}"#),
                ),
                (
                    "core/export",
                    "/body/signature/success/element/jsonSchema/text",
                    json!("{}"),
                ),
                ("core/export", "/body/safe", json!(false)),
                (
                    "core/import",
                    "/body/signature/parameters/0/required",
                    json!(false),
                ),
                (
                    "core/import",
                    "/body/signature/parameters/1/name",
                    json!("other"),
                ),
                (
                    "core/import",
                    "/body/signature/parameters/1/type/jsonSchema/text",
                    json!("{}"),
                ),
                (
                    "core/import",
                    "/body/signature/parameters/2/name",
                    json!("other"),
                ),
                (
                    "core/import",
                    "/body/signature/parameters/2/type/jsonSchema/text",
                    json!("{}"),
                ),
                (
                    "core/import",
                    "/body/signature/success/jsonSchema/text",
                    json!("{}"),
                ),
                ("core/import", "/body/atomic", json!(false)),
                ("core/import", "/body/packageAuthority", json!("urn:other")),
                ("core/list", "/body/packageAuthority", json!("urn:other")),
                ("core/list", "/body/limits/maxLimit", json!(1)),
                ("core/create", "/body/atomic", json!(false)),
                ("core/show", "/storageClass", json!("durable")),
                ("core/show", "/body/definition/rev", json!("other")),
                ("model/Type", "/authority", json!("urn:other")),
                ("core", "/body/imports/model/rev", json!("other")),
            ] {
                let mut changed = raw.clone();
                let row = changed["installation"]
                    .as_array_mut()
                    .unwrap()
                    .iter_mut()
                    .find(|r| r["id"]["id"] == format!("sys/packages/{path}"))
                    .unwrap();
                let slot = row.pointer_mut(field).unwrap();
                assert_ne!(slot, &wrong);
                *slot = wrong;
                pin(row);
                assert!(load(&changed).is_err(), "{path} {field}");
            }
            for key in ["scope", "manifest"] {
                let mut bad = raw.clone();
                bad[key] = json!("http://127.0.0.1:3002/");
                assert!(load(&bad).is_err());
            }
            let mut duplicate = raw.clone();
            duplicate["installation"]
                .as_array_mut()
                .unwrap()
                .push(records[0].clone());
            assert!(load(&duplicate).is_err());
            let mut bad = raw.clone();
            bad["installation"][0]["id"]["rev"] = json!("wrong");
            assert!(load(&bad).is_err());
            let mut bad = raw.clone();
            let v = bad["installation"].as_array_mut().unwrap();
            v.pop();
            assert!(load(&bad).is_err());
        }
    }
}
