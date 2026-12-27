//! Final-state checks for the attested, single-family graph profile.
//! Work on authorized application bodies only. The caller supplies both
//! complete cuts and the exact live historical members from one snapshot.
use super::*;
use std::collections::BTreeSet;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GraphError {
    Invalid,
    MissingEndpoint,
}

use GraphError::*;

/// One stored managed reference. Parallel occurrences remain distinct
/// even though inverse presentation lists each owner once.
#[derive(Debug, PartialEq, Eq)]
pub struct Occurrence {
    pub owner: String,
    pub pointer: String,
    pub target: String,
}

#[derive(Debug)]
pub struct Image {
    inverse: String,
    owners: BTreeMap<String, BTreeSet<String>>,
    occurrences: Vec<Occurrence>,
}

impl Image {
    pub fn occurrences(&self) -> &[Occurrence] {
        &self.occurrences
    }

    /// Use the observed owner body, possibly historical, and the inverse
    /// from this cut. Keep the stored representation free of computed data.
    pub fn project(&self, id: &str, stored: &Value) -> Result<Value, GraphError> {
        let mut body = stored.as_object().ok_or(Invalid)?.clone();
        let refs = self
            .owners
            .get(id)
            .into_iter()
            .flatten()
            .map(|source| json!({"id":source}))
            .collect();
        if body
            .insert(self.inverse.clone(), Value::Array(refs))
            .is_some()
        {
            return Err(Invalid);
        }
        Ok(Value::Object(body))
    }
}

fn local(id: &str) -> bool {
    !id.starts_with("sys/") && crate::rc811::id_path(id).is_ok()
}

fn endpoint(value: &Value) -> Result<&str, GraphError> {
    let id = value["id"].as_str().filter(|s| local(s)).ok_or(Invalid)?;
    if value.as_object().unwrap().len() != 1 {
        return Err(Invalid);
    }
    Ok(id)
}

