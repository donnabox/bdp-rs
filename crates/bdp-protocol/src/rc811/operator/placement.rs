//! One placement calculation for published help, execution and Core collision checks.
use super::inline::anchored::{CORE, MODEL};
use super::*;
use crate::rc811::{create, whole};
use std::sync::OnceLock;
use url::Url;

/// Return all command spellings together. Only absent paths allow inference.
/// A mode is selected by a host flag and never owns an independent path.
pub fn published_paths(row: &Value, package: Option<&Value>) -> Option<Vec<Vec<String>>> {
    let meta = &row["metadata"];
    let body = &row["body"];
    let hints = &meta["extern.cli"];
    if meta.get("extern.cli").is_some_and(|h| !h.is_object())
        || hints.get("hidden").is_some_and(|h| !h.is_boolean())
        || hints.get("modeOf").is_some()
    {
        return None;
    }
    let inferred;
    let paths = match meta.get("bdp.cli.paths") {
        Some(Value::Array(paths)) => paths,
        Some(_) => return None,
        None => {
            let Some(paths) = package.and_then(|pkg| infer(pkg, body, hints)) else {
                return None;
            };
            inferred = paths;
            &inferred
        }
    };
    let mut valid = Vec::new();
    for placement in paths {
        let Ok(words) = serde_json::from_value::<Vec<String>>(placement["words"].clone()) else {
            return None;
        };
        if !placement["outside"].is_boolean()
            || placement.as_object().is_none_or(|m| m.len() != 2)
            || words.is_empty()
            || words.iter().any(|s| {
                s.is_empty()
                    || s.starts_with('-')
                    || s.contains('/')
                    || s.contains(char::is_whitespace)
                    || s.contains(char::is_control)
            })
        {
            return None;
        }
        valid.push(words);
    }

    (!valid.is_empty()).then_some(valid)
}

// Split only at lower-case or digit to upper-case transitions. Legacy
// projected commands keep their original word spelling.
fn member_word(segment: &str) -> String {
    let mut out = String::new();
    let mut boundary = false;
    for ch in segment.chars() {
        if boundary && ch.is_uppercase() {
            out.push('-');
        }
        out.extend(ch.to_lowercase());
        boundary = ch.is_lowercase() || ch.is_ascii_digit();
    }
    out
}

fn infer(pkg: &Value, body: &Value, hints: &Value) -> Option<Vec<Value>> {
    let cli = pkg["metadata"].get("extern.cli");
    if cli.is_some_and(|v| !v.is_object()) {
        return None;
    }
    let root = match cli.and_then(|h| h.get("mount")) {
        None => vec![pkg["body"]["name"].as_str()?.to_owned()],
        Some(m) if m == "/" => vec![],
        Some(m) => m
            .as_str()?
            .strip_prefix('/')?
            .split('/')
            .map(String::from)
            .collect(),
    };
    let mut primary = root.clone();
    match hints.get("name") {
        Some(name) => primary.extend(name.as_str()?.split(' ').map(String::from)),
        None => primary.extend(body["memberName"].as_str()?.split('/').map(member_word)),
    }
    let mut paths = vec![json!({"words":primary,"outside":false})];
    if let Some(aliases) = hints.get("aliases") {
        for alias in aliases.as_array()? {
            let alias = alias.as_str()?;
            let mut words = if alias.starts_with('/') {
                vec![]
            } else {
                root.clone()
            };
            words.extend(
                alias
                    .strip_prefix('/')
                    .unwrap_or(alias)
                    .split('/')
                    .map(String::from),
            );
            paths.push(json!({"words":words,"outside":!words.starts_with(&root)}));
        }
    }
    Some(paths)
}

