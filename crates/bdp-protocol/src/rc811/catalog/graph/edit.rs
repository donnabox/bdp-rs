//! Protected fields of the closed graph profile. Input shapes have
//! passed Call admission. Require final graph validation before staging.
use super::{Graph, state::GraphError};
use GraphError::Invalid;
use serde_json::{Value, json};

impl Graph {
    fn editable(&self, body: &Value) -> Result<(), GraphError> {
        let [_, _, _, links, stamp, inverse] = &self.fields;
        if !body.is_object() || body.get(stamp).is_some() || body.get(inverse).is_some() {
            return Err(Invalid);
        }
        if let Some(items) = body[links].as_array() {
            if items.iter().any(|record| record.get("source").is_some()) {
                return Err(Invalid);
            }
        }
        Ok(())
    }

    /// New owner or revival. Invoked only after exact ID allocation.
    pub fn create_body(&self, id: &str, mut input: Value) -> Result<Value, GraphError> {
        self.editable(&input)?;
        input[&self.fields[4]] = json!(format!("seed-{id}"));
        Ok(input)
    }

    /// Live updates never take a replacement stamp, even if it is equal.
    pub fn update_body(&self, stored: &Value, edit: &Value) -> Result<Value, GraphError> {
        let stamp = &self.fields[4];
        let original = stored[stamp].as_str().ok_or(Invalid)?;
        let mut body = stored.clone();
        match edit["kind"].as_str() {
            Some("replace" | "merge") => {
                let value = &edit["value"];
                self.editable(value)?;
                if edit["kind"] == "replace" {
                    body = value.clone();
                    body[stamp] = json!(original);
                } else {
                    body.as_object_mut()
                        .ok_or(Invalid)?
                        .extend(value.as_object().ok_or(Invalid)?.clone());
                }
            }
            Some("jsonpatch") => {
                let inverse = &self.fields[5];
                // Whole-root patch operations could implicitly remove the
                // stamp. Only a whole replacement Edit can preserve it.
                for op in edit["operations"].as_array().ok_or(Invalid)? {
                    let check = |p: &Value| -> Result<(), GraphError> {
                        let path = p
                            .as_str()
                            .and_then(|s| s.strip_prefix('/'))
                            .ok_or(Invalid)?;
                        let field = path.split('/').next().unwrap();
                        if field == stamp || field == inverse {
                            return Err(Invalid);
                        }
                        Ok(())
                    };
                    if op["op"] != "test" {
                        check(&op["path"])?
                    }
                    if op["op"] == "move" {
                        check(&op["from"])?
                    }
                    bdp_jsonpatch::apply_patch_with_test(
                        &mut body,
                        &json!([op]),
                        crate::rc811::transfer::same_state,
                    )
                    .map_err(|_| Invalid)?;
                    // Validate the private intermediate result. In particular,
                    // adding a whole link containing source then removing
                    // it is still a prohibited input.
                    let mut mutable = body.clone();
                    mutable.as_object_mut().ok_or(Invalid)?.remove(stamp);
                    self.editable(&mutable)?;
                }
            }
            _ => return Err(Invalid),
        }
        Ok(body)
    }

    /// Only for an independently authorized current restore. Never retain
    /// an uploaded inverse. Historical import has separate rules.
    pub fn restore_body(&self, id: &str, mut body: Value) -> Result<Value, GraphError> {
        let [_, _, _, _, stamp, inverse] = &self.fields;
        if body[stamp] != format!("seed-{id}") {
            return Err(Invalid);
        }
        let fields = body.as_object_mut().ok_or(Invalid)?;
        fields.remove(inverse);
        fields.remove(stamp);
        let stored = self.create_body(id, body)?;
        self.validate_shape(id, &stored, |_, _| Ok(()))?;
        Ok(stored)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    #[test]
    fn protected_edits() {
        let g = Graph {
            points: BTreeMap::new(),
            fingerprint: String::new(),
            node: "Card".into(),
            arc: "Edge".into(),
            fields: ["label", "cite", "single", "edges", "serial", "back"].map(String::from),
        };
        // Even skipped conflicts must be structurally valid. A reference
        // may still point to a target staged later in the same file.
        let valid = json!({"label":"record","serial":"seed-a","cite":{"id":"later"}});
        assert!(g.restore_body("a", valid.clone()).is_ok());
        for cite in [
            json!(null),
            json!({"id":"later","rev":null}),
            json!({"id":"later","rev":""}),
            json!({"id":"later","rev":false}),
            json!({"id":"later","extra":"unexpected"}),
        ] {
            let mut bad = valid.clone();
            bad["cite"] = cite;
            assert!(g.restore_body("a", bad).is_err());
        }
        let original = json!({"label":"before","edges":[{"target":{"id":"z"}}]});
        let stored = g.create_body("a", original.clone()).unwrap();
        assert_eq!(stored["serial"], "seed-a");
        for key in ["back", "serial"] {
            let mut bad = original.clone();
            bad[key] = json!("seed-a");
            assert!(g.create_body("a", bad.clone()).is_err());
            for kind in ["replace", "merge"] {
                assert!(
                    g.update_body(&stored, &json!({"kind":kind,"value":bad}))
                        .is_err()
                );
            }
        }
        for (path, value) in [
            ("/serial", json!("seed-a")),
            ("/back", json!([])),
            ("/edges/0/source", json!({"id":"a"})),
            ("/edges/0", json!({"source":null,"target":{"id":"z"}})),
        ] {
            let edit = json!({"kind":"jsonpatch","operations":[
                {"op":"replace","path":"/label","value":"after"},
                {"op":"add","path":path,"value":value},{"op":"remove","path":path}]});
            assert!(g.update_body(&stored, &edit).is_err());
            assert_eq!(stored["label"], "before");
        }
        let next = g
            .update_body(&stored, &json!({"kind":"replace","value":{"label":"new"}}))
            .unwrap();
        assert_eq!(next, json!({"label":"new","serial":"seed-a"}));
        let mut snapshot = next.clone();
        snapshot["back"] = json!([{"id":"d"}]);
        assert!(g.restore_body("d", snapshot.clone()).is_err());
        assert_eq!(g.restore_body("a", snapshot).unwrap(), next);
    }
}
