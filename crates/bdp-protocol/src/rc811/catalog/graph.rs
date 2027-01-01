//! Offline, closed single-node family with one non-reflexive restricting
//! relationship. Names come from a separately attested document. This is
//! not a general schema compiler and cannot open or adopt a database.
use super::*;
mod edit;
pub mod state;

pub struct Graph {
    points: BTreeMap<String, Value>,
    fingerprint: String,
    pub(crate) node: String,
    pub(crate) arc: String,
    pub(crate) fields: [String; 6],
}
fn ident(v: &Value) -> Result<String, String> {
    let s = v.as_str().ok_or("missing identifier")?;
    if !s.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
        || !s
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err("unsupported identifier".into());
    }
    Ok(s.to_owned())
}

fn single(map: &Value) -> Result<String, String> {
    let m = map
        .as_object()
        .filter(|m| m.len() == 1)
        .ok_or("expected exactly one declaration")?;
    ident(&json!(m.keys().next().unwrap()))
}
impl Graph {
    pub fn points(&self) -> &BTreeMap<String, Value> {
        &self.points
    }
    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }
    pub fn names(&self) -> (&str, &str, &[String; 6]) {
        (&self.node, &self.arc, &self.fields)
    }

    /// Both pins are supplied outside the document and outside discovery.
    pub fn bind(
        model: &str,
        core: &str,
        doc: &str,
        document_pin: &str,
        catalog_pin: &str,
    ) -> Result<Self, String> {
        if !doc.is_ascii() || doc.len() > 1_048_576 {
            return Err("invalid extension".into());
        }
        let mut points = fixed(model, core)?;
        let y = declaration(doc, document_pin)?;
        let v = serde_json::to_value(&y).map_err(|e| e.to_string())?;
        let package = ident(&v["package"])?;
        let node = single(&v["beadTypes"])?;
        let arc = single(&v["beadSchemas"])?;
        let authority = v["authority"].as_str().ok_or("no authority")?;
        let version = v["version"].as_str().ok_or("no version")?;
        let base = &points["sys/packages/model"]["body"]["packageAuthority"].clone();
        let kernel = &points["sys/packages/core"]["body"]["packageAuthority"].clone();
        if matches!(package.as_str(), "model" | "core")
            || node == arc
            || semver::Version::parse(version).is_err()
            || authority == base
            || authority == kernel
            || !authority.starts_with("urn:")
            || authority.len() <= 4
            || !authority
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b":._-".contains(&c))
        {
            return Err("unsupported graph identity".into());
        }
        // The supported roles are positional. Reject every unknown field
        // rather than turning unsupported declarations into a weaker schema.
        let keys = |t: &Yaml| -> Result<Vec<String>, String> {
            t.as_mapping()
                .ok_or("expected properties")?
                .keys()
                .map(|k| ident(&json!(k)))
                .collect()
        };
        if keys(&y["beadSchemas"][arc.as_str()]["properties"])? != ["source", "target"] {
            return Err("invalid relationship endpoints".into());
        }
        let fields: [String; 6] = keys(&y["beadTypes"][node.as_str()]["properties"])?
            .try_into()
            .map_err(|_| "expected six roles")?;
        let [text, reference, compact, many, readonly, inverse] = &fields;
        let policy = json!({"extern.bdp.reflexive":false,"extern.bdp.onDelete":"restrict"});
        let args = json!([{"type":node}]);
        let link = json!({"extern.bdp.relationship":arc});
        let expected = json!({
          "package":package,"authority":authority,"version":version,
          "imports":{"model":{"authority":base,"version":"0.2.3"},"core":{"authority":kernel,"version":"0.2.3"}},
          "beadSchemas":{(arc.clone()):{"refines":"model.Relationship","$metadata":policy,"properties":{
             "source":{"type":"core.ref","arguments":args,"access":"computed"},
             "target":{"type":"core.ref","arguments":args}
          }}},
          "beadTypes":{(node.clone()):{"refines":"model.Bead","properties":{
            (text):{"type":"string"},
            (reference):{"type":"core.ref","arguments":args,"optional":true,"enforce":true},
            (compact):{"type":"core.ref","arguments":args,"optional":true,"$metadata":link},
            (many):{"type":"array","optional":true,"items":{"type":arc}},
            (readonly):{"type":"string","access":"readonly"},
            (inverse):{"type":"array","items":{"type":"core.ref","arguments":args},"access":"computed"}
          }}}
        });
        if v != expected {
            return Err("unsupported graph declaration".into());
        }
        let def = seal(
            &mut points,
            base.as_str().unwrap(),
            format!("sys/definitions/{document_pin}"),
            "PackageDefinition",
            json!({"document":doc,"packageAuthority":authority}),
        );
        let path = format!("sys/packages/{package}");
        let exact = json!({"kind":"ref","to":{"authority":authority,"memberName":node}});
        let rel = json!({"authority":authority,"memberName":arc});
        let endpoints = json!([
            {"name":"source","type":exact,"required":true,"access":"computed"},
            {"name":"target","type":exact,"required":true}
        ]);
        let body = json!([
          {"name":text,"required":true,"type":{"kind":"scalar","of":"string"}},
          {"name":reference,"required":false,"type":exact},
          {"name":compact,"required":false,"metadata":link,"type":{"kind":"link","compact":true,"relationship":rel}},
          {"name":many,"required":false,"type":{"kind":"array","element":{"kind":"link","compact":false,"relationship":rel}}},
          {"name":readonly,"required":true,"access":"readonly","type":{"kind":"scalar","of":"string"}},
          {"name":inverse,"required":true,"access":"computed","type":{"kind":"array","element":{"kind":"ref"}}}
        ]);
        for (name, parent, kind, properties) in [
            (&arc, "Relationship", "RelationshipType", endpoints),
            (&node, "Bead", "BeadType", body),
        ] {
            let parent = json!({"authority":base,"memberName":parent});
            let id = format!("{path}/{name}");
            let mut point = json!({"id":{"id":id},"type":kind,"authority":base,"storageClass":"intrinsic",
              "body":{"definition":def,"packageAuthority":authority,"memberName":name,
              "refines":{"kind":"type-ref","id":parent},"supertypes":[parent],
              "bodySchema":{"kind":"record","properties":properties}}});
            if name == &arc {
                point["metadata"] = policy.clone();
            }
            point["id"]["rev"] = json!(digest(point.to_string().as_bytes()));
            points.insert(id, point);
        }
        let imports = json!({"core":points["sys/packages/core"]["id"],"model":points["sys/packages/model"]["id"]});
        let package_body = json!({"name":package,"version":version,"packageAuthority":authority,"definition":def,"imports":imports,
        "members":{(node.clone()):{"id":format!("{path}/{node}")},(arc.clone()):{"id":format!("{path}/{arc}")}}});
        seal(
            &mut points,
            base.as_str().unwrap(),
            path,
            "Package",
            package_body,
        );
        let fingerprint = digest(&serde_json::to_vec(&points).unwrap());
        if fingerprint != catalog_pin {
            return Err("unverified graph catalog".into());
        }
        Ok(Self {
            points,
            fingerprint,
            node,
            arc,
            fields,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn member_identity() {
        for bad in [json!(""), json!(7), json!("a/b"), json!("x@y"), json!("..")] {
            assert!(ident(&bad).is_err());
        }
        assert_eq!(single(&json!({"Asset":{}})).unwrap(), "Asset");
        assert!(single(&json!({"Asset":{},"Other":{}})).is_err());
    }

    #[test]
    #[ignore = "requires separately pinned operator documents and graph catalog"]
    fn attested_graph() {
        let dir = std::path::PathBuf::from(std::env::var_os("BDP_DOCUMENTS").unwrap());
        let read = |name: &str| std::fs::read_to_string(dir.join(name)).unwrap();
        let (model, core, doc) = (read("model.md"), read("core.md"), read("extension.md"));
        let document = std::env::var("BDP_DOCUMENT_SHA256").unwrap();
        let catalog = std::env::var("BDP_CATALOG_SHA256").unwrap();
        let g = Graph::bind(&model, &core, &doc, &document, &catalog).unwrap();
        assert_eq!(g.fingerprint(), catalog);
        assert_eq!(g.points().len(), 30);
        assert!(Graph::bind(&model, &core, &doc, &catalog, &document).is_err());
        for point in g
            .points()
            .values()
            .filter(|r| r["type"] == "RelationshipType" || r["body"]["memberName"] == g.node)
        {
            let mut substituted = g.points().clone();
            let id = point["id"]["id"].as_str().unwrap();
            let row = substituted.get_mut(id).unwrap();
            row["body"]["bodySchema"]["additionalProperties"] = json!({"kind":"any"});
            row["id"].as_object_mut().unwrap().remove("rev");
            row["id"]["rev"] = json!(digest(row.to_string().as_bytes()));
            let bad = digest(&serde_json::to_vec(&substituted).unwrap());
            assert!(Graph::bind(&model, &core, &doc, &document, &bad).is_err());
        }
    }
}
