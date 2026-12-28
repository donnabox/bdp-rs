//! Resolve and edit the single writable record of a verified installation.
//! Model type-lookup and Core write-type-resolution, write-edit. The caller
//! binds the signature first and still owns authorization and atomic guards.
use super::*;
use std::collections::BTreeSet;

#[derive(Debug, PartialEq, Eq)]
pub enum Refusal {
    InvalidType,
    Unsupported,
    InvalidState,
}

impl Installation {
    /// Omission during a live edit retains the stored authority for an
    /// unchanged name. A supplied URI always requires the exact member.
    pub fn resolve_write(&self, args: &Value, live: bool) -> Result<(), Refusal> {
        use Refusal::*;
        let name = match args.get("type") {
            Some(Value::Null) if live => return Err(InvalidState),
            Some(Value::String(s)) => s.as_str(),
            None if live => self.member(),
            _ => return Err(InvalidType),
        };
        if let Some(a) = args.get("authority") {
            return if a.is_null() {
                Err(Unsupported)
            } else if a == self.authority() && name == self.member() {
                Ok(())
            } else {
                Err(InvalidType)
            };
        }
        if live && name == self.member() {
            return Ok(());
        }
        match self.lookup_type(name)? {
            None => Err(Unsupported),
            Some(pair) if pair == (self.authority(), self.member()) => Ok(()),
            _ => Err(InvalidType),
        }
    }

    /// Shared with intrinsic List. Resolve before inspecting any live row.
    /// None is a genuine miss outside reserved package bindings.
    pub fn lookup_type(&self, name: &str) -> Result<Option<(&str, &str)>, Refusal> {
        use Refusal::InvalidType;
        fn identity(r: &Value) -> Result<Option<(&str, &str)>, Refusal> {
            if r["type"] != "BeadType" {
                return Err(InvalidType);
            }
            let b = &r["body"];
            Ok(Some((
                b["packageAuthority"].as_str().ok_or(InvalidType)?,
                b["memberName"].as_str().ok_or(InvalidType)?,
            )))
        }
        if let Some(r) = self.points.get(name) {
            return identity(r);
        }
        if let Some((prefix, key)) = name.split_once('/') {
            if let Some(p) = self
                .points
                .values()
                .find(|p| p["type"] == "Package" && p["body"]["name"] == prefix)
            {
                let id = p["body"]["members"][key]["id"]
                    .as_str()
                    .ok_or(InvalidType)?;
                return identity(self.points.get(id).ok_or(InvalidType)?);
            }
        }
        let mut candidates = BTreeSet::new();
        for r in self.points.values().filter(|r| r["type"] == "BeadType") {
            let b = &r["body"];
            let key = b["memberName"].as_str().ok_or(InvalidType)?;
            if key == name || key.strip_suffix(name).is_some_and(|s| s.ends_with('/')) {
                candidates.insert((b["packageAuthority"].as_str().ok_or(InvalidType)?, key));
            }
        }
        if candidates.len() > 1 {
            return Err(InvalidType);
        }
        Ok(candidates.pop_first())
    }

    /// Use scratch copies so a failing second edit cannot leak the first.
    /// Only the two mutable values are available to JSON Patch.
    pub fn edit_values(
        &self,
        live: &Value,
        args: &Value,
    ) -> Result<(Value, Option<Value>), Refusal> {
        use Refusal::*;
        if live["authority"] != self.authority()
            || live["type"] != self.member()
            || live["retired"] == true
        {
            return Err(InvalidType);
        }
        self.resolve_write(args, true)?;
        let body = match (self.graph(), args.get("body")) {
            (Some(graph), Some(delta)) => graph
                .update_body(&live["body"], delta)
                .map_err(|_| InvalidState)?,
            _ => edit(live.get("body"), args.get("body"))?,
        };
        let meta = match args.get("metadata") {
            None => live.get("metadata").cloned(),
            delta => Some(edit(live.get("metadata"), delta)?),
        };
        if (self.graph().is_none() && !self.accepts(&body))
            || meta.as_ref().is_some_and(|v| !v.is_object())
        {
            return Err(InvalidState);
        }
        Ok((body, meta))
    }
}

