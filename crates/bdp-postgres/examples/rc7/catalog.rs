//! Trusted, already lowered package snapshots. No network resolution.
use super::*;
use std::collections::{BTreeMap, BTreeSet};

pub fn string<'a>(v: &'a Value, k: &str) -> Result<&'a str> {
    v[k].as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("missing or invalid {k}").into())
}
fn path(s: &str) -> bool {
    s.split('/')
        .all(|p| !matches!(p, "" | "." | "..") && !p.contains(char::is_whitespace))
}
fn pair(v: &Value) -> Result<(&str, &str)> {
    let uri = string(v, "authority")?;
    let name = string(v, "type")?;
    if v.as_object().unwrap().len() != 2 || !path(name) {
        return Err("invalid qualified type".into());
    }
    Ok((uri, name))
}
fn uri_ok(uri: &str) -> bool {
    // Deliberately narrow ASCII subset pending canonical spelling rules.
    let valid = |s: &str| {
        !s.is_empty()
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    };
    if let Some(rest) = uri.strip_prefix("https://") {
        return path(rest) && rest.split('/').all(valid);
    }
    uri.strip_prefix("urn:")
        .is_some_and(|s| s.contains(':') && s.split(':').all(valid))
}

type Key<'a> = (&'a str, &'a str);
pub fn compile(snapshot: &Value) -> Result<BTreeMap<Key<'_>, Value>> {
    let mut packages = BTreeMap::new();
    let mut types = BTreeMap::new();
    for d in snapshot["definitions"]
        .as_array()
        .ok_or("definitions required")?
    {
        let uri = string(d, "authority")?;
        if !uri_ok(uri)
            || packages.insert(uri, d).is_some()
            || !d["root"].is_string()
            || !d["includes"].is_object()
            || !d["requirements"].is_array()
            || !d["imports"].is_array()
        {
            return Err("invalid package closure".into());
        }
        for t in d["types"].as_array().ok_or("types required")? {
            let name = string(t, "type")?;
            if !path(name) || types.insert((uri, name), t).is_some() {
                return Err("invalid or duplicate type".into());
            }
        }
    }
    for d in packages.values() {
        for dep in d["imports"].as_array().unwrap() {
            if !packages.contains_key(dep.as_str().ok_or("invalid import")?) {
                return Err("missing import".into());
            }
        }
    }
    let mut out = BTreeMap::new();
    for &key in types.keys() {
        let mut seen = BTreeSet::new();
        let mut chain = Vec::new();
        let mut shape = json!({"ancestors":[]});
        let mut next = key;
        loop {
            if !seen.insert(next) {
                return Err("parent cycle".into());
            }
            let t = types.get(&next).ok_or("unknown parent")?;
            shape["ancestors"]
                .as_array_mut()
                .unwrap()
                .push(json!({"authority":next.0,"type":next.1}));
            chain.push(*t);
            let Some(parent) = t.get("parent") else { break };
            let parent = pair(parent)?;
            if parent.0 != next.0
                && !packages[next.0]["imports"]
                    .as_array()
                    .unwrap()
                    .contains(&json!(parent.0))
            {
                return Err("unlocked parent".into());
            }
            next = parent;
        }
        let mut fields = BTreeMap::new();
        for t in chain.into_iter().rev() {
            let mut local = BTreeMap::new();
            for field in t["fields"].as_array().ok_or("fields required")? {
                let name = string(field, "name")?;
                if fields.insert(name, field).is_some() {
                    return Err("field collision".into());
                }
                for role in ["title", "body"] {
                    if let Some(flag) = field.get(format!("extern.bdp.{role}")) {
                        if !flag.is_boolean() {
                            return Err("invalid designation".into());
                        }
                        if flag == true && local.insert(role, name).is_some() {
                            return Err(format!("duplicate {role}").into());
                        }
                    }
                }
            }
            for role in ["title", "body"] {
                let selector = format!("{role}Property");
                let chosen = if t.get(&selector).is_some() {
                    let explicit = string(t, &selector)?;
                    if local.get(role).is_some_and(|name| *name != explicit) {
                        return Err("conflicting selector".into());
                    }
                    explicit
                } else if let Some(name) = local.get(role) {
                    if shape.get(&selector).is_some() {
                        return Err(format!("duplicate {role}").into());
                    }
                    name
                } else {
                    continue;
                };
                let field = fields.get(chosen).ok_or("unknown selector")?;
                if field["type"] != "string"
                    || field["stored"] != true
                    || field.get("computed").is_some_and(|v| v != false)
                    || ["nullable", "optional"]
                        .iter()
                        .any(|k| field.get(*k).is_some_and(|v| !v.is_boolean()))
                {
                    return Err("designation requires stored string".into());
                }
                shape[&selector] = json!(chosen);
                shape[role] =
                    json!({"optional":field["optional"]==true,"nullable":field["nullable"]==true});
            }
            if shape.get("titleProperty").is_some()
                && shape["titleProperty"] == shape["bodyProperty"]
            {
                return Err("selectors must be distinct".into());
            }
        }
        out.insert(key, shape);
    }
    let mut ids = BTreeSet::new();
    let mut paths = BTreeSet::new();
    for b in snapshot["bindings"].as_array().ok_or("bindings required")? {
        let id = string(b, "id")?;
        let mount = string(b, "binding")?;
        let k = pair(&b["member"])?;
        let viewers = b["viewers"].as_array().ok_or("visibility required")?;
        if !id.starts_with('/')
            || !path(&id[1..])
            || !ids.insert(id)
            || !path(mount)
            || !paths.insert(format!("{mount}/{}", k.1))
            || viewers.iter().any(|v| !v.is_string())
            || !matches!(string(b, "kind")?, "type" | "operation")
            || !packages.contains_key(k.0)
            || (b["kind"] == "type" && !out.contains_key(&k))
        {
            return Err("invalid binding".into());
        }
    }
    Ok(out)
}

pub fn resolve(bindings: &Value, viewer: &str, arg: &Value) -> Result<Value> {
    if !arg.is_string() {
        pair(arg)?;
    }
    let mut found = None;
    for b in bindings.as_array().ok_or("no catalog")? {
        if b["kind"] != "type"
            || !b["viewers"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v == viewer || v == "*")
        {
            continue;
        }
        let m = &b["member"];
        let matches = match arg.as_str() {
            None => arg == m,
            Some(s) if s.starts_with('/') => b["id"] == s,
            Some(s) => {
                path(s)
                    && format!("/{}/{}", string(b, "binding")?, string(m, "type")?)
                        .ends_with(&format!("/{s}"))
            }
        };
        if matches {
            if found.is_some_and(|prev| prev != m) {
                return Err("ambiguous type".into());
            }
            found = Some(m);
        }
    }
    found.cloned().ok_or_else(|| "unknown type".into())
}