/// Join by exact installed identity and a unique visible binding under this scope's revision model.
pub(super) fn binding<'a>(
    base: &Url,
    caps: &Value,
    packages: &'a [Value],
    row: &Value,
) -> Option<&'a Value> {
    let op = &row["body"];
    let key = op["memberName"].as_str()?;
    let definition = &op["definition"];
    // Installed definitions use local references even when the public base
    // is known. Missing and explicit null are not interchangeable.
    let valid_pin = match caps["scope"]["revisionModel"].as_str()? {
        "versioned" => !definition["rev"].as_str()?.trim().is_empty(),
        "unversioned" => definition.get("rev").is_none(),
        _ => false,
    };
    if !valid_pin
        || definition.get("scope").is_some()
        || definition["id"].as_str()?.trim().is_empty()
        || crate::rc811::id_path(definition["id"].as_str()?).is_err()
        || op["packageAuthority"].as_str()?.is_empty()
    {
        return None;
    }
    let mut matches = packages.iter().filter(|pkg| {
        let body = &pkg["body"];
        body["packageAuthority"] == op["packageAuthority"]
            && body["members"][key]["id"] == row["id"]["id"]
    });
    let pkg = matches.next()?;
    let body = &pkg["body"];
    let pin = &body["definition"];
    let name = body["name"].as_str()?;
    static RESOURCE: OnceLock<jsonschema::Validator> = OnceLock::new();
    static PACKAGE: OnceLock<jsonschema::Validator> = OnceLock::new();
    if matches.next().is_some()
        || pkg["type"] != "Package"
        || pkg["authority"] != super::inline::anchored::MODEL
        || !whole(base, caps, pkg)
        || !RESOURCE
            .get_or_init(|| create::compile("Resource"))
            .is_valid(pkg)
        || !PACKAGE
            .get_or_init(|| {
                let mut schema: Value = serde_json::from_str(include_str!("../contract.json"))
                    .expect("embedded Model contract");
                schema["$ref"] = serde_json::json!("#/$defs/model.Package");
                jsonschema::validator_for(&schema).expect("embedded Package schema")
            })
            .is_valid(body)
        || pin != definition
        || packages.iter().any(|other| {
            !std::ptr::eq(other, pkg)
                && (other["id"]["id"] == pkg["id"]["id"] || other["body"]["name"] == name)
        })
    {
        return None;
    }
    Some(pkg)
}

// A sibling supplies no authority or request destination. It can veto a
// spelling only. Recheck the complete set at both discovery and dispatch.
pub(super) fn disjoint(
    base: &Url,
    caps: &Value,
    packages: &[Value],
    ops: &[Value],
    name: &str,
) -> Result<(), String> {
    static OPERATION: OnceLock<jsonschema::Validator> = OnceLock::new();
    for row in ops.iter().filter(|r| r["body"]["packageAuthority"] != CORE) {
        if row["authority"] != MODEL
            || row["type"] != "Operation"
            || row["retired"] == true
            || !whole(base, caps, row)
            || !OPERATION
                .get_or_init(|| create::compile("rep__model.Operation"))
                .is_valid(row)
        {
            return Err("invalid competing operation".into());
        }
        let pkg = if row["metadata"].get("bdp.cli.paths").is_none() {
            Some(binding(base, caps, packages, row).ok_or("unresolved competing binding")?)
        } else {
            None
        };
        let paths = published_paths(row, pkg).ok_or("unresolved competing placement")?;
        if paths.iter().any(|words| words == &["core", name]) {
            return Err("ambiguous Core command placement".into());
        }
    }
    Ok(())
}