impl Graph {
    // Shared by whole-file admission and post-policy membership checks.
    pub(super) fn validate_shape(
        &self,
        id: &str,
        body: &Value,
        mut add: impl FnMut(&str, String) -> Result<(), GraphError>,
    ) -> Result<(), GraphError> {
        let [text, reference, compact, many, stamp, inverse] = &self.fields;
        let fields = body.as_object().ok_or(Invalid)?;
        if !local(id)
            || !body[text].is_string()
            || !body[stamp].is_string()
            || fields
                .keys()
                .any(|k| k == inverse || !self.fields.contains(k))
        {
            return Err(Invalid);
        }
        if let Some(r) = body.get(reference) {
            r["id"].as_str().filter(|s| local(s)).ok_or(Invalid)?;
            if r.as_object()
                .unwrap()
                .keys()
                .any(|k| k != "id" && k != "rev")
            {
                return Err(Invalid);
            }
            if r.get("rev")
                .is_some_and(|v| v.as_str().is_none_or(str::is_empty))
            {
                return Err(Invalid);
            }
        }
        if let Some(v) = body.get(compact) {
            add(endpoint(v)?, format!("/{compact}"))?
        }
        if let Some(v) = body.get(many) {
            for (i, link) in v.as_array().ok_or(Invalid)?.iter().enumerate() {
                if link.as_object().ok_or(Invalid)?.len() != 1 {
                    return Err(Invalid);
                }
                add(endpoint(&link["target"])?, format!("/{many}/{i}/target"))?
            }
        }
        Ok(())
    }
    /// References are checked on assignment. Managed occurrences are
    /// checked on every cut, including after retirement of a target.
    pub fn image(
        &self,
        before: &BTreeMap<String, Value>,
        after: &BTreeMap<String, Value>,
        live_pin: impl Fn(&str, &str) -> bool,
    ) -> Result<Image, GraphError> {
        let [_, reference, _, _, _, inverse] = &self.fields;
        let mut image = Image {
            inverse: inverse.clone(),
            owners: BTreeMap::new(),
            occurrences: vec![],
        };
        for (id, body) in after {
            self.validate_shape(id, body, |target, pointer| {
                if target == id {
                    return Err(Invalid);
                }
                if !after.contains_key(target) {
                    return Err(MissingEndpoint);
                }
                image
                    .owners
                    .entry(target.into())
                    .or_default()
                    .insert(id.clone());
                image.occurrences.push(Occurrence {
                    owner: id.clone(),
                    pointer,
                    target: target.into(),
                });
                Ok(())
            })?;
            if let Some(r) = body.get(reference) {
                let target = r["id"].as_str().ok_or(Invalid)?;
                let changed = before.get(id).and_then(|v| v.get(reference)) != Some(r);
                match r.get("rev") {
                    None if changed && !after.contains_key(target) => return Err(Invalid),
                    Some(rev) => {
                        let pin = rev.as_str().filter(|s| !s.is_empty()).ok_or(Invalid)?;
                        if changed && !live_pin(target, pin) {
                            return Err(Invalid);
                        }
                    }
                    None => {}
                }
            }
        }
        Ok(image)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn schema() -> Graph {
        Graph {
            points: BTreeMap::new(),
            fingerprint: String::new(),
            node: "Card".into(),
            arc: "Edge".into(),
            fields: ["label", "cite", "single", "edges", "serial", "back"].map(String::from),
        }
    }
    fn card() -> Value {
        json!({"label":"record","serial":"stamp"})
    }
    #[test]
    fn final_cut() {
        let g = schema();
        let mut rows = BTreeMap::from([
            ("a".into(), card()),
            ("b".into(), card()),
            ("c".into(), card()),
        ]);
        let a = rows.get_mut("a").unwrap();
        a["single"] = json!({"id":"c"});
        a["edges"] = json!([{"target":{"id":"c"}},{"target":{"id":"b"}}]);
        rows.get_mut("b").unwrap()["single"] = json!({"id":"c"});
        let image = g.image(&BTreeMap::new(), &rows, |_, _| false).unwrap();
        assert_eq!(image.occurrences().len(), 4);
        assert_eq!(image.occurrences()[2].pointer, "/edges/1/target");
        assert_eq!(
            image.project("c", &rows["c"]).unwrap()["back"],
            json!([{"id":"a"},{"id":"b"}])
        );
        assert!(rows["c"].get("back").is_none());
        let mut missing = rows.clone();
        missing.remove("c");
        assert_eq!(
            g.image(&rows, &missing, |_, _| false).unwrap_err(),
            MissingEndpoint
        );
        missing.clear();
        let later = g.image(&rows, &missing, |_, _| false).unwrap();
        let pin = later.project("a", &rows["a"]).unwrap();
        assert_eq!(pin["edges"], rows["a"]["edges"]);
        assert_eq!(pin["back"], json!([]));
        for bad in [
            json!({"id":"a"}),
            json!({"id":"c","scope":"other"}),
            json!({"id":"c","rev":"r"}),
        ] {
            rows.get_mut("a").unwrap()["single"] = bad;
            assert!(g.image(&rows, &rows, |_, _| true).is_err());
        }
    }
    #[test]
    fn citation_assignment() {
        let g = schema();
        let empty = BTreeMap::new();
        let mut rows = BTreeMap::from([("a".into(), card())]);
        rows.get_mut("a").unwrap()["cite"] = json!({"id":"x"});
        assert!(g.image(&empty, &rows, |_, _| true).is_err());
        assert!(g.image(&rows, &rows, |_, _| false).is_ok());
        rows.get_mut("a").unwrap()["cite"] = json!({"id":"x","rev":"old"});
        assert!(
            g.image(&empty, &rows, |id, p| id == "x" && p == "old")
                .is_ok()
        );
        assert!(g.image(&empty, &rows, |_, _| false).is_err());
        rows.get_mut("a").unwrap()["edges"] = json!([{"target":{"id":"x"},"source":null}]);
        assert_eq!(g.image(&rows, &rows, |_, _| true).unwrap_err(), Invalid);
    }
}
