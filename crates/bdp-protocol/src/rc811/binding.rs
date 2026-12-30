//! Ordinary Calls of the fixed local Core installation (Protocol §5.2).
//! Specialized members intentionally have no ordinary method here.
use super::{catalog::leaf::Installation, create::compile, id_path};
use crate::route::rc8::{scalar_query, Target};
use serde_json::{json, Value};
use std::sync::OnceLock;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Member {
    Show,
    List,
    Create,
    Update,
    Delete,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failure {
    Invalid,
    Unsupported,
    Method,
}

impl Installation {
    /// The caller distinguishes absent, retired and live targets. A live
    /// target without an ordinary method gets 405 with an empty Allow.
    pub fn callable(&self, address: &str) -> Option<Member> {
        let row = self.points().get(address)?;
        let body = &row["body"];
        let core = &self.points()["sys/packages/core"]["body"];
        let name = body["memberName"].as_str()?;
        if row["type"] != "Operation"
            || body["packageAuthority"] != core["packageAuthority"]
            || core["members"][name]["id"] != address
        {
            return None;
        }
        let member = match name {
            "list" => Member::List,
            "show" => Member::Show,
            "create" => Member::Create,
            "update" => Member::Update,
            "delete" => Member::Delete,
            _ => return None,
        };
        (body["safe"] == member.safe()).then_some(member)
    }
}

#[derive(Debug, PartialEq)]
pub struct Query {
    pub arguments: Value,
    pub format: Option<String>,
    pub size: Option<String>,
}

// The declaration checks the array shape. Core dynamic field validation
// also applies to unsupported guards and unreachable negated conditions.
fn known_path(mut predicate: &Value) -> bool {
    while predicate["kind"] == "not" {
        predicate = &predicate["condition"];
    }
    let Some(path) = predicate.get("field") else {
        return true;
    };
    static RESOURCE: OnceLock<Value> = OnceLock::new();
    let fields = RESOURCE.get_or_init(|| {
        let mut schema: Value = serde_json::from_str(include_str!("contract.json")).unwrap();
        schema["$defs"]["core.rep__any"]["properties"].take()
    });
    path[0]
        .as_str()
        .is_some_and(|name| fields.get(name).is_some())
}

impl Member {
    pub fn safe(self) -> bool {
        matches!(self, Self::List | Self::Show)
    }

    /// Decode GET form data once. Keep the Protocol controls separate so
    /// the caller can negotiate media before checking size compatibility.
    pub fn get(self, raw: &str) -> Result<Query, Failure> {
        use Failure::*;
        let names: &[&str] = match self {
            Self::Show => &["target", "bdp-format", "bdp-page-size"],
            Self::List => &["includeSystem", "limit", "bdp-format", "bdp-page-size"],
            _ => return Err(Method),
        };
        let mut query =
            scalar_query(raw, names, &Target::Call(String::new())).map_err(|_| Invalid)?;
        let format = query.remove("bdp-format");
        let size = query.remove("bdp-page-size");
        let mut args = json!({});
        for (name, value) in query {
            args[&name] = match name.as_str() {
                "target" => {
                    let (id, rev) = value
                        .split_once('@')
                        .map_or((value.as_str(), None), |(i, r)| (i, Some(r)));
                    let mut target = json!({"id":id});
                    if let Some(r) = rev {
                        target["rev"] = json!(r);
                    }
                    target
                }
                "includeSystem" => json!(value.parse::<bool>().map_err(|_| Invalid)?),
                "limit" => {
                    if value.trim() != value {
                        return Err(Invalid);
                    }
                    super::request::exact_numbers("limit", value.as_bytes())
                        .map_err(|_| Invalid)?;
                    serde_json::from_str(&value).map_err(|_| Invalid)?
                }
                _ => return Err(Invalid),
            };
        }
        Ok(Query {
            arguments: args,
            format,
            size,
        })
    }

    /// Apply the same signature and profile restrictions to decoded GET
    /// and POST arguments. No resource lookup or Call identity allocation.
    pub fn validate(self, base: &str, args: &Value) -> Result<(), Failure> {
        self.arguments(base, args)?;
        if self == Self::List
            && (args.get("select").is_some()
                || args.get("sort").is_some()
                || args["where"].as_array().is_some_and(|a| !a.is_empty()))
        {
            return Err(Failure::Invalid);
        }
        if args["ifAbsent"] == true
            || args.get("precondition").is_some()
            || args.get("ifAffected").is_some()
        {
            return Err(Failure::Unsupported);
        }
        Ok(())
    }

    /// Common argument shape and cross-field rules. The fixed profile and
    /// independently mapped installations apply different guard limits.
    pub(super) fn arguments(self, base: &str, args: &Value) -> Result<(), Failure> {
        use Failure::*;
        use Member::*;
        static SCHEMAS: OnceLock<[jsonschema::Validator; 5]> = OnceLock::new();
        let validators = SCHEMAS.get_or_init(|| {
            ["show", "list", "create", "update", "delete"]
                .map(|n| compile(&format!("{n}.arguments")))
        });
        if !validators[self as usize].is_valid(args) {
            return Err(Invalid);
        }
        if args["precondition"]
            .as_array()
            .is_some_and(|tests| !tests.iter().all(known_path))
        {
            return Err(Invalid);
        }
        if let Some(target) = args.get("target") {
            if !target["scope"].is_null() && target["scope"] != base
                || target["rev"] == ""
                || id_path(target["id"].as_str().ok_or(Invalid)?).is_err()
            {
                return Err(Invalid);
            }
        }
        if let Some(requested) = args.get("requestedId") {
            let id = requested["value"].as_str().ok_or(Invalid)?;
            let check = if requested["kind"] == "prefix" {
                id.strip_suffix('/').unwrap_or(id)
            } else {
                id
            };
            if id_path(check).is_err() || id == "sys" || id.starts_with("sys/") {
                return Err(Invalid);
            }
        }
        if self == List
            && (args
                .get("limit")
                .is_some_and(|v| !v.as_f64().is_some_and(|n| (0.0..=1000.0).contains(&n)))
                || args["sort"]
                    .as_array()
                    .is_some_and(|keys| !keys.iter().all(known_path))
                || args.get("select").is_some_and(|s| {
                    matches!(
                        super::selector::Selector::parse(&s.to_string()),
                        Err(Invalid)
                    )
                })
                || args["where"]
                    .as_array()
                    .is_some_and(|a| !a.iter().all(known_path)))
        {
            return Err(Invalid);
        }
        if args["ifRevision"] == ""
            || args["ifAbsent"] == true
                && (args["upsert"] != true
                    || args.get("precondition").is_some()
                    || args.get("ifRevision").is_some())
        {
            return Err(Invalid);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{Failure::*, Member::*, *};
    const BASE: &str = "http://127.0.0.1/v-bdp/";

    #[test]
    fn form_once() {
        let q = Show
            .get("target=x%2F%252D%40r+1%2B%40a%252B&bdp-format=json")
            .unwrap();
        assert_eq!(
            q.arguments,
            json!({"target":{"id":"x/%2D","rev":"r 1+@a%2B"}})
        );
        assert_eq!(q.format.as_deref(), Some("json"));
        assert_eq!(Show.validate(BASE, &q.arguments), Ok(()));
        for s in [
            "target=a&%74arget=b",
            "target=%xx",
            "select=a",
            "target=x&bdp-format=json&bdp-format=json",
        ] {
            assert_eq!(Show.get(s), Err(Invalid));
        }
        for m in [Create, Update, Delete] {
            assert_eq!(m.get(""), Err(Method));
        }
        for s in ["", "target=x@", "target=%2D", "target=a%2F.."] {
            assert_eq!(
                Show.validate(BASE, &Show.get(s).unwrap().arguments),
                Err(Invalid)
            );
        }
        for s in [
            "includeSystem=1",
            "limit=01",
            "limit=1000000000000000.3",
            "limit=-10000000000000003e-1",
            "limit=1+",
            "where=x",
            "limit=1&limit=2",
        ] {
            assert_eq!(List.get(s), Err(Invalid));
        }
        assert_eq!(List.get("").unwrap().arguments, json!({}));
        assert_eq!(
            List.get("includeSystem=false&limit=0&bdp-page-size=1")
                .unwrap(),
            Query {
                arguments: json!({"includeSystem":false,"limit":0}),
                format: None,
                size: Some("1".into())
            }
        );
    }

    #[test]
    fn list_selection_is_part_of_the_signature_but_disabled_locally() {
        for selector in [
            json!({}),
            json!({"include":[]}),
            json!({"include":["/body/title"],"omit":["/metadata"]}),
            json!({"expand":["parent"]}),
        ] {
            let args = json!({"select":selector});
            assert_eq!(List.arguments(BASE, &args), Ok(()));
            assert_eq!(List.validate(BASE, &args), Err(Invalid));
        }
        for selector in [json!(null), json!({"include":["/bad~2"]})] {
            assert_eq!(
                List.arguments(BASE, &json!({"select":selector})),
                Err(Invalid)
            );
        }
    }

    #[test]
    fn list_paths_before_profile_admission() {
        let key = json!({"field":["body","a"],"direction":"desc"});
        let test = json!({"kind":"compare","op":"eq","field":["body","a"],"value":false});
        let args = json!({"sort":[key,{"field":["id","id"]}],"where":[test]});
        assert_eq!(List.arguments(BASE, &args), Ok(()));
        assert_eq!(List.validate(BASE, &args), Err(Invalid));
        for field in [json!([]), json!(["title"])] {
            for invalid in [
                json!({"sort":[key,{"field":field}]}),
                json!({"where":[test,{"kind":"not","condition":{"kind":"has","field":field}}]}),
            ] {
                assert_eq!(List.arguments(BASE, &invalid), Err(Invalid));
            }
        }
    }

    #[test]
    fn signature_before_lookup() {
        for args in [
            json!({}),
            json!({"where":[]}),
            json!({"limit":0}),
            json!({"limit":1000}),
        ] {
            assert_eq!(List.validate(BASE, &args), Ok(()));
        }
        for args in [
            json!({"limit":1001}),
            json!({"limit":-1}),
            json!({"sort":[]}),
            json!({"select":{}}),
            json!({"includeSystem":null}),
            json!({"where":[{"kind":"has","field":["type"]}]}),
        ] {
            assert_eq!(List.validate(BASE, &args), Err(Invalid));
        }
        for m in [Show, Update, Delete] {
            assert_eq!(
                m.validate(BASE, &json!({"target":{"scope":BASE,"id":"a"}})),
                Ok(())
            );
            assert_eq!(
                m.validate(
                    BASE,
                    &json!({"target":{"scope":"http://127.0.0.1/","id":"a"}})
                ),
                Err(Invalid)
            );
        }
        assert_eq!(
            Delete.validate(
                BASE,
                &json!({"target":{"id":"missing"},"ifAffected":"token","dryRun":true})
            ),
            Err(Unsupported)
        );
        assert_eq!(
            Update.validate(BASE, &json!({"target":{"id":"a"},"ifAbsent":true})),
            Err(Invalid)
        );
        assert_eq!(
            Update.validate(
                BASE,
                &json!({"target":{"id":"a"},"ifAbsent":true,"upsert":true})
            ),
            Err(Unsupported)
        );
        assert_eq!(
            Create.validate(BASE, &json!({"type":"Leaf","body":null})),
            Ok(())
        );
        assert_eq!(
            Create.validate(
                BASE,
                &json!({"type":"Leaf","requestedId":{"kind":"exact","value":"sys/a"}})
            ),
            Err(Invalid)
        );
    }

    #[test]
    fn guard_path_precedes_capability() {
        for m in [Update, Delete] {
            for field in [
                json!([]),
                json!(["unknown"]),
                json!(["title"]),
                json!(["body", "title"]),
            ] {
                let want = if field[0] == "body" {
                    Unsupported
                } else {
                    Invalid
                };
                for test in [
                    json!({"kind":"has","field":field}),
                    json!({"kind":"not","condition":{"kind":"not","condition":{"kind":"missing","field":field}}}),
                ] {
                    let a = json!({"target":{"id":"missing"},"precondition":[{"kind":"has","field":["type"]},test]});
                    assert_eq!(
                        m.validate("http://127.0.0.1/", &a),
                        Err(want),
                        "{m:?} {field}"
                    );
                }
            }
        }
    }
}