#[test]
fn competing_spellings_use_whole_paths_and_pins() {
    let caps = json!({"scope":{"revisionModel":"versioned"}});
    let definition = json!({"id":"opaque/def","rev":"p9"});
    let pkg = json!({"id":{"id":"bindings/one","rev":"a"},"type":"Package","authority":MODEL,
        "body":{"name":"survey","version":"1.0.0","packageAuthority":"urn:example:survey",
        "imports":{},"members":{"report":{"id":"opaque/op"}},"definition":definition}});
    let row = json!({"id":{"id":"opaque/op","rev":"a"},"type":"Operation","authority":MODEL,
        "body":{"memberName":"report","definition":definition,"packageAuthority":"urn:example:survey",
        "signature":{"parameters":[],"success":{"kind":"scalar","of":"string"}}}});
    for mount in ["/", "/v-bdp/"] {
        let base = Url::parse(&format!("http://localhost{mount}")).unwrap();
        for name in ["show", "list"] {
            let check = |packages: &[Value], r: &Value| {
                disjoint(&base, &caps, packages, std::slice::from_ref(r), name)
            };
            let packages = std::slice::from_ref(&pkg);
            assert_eq!(check(packages, &row), Ok(()));
            let mut other = row.clone();
            other["metadata"] =
                json!({"extern.cli":{"aliases":["core/show","core/list","/core/show-more"]}});
            assert_eq!(check(packages, &other), Ok(()));
            other["metadata"]["extern.cli"]["aliases"] = json!([format!("/core/{name}")]);
            assert!(check(packages, &other).is_err());
            let mut moved = pkg.clone();
            moved["metadata"] = json!({"extern.cli":{"mount":"/core"}});
            other["metadata"]["extern.cli"] = json!({"aliases":[name]});
            assert!(check(&[moved], &other).is_err());
            other["body"]["definition"]["rev"] = json!("stale");
            assert!(check(packages, &other).is_err());
            other["metadata"]["bdp.cli.paths"] =
                json!([{"words":["outside","report"],"outside":true}]);
            assert_eq!(check(&[], &other), Ok(()));
            other["metadata"]["bdp.cli.paths"]
                .as_array_mut()
                .unwrap()
                .push(json!({"words":["core",name],"outside":true}));
            assert!(check(&[], &other).is_err());
            for bad in [json!([]), json!(null), json!([{"words":["x"],"outside":0}])] {
                other["metadata"]["bdp.cli.paths"] = bad;
                assert!(check(&[], &other).is_err());
            }
        }
    }
}

#[test]
fn definition_identity_tracks_revision_model() {
    for mount in ["/", "/v-bdp/"] {
        let base = Url::parse(&format!("http://localhost{mount}")).unwrap();
        for model in ["versioned", "unversioned"] {
            let caps = json!({"scope":{"revisionModel":model}});
            let mut definition = json!({"id":"definitions/survey"});
            let mut id = json!({"id":"bindings/local"});
            if model == "versioned" {
                definition["rev"] = json!("opaque+1");
                id["rev"] = json!("p");
            }
            let pkg = json!({"id":id,"type":"Package","authority":MODEL,
                "body":{"name":"survey","version":"1.0.0","packageAuthority":"urn:example:survey",
                "imports":{},"members":{"notes/asOf":{"id":"actions/42"}},"definition":definition}});
            let row = json!({"id":{"id":"actions/42"},"body":{"memberName":"notes/asOf","definition":definition,"packageAuthority":"urn:example:survey"}});
            let matches =
                |p: &Value, r: &Value| binding(&base, &caps, std::slice::from_ref(p), r).is_some();
            assert!(matches(&pkg, &row), "{model}");
            assert!(
                binding(
                    &base,
                    &json!({"scope":{"revisionModel":"unknown"}}),
                    std::slice::from_ref(&pkg),
                    &row
                )
                .is_none()
            );
            let mut duplicate = pkg.clone();
            duplicate["id"]["id"] = json!("bindings/other");
            duplicate["body"]["name"] = json!("other");
            for order in [[pkg.clone(), duplicate.clone()], [duplicate, pkg.clone()]] {
                assert!(binding(&base, &caps, &order, &row).is_none());
            }
            for bad in [
                json!({"id":"definitions/survey"}),
                json!({"id":"definitions/survey","rev":"opaque+1"}),
                json!({"id":"definitions/survey","rev":null}),
                json!({"id":"definitions/survey","rev":" "}),
                json!({"id":"definitions/survey","rev":1}),
                json!({"id":"definitions/survey","rev":"stale"}),
                json!({"id":"definitions/other","rev":"opaque+1"}),
                json!({"id":"definitions/survey","scope":null}),
                json!({"id":"definitions/survey","scope":base.as_str(),"rev":"opaque+1"}),
            ] {
                if bad == definition {
                    continue;
                }
                let mut p = pkg.clone();
                let mut r = row.clone();
                p["body"]["definition"] = bad.clone();
                r["body"]["definition"] = bad.clone();
                assert!(!matches(&p, &row) && !matches(&pkg, &r));
                // A changed nonempty pin or address on both sides can
                // still be a valid versioned binding.
                if model == "unversioned"
                    || !(bad == json!({"id":"definitions/survey","rev":"stale"})
                        || bad == json!({"id":"definitions/other","rev":"opaque+1"}))
                {
                    assert!(!matches(&p, &r));
                }
            }
        }
    }
}
