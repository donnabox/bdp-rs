//! Whole JSON settlement for the five ordinary local Core methods.
//! The caller verifies version, media, completion and exact binding.
//! Validate without rewriting any output bytes.
use super::{binding::Member, create::compile, id_path, local_identity};
use crate::server::operation::unique_names;
use reqwest::header::HeaderMap;
use serde_json::Value;
use std::sync::OnceLock;
use url::Url;

fn correlated(h: &HeaderMap) -> bool {
    ["bdp-call-id", "bdp-cause"].into_iter().all(|name| {
        let mut fields = h.get_all(name).iter();
        fields.next().is_some_and(|v| {
            v.as_bytes().is_ascii()
                && serde_json::from_slice::<String>(v.as_bytes()).is_ok_and(|s| !s.is_empty())
        }) && fields.next().is_none()
    })
}

pub(super) fn problem(status: u16, v: &Value) -> bool {
    static SCHEMA: OnceLock<jsonschema::Validator> = OnceLock::new();
    (400..600).contains(&status)
        && v["status"] == status
        && SCHEMA.get_or_init(|| compile("Problem")).is_valid(v)
        && ["type", "instance"].iter().all(|k| {
            v.get(*k)
                .is_none_or(|s| s.as_str().is_some_and(|text| Url::parse(text).is_ok()))
        })
}

pub struct Expected<'a> {
    pub base: &'a Url,
    pub member: Member,
    pub arguments: &'a Value,
    pub get: bool,
    pub versioned: bool,
}
/// Protocol §§2.4, 6.1. Show and List never carry backup markers.
/// Selection can omit the body, so the caller checks its presence separately.
pub(super) fn read_shape(r: &Value, versioned: bool) -> bool {
    static PROJECTED: OnceLock<jsonschema::Validator> = OnceLock::new();
    PROJECTED
        .get_or_init(|| compile("ProjectedResource"))
        .is_valid(r)
        && (versioned || r["provenance"].get("previousRevision").is_none())
}

