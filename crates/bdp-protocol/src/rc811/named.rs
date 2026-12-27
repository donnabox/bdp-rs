//! Structural gate for ordinary Core Calls under independently attested
//! named types (BDP f9dc15d2). This never obtains an authority from a peer.
use super::binding::Member;
use serde_json::{Value, json};

fn named(authority: &str, name: &str) -> Value {
    json!({"kind":"type-ref","id":{"authority":authority,"memberName":name}})
}

fn scalar(kind: &str) -> Value {
    json!({"kind":"scalar","of":kind})
}

fn nullable(ty: Value) -> Value {
    json!({"kind":"union","options":[ty,{"kind":"literal","value":null}]})
}

impl Member {
    /// This checks the shape used by our argument and settlement validators.
    /// It does not grant trust. The caller must also verify the package and
    /// definition pins, resolved imports, exact whole descriptors and limits.
    pub fn matches_named(self, signature: &Value, core: &str, model: &str) -> bool {
        if core.is_empty() || model.is_empty() || core == model {
            return false;
        }
        let c = |name| named(core, name);
        let m = |name| named(model, name);
        let generic = |name, arg: Value| {
            let mut ty = c(name);
            ty["arguments"] = json!([arg]);
            ty
        };
        let target = || generic("unpinned", json!({"kind":"any"}));
        let boolean = || scalar("bool");
        let rep = || json!({"kind":"rep","body":{"kind":"any"}});
        let projected = || c("ProjectedResource");
        let (fields, result) = match self {
            Self::Show => (
                vec![("target", json!({"kind":"ref"})), ("select", c("selector"))],
                projected(),
            ),
            Self::List => (
                vec![
                    ("where", c("Filter")),
                    ("sort", json!({"kind":"array","element":c("SortKey")})),
                    ("limit", scalar("integer")),
                    ("select", c("selector")),
                    ("includeSystem", boolean()),
                ],
                json!({"kind":"sequence","element":projected()}),
            ),
            Self::Create => (
                vec![
                    ("type", m("PathString")),
                    ("authority", nullable(m("Authority"))),
                    ("body", json!({"kind":"any"})),
                    ("metadata", m("Metadata")),
                    ("requestedId", c("RequestedId")),
                ],
                rep(),
            ),
            Self::Update => (
                vec![
                    ("target", target()),
                    ("type", nullable(m("PathString"))),
                    ("authority", nullable(m("Authority"))),
                    ("body", generic("Edit", json!({"kind":"any"}))),
                    ("metadata", generic("Edit", m("Metadata"))),
                    ("ifRevision", m("Rev")),
                    ("precondition", c("Filter")),
                    ("upsert", boolean()),
                    ("ifAbsent", boolean()),
                ],
                rep(),
            ),
            Self::Delete => (
                vec![
                    ("target", target()),
                    ("ifRevision", m("Rev")),
                    ("precondition", c("Filter")),
                    ("cascade", boolean()),
                    ("ifAffected", scalar("string")),
                    ("dryRun", boolean()),
                ],
                c("DeleteResult"),
            ),
        };
        let Some(args) = signature["parameters"].as_array() else {
            return false;
        };
        if signature.as_object().is_none_or(|s| s.len() != 2)
            || signature["success"] != result
            || args.len() != fields.len()
        {
            return false;
        }
        args.iter()
            .zip(fields)
            .enumerate()
            .all(|(i, (arg, (name, ty)))| {
                arg["name"] == name
                    && arg["required"] == (i == 0 && self != Self::List)
                    && arg.as_object().is_some_and(|a| {
                        a.keys().all(|k| {
                            matches!(
                                k.as_str(),
                                "name" | "type" | "required" | "default" | "about" | "metadata"
                            )
                        })
                    })
                    && (arg["type"] == ty || (name == "limit" && arg["type"] == m("integer")))
                    && if name == "includeSystem" {
                        arg["default"] == false
                    } else {
                        arg.get("default").is_none()
                    }
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn named_list() {
        let core = "urn:test:kernel";
        let model = "urn:test:types";
        let mut sig = json!({"parameters":[
            {"name":"where","type":named(core,"Filter"),"required":false},
            {"name":"sort","type":{"kind":"array","element":named(core,"SortKey")},"required":false},
            {"name":"limit","type":scalar("integer"),"required":false},
            {"name":"select","type":named(core,"selector"),"required":false},
            {"name":"includeSystem","type":scalar("bool"),"required":false,"default":false}],
            "success":{"kind":"sequence","element":named(core,"ProjectedResource")}});
        let valid = |v: &Value| Member::List.matches_named(v, core, model);
        assert!(valid(&sig));
        sig["parameters"][2]["type"] = named(model, "integer");
        assert!(valid(&sig));
        for (pointer, value) in [
            ("/parameters/0/type/id/authority", json!(model)),
            ("/parameters/1/type/element/id/memberName", json!("Filter")),
            ("/parameters/2/type/id/authority", json!(core)),
            ("/parameters/3/required", Value::Null),
            ("/parameters/4/default", json!(true)),
            ("/success/element/id/authority", json!(model)),
        ] {
            let mut bad = sig.clone();
            *bad.pointer_mut(pointer).unwrap() = value;
            assert!(!valid(&bad), "{pointer}");
        }
        for i in 0..5 {
            let mut bad = sig.clone();
            bad["parameters"][i]
                .as_object_mut()
                .unwrap()
                .remove("required");
            assert!(!valid(&bad));
        }
        sig["parameters"][2]["default"] = Value::Null;
        assert!(!valid(&sig));
    }

    #[test]
    fn edits_are_not_interchangeable() {
        let core = "urn:test:core";
        let model = "urn:test:model";
        let param =
            |name: &str, ty: Value| json!({"name":name,"required":name=="target","type":ty});
        let applied = |name: &str, ty: Value| json!({"kind":"type-ref","id":{"authority":core,"memberName":name},"arguments":[ty]});
        let mut s = json!({"parameters":[
            param("target",applied("unpinned",json!({"kind":"any"}))),
            param("type",nullable(named(model,"PathString"))),
            param("authority",nullable(named(model,"Authority"))),
            param("body",applied("Edit",json!({"kind":"any"}))),
            param("metadata",applied("Edit",named(model,"Metadata"))),
            param("ifRevision",named(model,"Rev")),
            param("precondition",named(core,"Filter")),
            param("upsert",scalar("bool")),param("ifAbsent",scalar("bool"))
        ],"success":{"kind":"rep","body":{"kind":"any"}}});
        assert!(Member::Update.matches_named(&s, core, model));
        let original = s.clone();
        s["parameters"][4]["type"] = original["parameters"][3]["type"].clone();
        assert!(!Member::Update.matches_named(&s, core, model));
        let mut missing = original;
        missing["parameters"][0]["type"]
            .as_object_mut()
            .unwrap()
            .remove("arguments");
        assert!(!Member::Update.matches_named(&missing, core, model));
    }
}