fn edit(old: Option<&Value>, delta: Option<&Value>) -> Result<Value, Refusal> {
    let mut result = old.cloned().unwrap_or_else(|| json!({}));
    let Some(d) = delta else {
        return Ok(result);
    };
    let bad = Refusal::InvalidState;
    match d["kind"].as_str() {
        Some("replace") => result = d.get("value").ok_or(bad)?.clone(),
        Some("merge") => {
            let patch = d["value"].as_object().ok_or(Refusal::InvalidState)?;
            result.as_object_mut().ok_or(bad)?.extend(patch.clone());
        }
        Some("jsonpatch") if old.is_some() => bdp_jsonpatch::apply_patch_with_test(
            &mut result,
            &d["operations"],
            crate::rc811::transfer::same_state,
        )
        .map_err(|_| bad)?,
        _ => return Err(bad),
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::{Refusal::*, *};

    #[test]
    #[ignore = "requires the two independently rendered public package documents"]
    fn exact_binding_and_atomic_edits() {
        let d = std::path::PathBuf::from(std::env::var("BDP_DOCUMENTS").unwrap());
        let model = std::fs::read_to_string(d.join("model.md")).unwrap();
        let core = std::fs::read_to_string(d.join("core.md")).unwrap();
        let m = declaration(&model, MODEL).unwrap();
        let doc = super::super::tests::SAMPLE
            .replace("urn:example:base", m["authority"].as_str().unwrap());
        let pin = digest(doc.as_bytes());
        let bound = Installation::bind(&model, &core, &doc, &pin).unwrap();
        let definition = &bound.points()["sys/packages/model/PackageDefinition"];
        let model_authority = definition["authority"].as_str().unwrap();
        for spelling in [
            "PackageDefinition",
            "model/PackageDefinition",
            "sys/packages/model/PackageDefinition",
        ] {
            let query = BTreeMap::from([("type".to_owned(), spelling.to_owned())]);
            let predicates =
                crate::rc811::predicates::Predicates::bind(&query, Some(&bound)).unwrap();
            assert!(predicates
                .matches(&json!({"type":"PackageDefinition","authority":model_authority}).to_string())
                .unwrap());
            assert!(!predicates
                .matches(r#"{"type":"PackageDefinition"}"#)
                .unwrap());
        }
        for name in ["Bin", "warehouse/Bin", "sys/packages/warehouse/Bin"] {
            assert_eq!(bound.resolve_write(&json!({"type":name}), false), Ok(()));
            assert_eq!(
                bound.resolve_write(&json!({"type":name,"authority":bound.authority()}), false),
                if name == "Bin" {
                    Ok(())
                } else {
                    Err(InvalidType)
                }
            );
        }
        for name in [
            "warehouse/missing",
            "warehouse/Bin/extra",
            "model/Bead",
            "core/create",
            "Package",
            "sys/packages/core",
        ] {
            assert_eq!(
                bound.resolve_write(&json!({"type":name}), false),
                Err(InvalidType),
                "{name}"
            );
        }
        for name in ["in", "bin", "missing"] {
            assert_eq!(
                bound.resolve_write(&json!({"type":name}), false),
                Err(Unsupported)
            );
        }
        let live = json!({"type":"Bin","authority":bound.authority(),"body":{"rack":"old","capacity":3},"metadata":{"map":{"a":1}}});
        let original = live.clone();
        let mut bare = live.clone();
        bare.as_object_mut().unwrap().remove("metadata");
        for args in [
            json!({}),
            json!({"body":{"kind":"merge","value":{"rack":"B"}}}),
        ] {
            assert_eq!(bound.edit_values(&bare, &args).unwrap().1, None);
        }
        let explicit = json!({"metadata":{"kind":"replace","value":{}}});
        assert_eq!(
            bound.edit_values(&bare, &explicit).unwrap().1,
            Some(json!({}))
        );
        let mut args = json!({"body":{"kind":"merge","value":{"rack":"new"}},"metadata":{"kind":"merge","value":{"map":{"b":2},"n":null}}});
        assert_eq!(
            bound.edit_values(&live, &args),
            Ok((
                json!({"rack":"new","capacity":3}),
                Some(json!({"map":{"b":2},"n":null}))
            ))
        );
        args["metadata"] = json!({"kind":"jsonpatch","operations":[{"op":"remove","path":"/map"}]});
        assert_eq!(bound.edit_values(&live, &args).unwrap().1, Some(json!({})));
        args["metadata"]["operations"][0]["path"] = json!("/missing");
        assert_eq!(bound.edit_values(&live, &args), Err(InvalidState));
        for bad in [
            json!({"type":null}),
            json!({"body":{"kind":"replace","value":{}}}),
            json!({"body":{"kind":"merge","value":{"capacity":null}}}),
        ] {
            assert_eq!(bound.edit_values(&live, &bad), Err(InvalidState));
        }
        assert_eq!(
            bound.edit_values(&live, &json!({"authority":null})),
            Err(Unsupported)
        );
        assert_eq!(
            bound.edit_values(&live, &json!({"authority":"urn:example:bad"})),
            Err(InvalidType)
        );
        assert_eq!(live, original);
        let clash = doc.replace("Bin:", "Package:");
        let other = Installation::bind(&model, &core, &clash, &digest(clash.as_bytes())).unwrap();
        let shorthand = json!({"type":"Package"});
        assert_eq!(other.resolve_write(&shorthand, false), Err(InvalidType));
        assert_eq!(other.resolve_write(&shorthand, true), Ok(()));
        assert_eq!(
            other.resolve_write(&json!({"type":"warehouse/Package"}), false),
            Ok(())
        );
    }
}

#[test]
fn exact_nested_patch_test() {
    let before = json!({"n":[1, {"wide":1000000000000000100u64}]});
    let patch = |wide: &str| {
        let raw = format!(
            r#"{{"arguments":{{"kind":"jsonpatch","operations":[{{"op":"test","path":"/n","value":[1.0,{{"wide":{wide}}}]}}]}}}}"#
        );
        crate::rc811::request::decode(raw.as_bytes()).unwrap()["arguments"].take()
    };
    assert_eq!(
        edit(Some(&before), Some(&patch("1.0000000000000001e18"))).unwrap(),
        before
    );
    for n in ["1000000000000000101", "1000000000000000128"] {
        assert_eq!(
            edit(Some(&before), Some(&patch(n))),
            Err(Refusal::InvalidState)
        );
    }
}