impl Expected<'_> {
    pub fn accepts(&self, caps: &Value, status: u16, h: &HeaderMap, bytes: &[u8]) -> bool {
        outcome(
            caps,
            status,
            h,
            bytes,
            self.get,
            self.member.safe(),
            None,
            |v| self.success(v),
        )
    }
    pub(super) fn success(&self, v: &Value) -> bool {
        use Member::*;
        static REP: OnceLock<jsonschema::Validator> = OnceLock::new();
        static DELETE: OnceLock<jsonschema::Validator> = OnceLock::new();
        let args = self.arguments;
        let target = &args["target"];
        let local = |id: &Value| {
            local_identity(self.base, id)
                && id["id"].as_str().is_some_and(|s| id_path(s).is_ok())
                && id
                    .get("rev")
                    .is_none_or(|r| r.as_str().is_some_and(|r| !r.is_empty()))
        };
        let row = |r: &Value| {
            let write = matches!(self.member, Create | Update);
            let valid = if write {
                REP.get_or_init(|| compile("rep__any")).is_valid(r)
            } else {
                read_shape(r, self.versioned)
            };
            // A partial descendant can be absent. Selecting the entire
            // body (also the default) still requires a body in the result.
            let select = &args["select"];
            let covers_body = |paths: &Value| {
                paths
                    .as_array()
                    .is_some_and(|paths| paths.iter().any(|p| p == "" || p == "/body"))
            };
            let may_omit = self.member.safe()
                && (covers_body(&select["omit"])
                    || (select["include"].is_array() && !covers_body(&select["include"])));
            valid
                && local(&r["id"])
                && match (self.versioned, r["id"].get("rev")) {
                    (false, Some(_)) => false,
                    (true, None) => !write && r["storageClass"] == "intrinsic",
                    _ => true,
                }
                && r.get("body")
                    .map_or(may_omit, |body| body.is_null() == (r["retired"] == true))
                && (r["retired"] != true || self.member == Show && target["rev"].is_string())
        };
        match self.member {
            List => v.as_array().is_some_and(|rows| {
                let limit = args["limit"].as_f64().unwrap_or(0.) as u64;
                let mut ids = std::collections::BTreeSet::new();
                (limit == 0 || rows.len() as u64 <= limit)
                    && rows.iter().all(|r| {
                        row(r)
                            && r["id"]["id"].as_str().is_some_and(|id| {
                                ids.insert(id)
                                    && (args["includeSystem"] == true || !id.starts_with("sys/"))
                            })
                    })
            }),
            Show | Update => {
                row(v)
                    && v["id"]["id"] == target["id"]
                    && (self.member != Show
                        || target.get("rev").is_none_or(|r| *r == v["id"]["rev"]))
            }
            Create => {
                row(v)
                    && (args["requestedId"]["kind"] != "exact"
                        || v["id"]["id"] == args["requestedId"]["value"])
            }
            Delete => {
                let preview = args["dryRun"] == true;
                DELETE.get_or_init(|| compile("delete.success")).is_valid(v)
                    && v["dryRun"] == preview
                    && v["affected"].as_array().is_some_and(|ids| {
                        let mut seen = std::collections::BTreeSet::new();
                        ids.first().is_some_and(|id| id["id"] == target["id"])
                            && v["cascadeRequired"] == (ids.len() > 1)
                            && (ids.len() == 1 || preview || args["cascade"] == true)
                            && ids.iter().all(|id| {
                                local(id)
                                    && id["id"].as_str().is_some_and(|s| seen.insert(s))
                                    && id.get("rev").is_some() == (self.versioned && !preview)
                            })
                    })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn get_correlation_and_delivery() {
        let base = Url::parse("http://localhost/v-bdp/").unwrap();
        let check = Expected {
            base: &base,
            member: Member::Show,
            arguments: &json!({"target":{"id":"a"}}),
            versioned: true,
            get: true,
        };
        let mut h = HeaderMap::new();
        h.insert("content-type", "application/json".parse().unwrap());
        let good =
            br#"{"kind":"success","value":{"id":{"id":"a","rev":"r"},"type":"Bin","body":false}}"#;
        for name in ["bdp-call-id", "bdp-cause"] {
            h.insert(name, r#""c""#.parse().unwrap());
        }
        assert!(check.accepts(&Value::Null, 200, &h, good));
        for name in ["bdp-call-id", "bdp-cause"] {
            let mut bad = h.clone();
            bad.remove(name);
            assert!(!check.accepts(&Value::Null, 200, &bad, good));
            for raw in ["c", "null", "42", r#""""#] {
                bad.insert(name, raw.parse().unwrap());
                assert!(!check.accepts(&Value::Null, 200, &bad, good));
            }
            let mut repeated = h.clone();
            repeated.append(name, r#""c""#.parse().unwrap());
            assert!(!check.accepts(&Value::Null, 200, &repeated, good));
        }
        for value in [
            json!({"id":{"id":"a","rev":"r"},"type":"Bin"}),
            json!({"id":{"id":"a","rev":"r"},"type":"Bin","body":null}),
            json!({"id":{"id":"b","rev":"r"},"type":"Bin","body":0}),
        ] {
            assert!(!check.accepts(
                &Value::Null,
                200,
                &h,
                &serde_json::to_vec(&json!({"kind":"success","value":value})).unwrap()
            ));
        }
        assert!(!check.accepts(&Value::Null, 409, &h, good));
    }
    #[test]
    fn reply_declarations_follow_the_carrier() {
        let base = Url::parse("http://localhost/").unwrap();
        let mut check = Expected {
            base: &base,
            member: Member::List,
            arguments: &json!({}),
            versioned: true,
            get: true,
        };
        let caps = json!({"replyMetadata":[{"name":"Count","type":{"kind":"scalar","of":"integer"},"required":true}]});
        let mut h = HeaderMap::new();
        h.insert("content-type", "application/json".parse().unwrap());
        for name in ["bdp-call-id", "bdp-cause"] {
            h.insert(name, r#""c""#.parse().unwrap());
        }
        for (status, raw) in [
            (200, r#"{"kind":"success","value":[]}"#),
            (200, r#"{"kind":"canceled"}"#),
            (
                400,
                r#"{"kind":"fault","problem":{"type":"urn:example:bad","status":400,"code":"invalid-parameter","title":"bad","retry":"never"}}"#,
            ),
        ] {
            h.remove("bdp-meta-count");
            assert!(!check.accepts(&caps, status, &h, raw.as_bytes()));
            h.insert("bdp-meta-count", "1e0".parse().unwrap());
            assert!(check.accepts(&caps, status, &h, raw.as_bytes()));
            h.append("bdp-meta-count", "1".parse().unwrap());
            assert!(!check.accepts(&caps, status, &h, raw.as_bytes()));
        }
        check.get = false;
        let h = HeaderMap::from_iter([(
            reqwest::header::CONTENT_TYPE,
            "application/json".parse().unwrap(),
        )]);
        for (raw, ok) in [
            (r#"{"Count":900719925474099312345}"#, true),
            (r#"{"Count":9007199254740993.1}"#, false),
            (r#"{"Count":1.0,"extra":null}"#, true),
            (r#"{"Count":1,"Co\u0075nt":2}"#, false),
            (r#"{"count":1}"#, false),
            ("null", false),
        ] {
            let bytes = format!(
                r#"{{"callId":"c","cause":"c","outcome":{{"kind":"canceled"}},"metadata":{raw}}}"#
            );
            assert_eq!(check.accepts(&caps, 200, &h, bytes.as_bytes()), ok, "{raw}");
        }
    }
    #[test]
    fn post_owns_its_correlation() {
        let base = Url::parse("http://localhost/").unwrap();
        let check = Expected {
            base: &base,
            member: Member::List,
            arguments: &json!({}),
            versioned: true,
            get: false,
        };
        let mut h = HeaderMap::new();
        h.insert("content-type", "application/json".parse().unwrap());
        h.insert("bdp-call-id", r#""mirror""#.parse().unwrap());
        let good = br#"{"callId":"c","cause":"p","outcome":{"kind":"success","value":[]}}"#;
        assert!(check.accepts(&Value::Null, 200, &h, good));
        for bad in [
            r#"{"cause":"p","outcome":{"kind":"success","value":[]}}"#,
            r#"{"callId":"c","cause":"p","outcome":{"kind":"success","value":[7]}}"#,
            r#"{"callId":"c","cause":"p","outcome":{"kind":"canceled","kind":"canceled"}}"#,
        ] {
            assert!(!check.accepts(&Value::Null, 200, &h, bad.as_bytes()));
        }
    }
    #[test]
    fn delete_identity_and_effect() {
        let base = Url::parse("http://localhost/").unwrap();
        let mut args = json!({"target":{"id":"a"},"dryRun":true});
        let mut v = json!({"dryRun":true,"affected":[{"id":"a"}],"cascadeRequired":false});
        let valid = |a: &Value, v: &Value| {
            Expected {
                base: &base,
                member: Member::Delete,
                arguments: a,
                versioned: true,
                get: false,
            }
            .success(v)
        };
        assert!(valid(&args, &v));
        v["affected"][0]["rev"] = json!("r");
        assert!(!valid(&args, &v));
        args["dryRun"] = json!(false);
        v["dryRun"] = json!(false);
        assert!(valid(&args, &v));
        v["cascadeRequired"] = json!(true);
        assert!(!valid(&args, &v));
        args["cascade"] = json!(true);
        for (name, ok) in [("a", false), ("b", true)] {
            v["affected"] = json!([{"id":"a","rev":"r"},{"id":name,"rev":"s"}]);
            assert_eq!(valid(&args, &v), ok);
            v["affected"].as_array_mut().unwrap().reverse();
            assert!(!valid(&args, &v));
        }
    }
    #[test]
    fn stored_pins_follow_profile() {
        let base = Url::parse("http://localhost/").unwrap();
        for member in [Member::Show, Member::List, Member::Create, Member::Update] {
            for selected in [false, true] {
                if selected && !member.safe() {
                    continue;
                }
                let mut args = json!({"target":{"id":"a"}});
                if selected {
                    args["select"] = json!({"include":[]})
                }
                for rev in [false, true] {
                    let mut row = json!({"type":"Note","id":{"id":"a"}});
                    if rev {
                        row["id"]["rev"] = json!("r")
                    }
                    if !selected {
                        row["body"] = json!(0)
                    }
                    let value = if member == Member::List {
                        json!([row])
                    } else {
                        row
                    };
                    for versioned in [false, true] {
                        let check = Expected {
                            base: &base,
                            member,
                            arguments: &args,
                            versioned,
                            get: false,
                        };
                        assert_eq!(
                            check.success(&value),
                            rev == versioned,
                            "{member:?} {selected} {versioned} {value}"
                        );
                    }
                }
            }
        }
    }
}

pub(super) fn outcome(
    caps: &Value,
    status: u16,
    h: &HeaderMap,
    bytes: &[u8],
    get: bool,
    safe: bool,
    failure: Option<&Value>,
    success: impl FnOnce(&Value) -> bool,
) -> bool {
    static REPLY: OnceLock<jsonschema::Validator> = OnceLock::new();
    static OUTCOME: OnceLock<jsonschema::Validator> = OnceLock::new();
    if !unique_names(bytes) {
        return false;
    }
    let Ok(doc) = serde_json::from_slice::<Value>(bytes) else {
        return false;
    };
    let mut media = h.get_all("content-type").iter();
    let Some(ty) = media.next().and_then(|m| m.to_str().ok()) else {
        return false;
    };
    if media.next().is_some() {
        return false;
    }
    let mut parts = ty.split(';').map(str::trim);
    let mime = parts.next().unwrap();
    if !parts.all(|p| p.eq_ignore_ascii_case("charset=utf-8")) {
        return false;
    }
    if mime.eq_ignore_ascii_case("application/problem+json") {
        return !h.contains_key("bdp-call-id")
            && !h.contains_key("bdp-cause")
            && problem(status, &doc);
    }
    if !mime.eq_ignore_ascii_case("application/json") {
        return false;
    }
    let outcome = if get {
        if super::metadata::reply(caps, h).is_err()
            || !safe
            || !correlated(h)
            || !OUTCOME
                .get_or_init(|| compile("Outcome__any__any"))
                .is_valid(&doc)
        {
            return false;
        }
        &doc
    } else {
        if !super::metadata::reply_body(caps, bytes)
            || !REPLY.get_or_init(|| compile("Reply")).is_valid(&doc)
            || doc["callId"] == ""
            || doc["cause"] == ""
        {
            return false;
        }
        &doc["outcome"]
    };
    match outcome["kind"].as_str() {
        Some("fault") => problem(status, &outcome["problem"]),
        Some("failure") => {
            status == 409 && failure.is_some_and(|ty| conforms(ty, &outcome["error"]))
        }
        Some("canceled") => status == 200,
        Some("success") => status == 200 && success(&outcome["value"]),
        _ => false,
    }
}

/// Validate the reflected result before exposing a successful or failed Reply.
/// Unknown declarations do not establish compatibility.
pub(super) fn conforms(ty: &Value, value: &Value) -> bool {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    match ty["kind"].as_str() {
        Some("scalar") => match ty["of"].as_str() {
            Some("string") => value.is_string(),
            Some("bytes") => value.as_str().is_some_and(|s| STANDARD.decode(s).is_ok()),
            Some("bool") => value.is_boolean(),
            Some("integer") => {
                value.is_number()
                    && bdp_primitives::decimal(&value.to_string()).is_some_and(|(_, _, p)| p >= 0)
            }
            Some("number") => value.is_number(),
            _ => false,
        },
        Some("any") => true,
        Some("literal") => ty
            .get("value")
            .is_some_and(|v| super::transfer::same_state(v, value)),
        Some("array" | "set") => value.as_array().is_some_and(|items| {
            items.iter().all(|item| conforms(&ty["element"], item))
                && (ty["kind"] == "array" || distinct(ty, items))
        }),
        Some("union") => ty["options"]
            .as_array()
            .is_some_and(|options| options.iter().any(|option| conforms(option, value))),
        Some("ref") => value.as_object().is_some_and(|obj| {
            obj.keys().all(|k| matches!(k.as_str(), "id" | "rev"))
                && value["id"].as_str().is_some_and(|id| id_path(id).is_ok())
                && value
                    .get("rev")
                    .is_none_or(|rev| rev.as_str().is_some_and(|r| !r.is_empty()))
        }),
        Some("record") => value
            .as_object()
            .zip(ty["properties"].as_array())
            .is_some_and(|(obj, props)| {
                (ty["open"] == true || obj.keys().all(|k| props.iter().any(|p| p["name"] == *k)))
                    && props.iter().all(|p| {
                        p["name"].as_str().is_some_and(|name| match obj.get(name) {
                            None => p["required"] == false,
                            Some(v) => conforms(&p["type"], v),
                        })
                    })
            }),
        _ => false,
    }
}

#[test]
fn reflected_scalar_shapes() {
    use serde_json::json;
    let int = json!({"kind":"scalar","of":"integer"});
    let bytes = json!({"kind":"scalar","of":"bytes"});
    assert!(conforms(&int, &json!(1.0)));
    assert!(!conforms(&int, &json!(1.5)));
    assert!(!conforms(&int, &json!("1")));
    assert!(conforms(&bytes, &json!("AAH/")));
    assert!(!conforms(&bytes, &json!("bad!")));
}

#[test]
fn declared_settlement_checks_both_arms() {
    use serde_json::json;
    let mut headers = HeaderMap::new();
    headers.insert("content-type", "application/json".parse().unwrap());
    for (kind, pass, fail) in [
        ("bytes", json!("AAH/"), json!("bad!")),
        ("integer", json!(1.0), json!(1.5)),
        ("integer", json!(1), json!("1")),
    ] {
        let ty = json!({"kind":"scalar","of":kind});
        for (v, valid) in [(pass, true), (fail, false)] {
            for (status, arm) in [
                (200, json!({"kind":"success","value":v})),
                (409, json!({"kind":"failure","error":v})),
            ] {
                let reply = json!({"callId":"c","cause":"c","outcome":arm});
                assert_eq!(
                    outcome(
                        &Value::Null,
                        status,
                        &headers,
                        reply.to_string().as_bytes(),
                        false,
                        false,
                        Some(&ty),
                        |v| conforms(&ty, v)
                    ),
                    valid,
                    "{reply}"
                );
            }
        }
    }
}

#[test]
fn declared_set_keys() {
    use serde_json::json;
    let mut ty = json!({"kind":"array","element":{"kind":"scalar","of":"string"}});
    let twice = json!(["a", "a"]);
    assert!(conforms(&ty, &twice));
    ty["kind"] = json!("set");
    assert!(!conforms(&ty, &twice));
    assert!(conforms(&ty, &json!(["a", "b"])));
    let keyed = json!({"kind":"set","on":["i","j"],"element":{"kind":"record","open":true,"properties":[
        {"name":"i","type":{"kind":"scalar","of":"integer"},"required":true},
        {"name":"j","type":{"kind":"scalar","of":"string"},"required":true}
    ]}});
    assert!(!conforms(
        &keyed,
        &json!([{"i":1,"j":"a","v":0},{"j":"a","i":1.0,"v":2}])
    ));
    assert!(conforms(
        &keyed,
        &json!([{"i":1,"j":"a"},{"i":1.0,"j":"b"}])
    ));
}

// Keys are typed, so JSON numbers do not collide with strings. Nested
// declared sets compare by membership, while arrays preserve order.
#[derive(PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Key<'a> {
    Null,
    Bool(bool),
    Text(&'a str),
    Number(bool, String, i64),
    Seq(Vec<Key<'a>>),
    Map(std::collections::BTreeMap<&'a str, Key<'a>>),
}

fn key<'a>(ty: &Value, v: &'a Value) -> Option<Key<'a>> {
    Some(match v {
        Value::Null => Key::Null,
        Value::Bool(b) => Key::Bool(*b),
        Value::String(s) => Key::Text(s),
        Value::Number(n) => {
            let (sign, digits, power) = bdp_primitives::decimal(&n.to_string())?;
            Key::Number(sign, digits, power)
        }
        Value::Array(items) => {
            let mut values = items
                .iter()
                .map(|item| key(&ty["element"], item))
                .collect::<Option<Vec<_>>>()?;
            if ty["kind"] == "set" {
                values.sort_unstable()
            }
            Key::Seq(values)
        }
        Value::Object(obj) => Key::Map(
            obj.iter()
                .map(|(k, v)| Some((k.as_str(), key(property(ty, k), v)?)))
                .collect::<Option<_>>()?,
        ),
    })
}

fn property<'a>(ty: &'a Value, k: &str) -> &'a Value {
    ty["properties"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|p| p["name"] == k)
        .map_or(&Value::Null, |p| &p["type"])
}

fn distinct(ty: &Value, items: &[Value]) -> bool {
    let mut seen = std::collections::HashSet::new();
    let element = &ty["element"];
    items.iter().all(|v| {
        let identity = if let Some(on) = ty.get("on") {
            on.as_array()
                .and_then(|names| {
                    names
                        .iter()
                        .map(|n| {
                            let k = n.as_str()?;
                            key(property(element, k), v.get(k)?)
                        })
                        .collect::<Option<Vec<_>>>()
                })
                .map(Key::Seq)
        } else {
            key(element, v)
        };
        identity.is_some_and(|id| seen.insert(id))
    })
}
