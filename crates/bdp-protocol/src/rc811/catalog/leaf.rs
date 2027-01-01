//! One operator-pinned, closed, relationship-free extension for a
//! disposable installation. No document may supply its own trust anchor.
use super::*;
pub mod write;
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Package {
    package: String,
    version: String,
    authority: String,
    imports: Imports,
    bead_types: BTreeMap<String, Record>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Imports {
    model: Import,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Import {
    authority: String,
    version: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    refines: String,
    properties: BTreeMap<String, Property>,
    #[serde(skip)]
    order: Vec<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Property {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    optional: bool,
}

fn local(s: &str) -> bool {
    s.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
}

pub struct Installation {
    points: BTreeMap<String, Value>,
    authority: String,
    member: String,
    validator: Option<jsonschema::Validator>,
    graph: Option<super::graph::Graph>,
    fingerprint: String,
}

impl Installation {
    /// Startup-only graph profile. No application body is admissible
    /// through the ordinary leaf planner.
    pub fn graph_preview(graph: super::graph::Graph) -> Self {
        let (node, _, _) = graph.names();
        let authority = graph
            .points()
            .values()
            .find(|v| {
                v["type"] == "Package"
                    && v["body"]["name"] != "core"
                    && v["body"]["name"] != "model"
            })
            .expect("closed graph package")["body"]["packageAuthority"]
            .as_str()
            .unwrap()
            .to_owned();
        Self {
            points: graph.points().clone(),
            authority,
            member: node.to_owned(),
            fingerprint: graph.fingerprint().to_owned(),
            validator: None,
            graph: Some(graph),
        }
    }
    pub fn graph(&self) -> Option<&super::graph::Graph> {
        self.graph.as_ref()
    }
    pub fn graph_only(&self) -> bool {
        self.validator.is_none()
    }

    pub fn points(&self) -> &BTreeMap<String, Value> {
        &self.points
    }
    pub fn authority(&self) -> &str {
        &self.authority
    }
    pub fn member(&self) -> &str {
        &self.member
    }
    pub fn accepts(&self, body: &Value) -> bool {
        self.validator.as_ref().is_some_and(|v| v.is_valid(body))
    }
    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    /// The expected digest is supplied independently by the local operator.
    /// The two fixed definitions already have embedded trust anchors.
    pub fn bind(model: &str, core: &str, document: &str, expected: &str) -> Result<Self, String> {
        let mut points = fixed(model, core)?;
        let model = &points["sys/packages/model"];
        let model_id = model["id"].clone();
        let base = model["body"]["packageAuthority"]
            .as_str()
            .unwrap()
            .to_owned();
        let p = parse(
            document,
            expected,
            &base,
            points["sys/packages/core"]["body"]["packageAuthority"]
                .as_str()
                .unwrap(),
        )?;
        let (member, record) = p.bead_types.into_iter().next().unwrap();
        let schema = record.schema()?;
        let validator = jsonschema::validator_for(&schema).map_err(|e| e.to_string())?;
        let definition = seal(
            &mut points,
            &base,
            format!("sys/definitions/{expected}"),
            "PackageDefinition",
            json!({"document":document,"packageAuthority":p.authority}),
        );
        let package_id = format!("sys/packages/{}", p.package);
        let path = format!("{package_id}/{member}");
        let parent = json!({"authority":base,"memberName":"Bead"});
        seal(
            &mut points,
            &base,
            path.clone(),
            "BeadType",
            json!({
                "packageAuthority":p.authority,"definition":definition,"memberName":member,
                "refines":{"kind":"type-ref","id":parent},"supertypes":[parent],
                "bodySchema":record.native(&base)
            }),
        );
        seal(
            &mut points,
            &base,
            package_id,
            "Package",
            json!({
                "name":p.package,"version":p.version,"packageAuthority":p.authority,
                "members":{(member.clone()):{"id":path}},"definition":definition,
                "imports":{"model":model_id}
            }),
        );
        let fingerprint = digest(&serde_json::to_vec(&points).unwrap());
        Ok(Self {
            points,
            authority: p.authority,
            member,
            validator: Some(validator),
            graph: None,
            fingerprint,
        })
    }
}

fn parse(doc: &str, expected: &str, model: &str, core: &str) -> Result<Package, String> {
    if doc.len() > 1024 * 1024 || !doc.is_ascii() {
        return Err("expected a small ASCII declaration".into());
    }
    let mapping = declaration(doc, expected)?;
    // Go through JSON so an unquoted YAML number cannot stand in for a name.
    let mut p: Package =
        serde_json::from_value(serde_json::to_value(&mapping).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
    if !local(&p.package)
        || matches!(p.package.as_str(), "model" | "core")
        || semver::Version::parse(&p.version).is_err()
        || !p.authority.starts_with("urn:")
        || p.authority.len() <= 4
        || p.authority
            .bytes()
            .any(|b| !b.is_ascii_alphanumeric() && !b":._-".contains(&b))
        || p.authority == model
        || p.authority == core
        || p.imports.model.authority != model
        || p.imports.model.version != "0.2.3"
        || p.bead_types.len() != 1
        || !p.bead_types.keys().all(|s| local(s))
    {
        return Err("unsupported package or import binding".into());
    }
    // The typed JSON check sorts map keys. Reflect the original declaration order.
    for (name, record) in &mut p.bead_types {
        let fields = mapping["beadTypes"][name.as_str()]["properties"]
            .as_mapping()
            .ok_or("expected fields")?;
        for field in fields.keys() {
            let key = field.as_str().ok_or("expected property name")?;
            if !record.properties.contains_key(key) {
                return Err("unknown property".into());
            }
            record.order.push(key.to_owned());
        }
    }
    Ok(p)
}

impl Record {
    fn native(&self, model: &str) -> Value {
        let fields = self
            .order
            .iter()
            .map(|name| {
                let property = &self.properties[name];
                let ty = match property.kind.as_str() {
                    "string" => json!({"kind":"scalar","of":"string"}),
                    "model.integer" => {
                        json!({"kind":"type-ref","id":{"authority":model,"memberName":"integer"}})
                    }
                    _ => unreachable!("already validated by schema"),
                };
                json!({"name":name,"type":ty,"required":!property.optional})
            })
            .collect::<Vec<_>>();
        json!({"kind":"record","properties":fields})
    }

    fn schema(&self) -> Result<Value, String> {
        if self.refines != "model.Bead" || self.properties.is_empty() {
            return Err("unsupported record".into());
        }
        let mut fields = json!({});
        let mut required = vec![];
        for (name, p) in &self.properties {
            if !local(name) {
                return Err("invalid property".into());
            }
            fields[name] = match p.kind.as_str() {
                "string" => json!({"type":"string"}),
                "model.integer" => json!({"type":"integer"}),
                _ => return Err("unsupported property".into()),
            };
            if !p.optional {
                required.push(name);
            }
        }
        Ok(
            json!({"type":"object","properties":fields,"required":required,"additionalProperties":false}),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) const SAMPLE: &str = "---
package: warehouse
version: 2.3.4
authority: urn:example:warehouse
imports:
  model:
    authority: urn:example:base
    version: 0.2.3
beadTypes:
  Bin:
    refines: model.Bead
    properties:
      rack:
        type: string
      capacity:
        type: model.integer
        optional: true
---
# Bin
";

    #[test]
    fn closed_record() {
        let record = parse(
            SAMPLE,
            &digest(SAMPLE.as_bytes()),
            "urn:example:base",
            "urn:example:core",
        )
        .unwrap();
        let validator =
            jsonschema::validator_for(&record.bead_types["Bin"].schema().unwrap()).unwrap();
        for body in [json!({"rack":"X"}), json!({"rack":"Y","capacity":0})] {
            assert!(validator.is_valid(&body));
        }
        for body in [
            json!(null),
            json!({}),
            json!({"rack":true}),
            json!({"rack":"Z","x":1}),
            json!({"rack":"Y","capacity":null}),
            json!({"rack":"Y","capacity":false}),
            json!({"rack":"Y","capacity":1.5}),
        ] {
            assert!(!validator.is_valid(&body));
        }
    }

    #[test]
    fn changed_declaration() {
        let original = digest(SAMPLE.as_bytes());
        assert!(
            parse(
                &format!("{SAMPLE} "),
                &original,
                "urn:example:base",
                "urn:example:core"
            )
            .is_err()
        );
        for (from, to) in [
            ("example:base", "example:other"),
            ("0.2.3", "0.2.4"),
            ("warehouse\n", "core\n"),
            ("2.3.4", "v2"),
            ("urn:example:warehouse", "urn:example:core"),
            ("urn:example:warehouse", "urn:example:base"),
            ("optional: true", "default: 0"),
            ("beadTypes:", "operations: {}\nbeadTypes:"),
            ("Bin:", "Bin: {}\n  Bin:"),
            ("rack:", "rank/1:"),
            ("model.Bead", "model.Type"),
            ("model.integer", "url"),
        ] {
            let changed = SAMPLE.replace(from, to);
            let result = parse(
                &changed,
                &digest(changed.as_bytes()),
                "urn:example:base",
                "urn:example:core",
            )
            .and_then(|p| p.bead_types.values().next().unwrap().schema());
            assert!(result.is_err(), "{from} -> {to}");
        }
    }

    #[test]
    #[ignore = "requires BDP_DOCUMENTS from scripts/rc811-documents.py"]
    fn pinned_installation() {
        let d = std::path::PathBuf::from(std::env::var_os("BDP_DOCUMENTS").unwrap());
        let model = std::fs::read_to_string(d.join("model.md")).unwrap();
        let core = std::fs::read_to_string(d.join("core.md")).unwrap();
        let base = declaration(&model, MODEL).unwrap();
        let doc = SAMPLE.replace("urn:example:base", base["authority"].as_str().unwrap());
        let pin = digest(doc.as_bytes());
        let bound = Installation::bind(&model, &core, &doc, &pin).unwrap();
        assert_eq!(bound.points().len(), 29);
        let properties = &bound.points()["sys/packages/warehouse/Bin"]["body"]["bodySchema"]["properties"];
        assert_eq!(properties[0]["name"], "rack");
        assert_eq!(properties[1]["name"], "capacity");
        assert_eq!(properties[1]["type"]["id"]["memberName"], "integer");
        let list = "sys/packages/core/list";
        let projection =
            crate::rc811::selector::Selector::parse(r#"{"omit":["/body/limits"]}"#).unwrap();
        let selected = projection.installed(&bound, list).unwrap().unwrap();
        let row: Value = serde_json::from_str(&selected).unwrap();
        assert!(row["body"].get("limitsFor").is_none());
        assert_eq!(row["body"]["memberName"], "list");
        assert!(bound.points()[list]["body"]["limitsFor"].is_string());
        let callable: Vec<_> = bound
            .points()
            .keys()
            .filter_map(|id| bound.callable(id).map(|m| (id.as_str(), m.safe())))
            .collect();
        assert_eq!(
            callable,
            [
                ("sys/packages/core/create", false),
                ("sys/packages/core/delete", false),
                ("sys/packages/core/list", true),
                ("sys/packages/core/show", true),
                ("sys/packages/core/update", false),
            ]
        );
        assert_eq!(bound.callable("other/show"), None);
        let pkg = &bound.points()["sys/packages/warehouse"]["body"];
        assert_eq!(
            pkg["imports"]["model"],
            bound.points()["sys/packages/model"]["id"]
        );
        assert_eq!(
            pkg["definition"],
            bound.points()[&format!("sys/definitions/{pin}")]["id"]
        );
        assert_eq!(
            bound.points()["sys/packages/warehouse/Bin"]["body"]["definition"],
            pkg["definition"]
        );
        assert!(bound.accepts(&json!({"rack":"A"})));
        let changed = doc
            .replace("2.3.4", "2.3.5")
            .replace("example:warehouse", "example:second");
        assert!(Installation::bind(&model, &core, &changed, &pin).is_err());
        let other =
            Installation::bind(&model, &core, &changed, &digest(changed.as_bytes())).unwrap();
        assert_ne!(bound.fingerprint(), other.fingerprint());
    }
}
