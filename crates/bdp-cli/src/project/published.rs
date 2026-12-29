//! Explicit paths or a verified visible Package binding. Never split an installed ID.
use super::*;
impl Catalog {
    pub fn published<'a>(
        rows: impl Iterator<Item = (&'a Value, Option<&'a Value>)>,
        reserved: impl Fn(&str) -> bool,
    ) -> Result<Self, Refusal> {
        let mut c = Self::default().for_execution();
        let mut conflicts = std::collections::BTreeSet::new();
        // Group before registering any spelling, including across pages.
        let mut by_id = BTreeMap::new();
        for (row, package) in rows {
            if let Some(id) = row["id"]["id"].as_str() {
                by_id
                    .entry(id)
                    .and_modify(|slot| *slot = None)
                    .or_insert(Some((row, package)));
            }
        }
        let mut hosts = BTreeMap::new();
        let mut pending = BTreeMap::new();
        'operation: for (row, package) in by_id.into_values().flatten() {
            let meta = &row["metadata"];
            let hints = &meta["extern.cli"];
            if meta.get("extern.cli").is_some_and(|h| !h.is_object())
                || hints.get("hidden").is_some_and(|h| !h.is_boolean())
            {
                continue;
            }
            let Some(address) = row["id"]["id"].as_str() else {
                continue;
            };
            let body = &row["body"];
            let parameters = body["signature"]["parameters"]
                .as_array()
                .into_iter()
                .flatten();
            let mut params = Vec::new();
            for p in parameters {
                let name = p["name"]
                    .as_str()
                    .ok_or_else(|| Refusal("missing parameter name".into()))?
                    .to_owned();
                params.push(Param {
                    about: p["about"].as_str().unwrap_or_default().into(),
                    property: name.clone(),
                    name,
                    ty: p["type"].clone(),
                    required: p["required"] == true,
                    hints: p["metadata"]["extern.cli"].clone(),
                    integer_prefix: None,
                    lumen_type: None,
                });
            }
            let index = c.ops.len();
            c.ops.push(Op {
                published: true,
                asbuilt: false,
                standard: false,
                stdlib_query: false,
                path: format!("installed/{address}"),
                address: address.into(),
                params,
                about: body["about"].as_str().unwrap_or_default().into(),
                hints: hints.clone(),
            });
            if let Some(mode) = hints.get("modeOf") {
                let (Some(pkg), Some(of), Some(flag)) =
                    (package, mode["of"].as_str(), mode["flag"].as_str())
                else {
                    continue;
                };
                if hints.get("name").is_some()
                    || hints.get("aliases").is_some()
                    || meta.get("bdp.cli.paths").is_some()
                    || flag.is_empty()
                    || flag.starts_with('-')
                    || !flag.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                    || check_client_flag(address, flag).is_err()
                {
                    continue;
                }
                let Some(binding) = pkg["body"]["name"].as_str() else {
                    continue;
                };
                let host = of
                    .strip_prefix(binding)
                    .and_then(|p| p.strip_prefix('/'))
                    .unwrap_or(of);
                pending
                    .entry((binding, host, flag))
                    .and_modify(|slot| *slot = None)
                    .or_insert(Some(index));
                continue;
            }
            let inferred;
            let paths = match meta.get("bdp.cli.paths") {
                Some(Value::Array(paths)) => paths,
                Some(_) => continue,
                None => {
                    let Some(paths) = package.and_then(|pkg| infer(pkg, body, hints)) else {
                        continue;
                    };
                    inferred = paths;
                    &inferred
                }
            };
            let mut valid = Vec::new();
            for placement in paths {
                let Ok(words) = serde_json::from_value::<Vec<String>>(placement["words"].clone())
                else {
                    continue 'operation;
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
                    continue 'operation;
                }
                valid.push(words);
            }
            if let (Some(pkg), Some(member)) = (package, body["memberName"].as_str()) {
                if let Some(binding) = pkg["body"]["name"].as_str() {
                    hosts.insert((binding, member), index);
                }
            }
            for words in valid {
                if reserved(&words[0]) {
                    continue;
                }
                if c.commands.insert(words.clone(), index).is_some() {
                    conflicts.insert(words.clone());
                }
                if hints["hidden"] == true {
                    c.unlisted.push(words);
                }
            }
        }
        for path in conflicts {
            c.commands.remove(&path);
        }
        for ((binding, member, flag), mode) in pending {
            let (Some(mode), Some(&host)) = (mode, hosts.get(&(binding, member))) else {
                continue;
            };
            if c.spec(host)
                .is_ok_and(|spec| !spec.flags.contains_key(flag))
            {
                c.modes
                    .entry(c.ops[host].path.clone())
                    .or_default()
                    .push((flag.into(), mode));
            }
        }
        Ok(c)
    }

    pub fn published_help(&self, topic: &[String]) -> Result<String, Refusal> {
        let mut sections = vec![];
        if self.commands.contains_key(topic) {
            sections = self.operation_help(topic, "bdp")?;
        }
        let mut children = BTreeMap::new();
        for (path, &idx) in &self.commands {
            if path.len() > topic.len() && path.starts_with(topic) && !self.unlisted.contains(path)
            {
                let label = children
                    .entry(path[topic.len()].clone())
                    .or_insert_with(|| "Installed subcommands".to_owned());
                if path.len() == topic.len() + 1 {
                    let text = self.summary(&self.ops[idx].path);
                    *label = if text.is_empty() {
                        "Installed operation"
                    } else {
                        text
                    }
                    .to_owned();
                }
            }
        }
        if !children.is_empty() {
            if sections.is_empty() && !topic.is_empty() {
                sections.push(format!("Usage: bdp {} <command>", topic.join(" ")))
            }
            help_rows(
                &mut sections,
                "Installed commands",
                children.into_iter().collect(),
            );
        }
        if sections.is_empty() && !topic.is_empty() {
            return refuse("unknown installed command");
        }
        Ok(sections.join("\n\n"))
    }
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

#[test]
fn published_paths_are_authoritative_and_collisions_are_local() {
    let op = |id: &str, word: &str| {
        json!({"id":{"id":id},"metadata":{"bdp.cli.paths":[
        {"words":[word,"inner","read"],"outside":false},{"words":["same"],"outside":true},
        {"words":["connect"],"outside":true}]},
        "body":{"memberName":"notTheAddress","signature":{"parameters":[{"name":"aKey","required":true,"type":{"kind":"scalar","of":"string"}}]}}})
    };
    let a = op("actions/a", "one");
    let b = op("actions/b", "two");
    let mut unplaced = op("sys/packages/fake/read", "fake");
    unplaced["metadata"] = json!({});
    let mut malformed = op("actions/broken", "broken");
    malformed["metadata"]["bdp.cli.paths"][1]["outside"] = json!(0);
    for rows in [
        [&a, &b, &unplaced, &malformed],
        [&malformed, &b, &a, &unplaced],
    ] {
        let c = Catalog::published(rows.into_iter().map(|r| (r, None)), |word| {
            word == "connect"
        })
        .unwrap();
        let help = c.published_help(&[]).unwrap();
        assert!(help.contains("one") && help.contains("two") && !help.contains("inner"));
        assert!(help.contains("Installed subcommands"));
        for name in ["broken", "same", "connect", "fake", "not-the-address"] {
            assert!(!help.contains(name));
            assert!(c.parse(&[name.into(), "--a-key=x".into()]).is_err())
        }
        let conflict = op("actions/a", "third");
        let limited =
            Catalog::published([&a, &b, &conflict].into_iter().map(|r| (r, None)), |_| {
                false
            })
            .unwrap();
        let text = limited.published_help(&[]).unwrap();
        assert!(text.contains("two") && !text.contains("one") && !text.contains("third"));
        let call = c
            .parse(&["one", "inner", "read", "--a-key=x"].map(String::from))
            .unwrap();
        assert_eq!(call.address, "actions/a");
        assert_eq!(call.arguments["aKey"], "x");
    }
}

#[test]
fn inferred_paths_use_binding_and_modes_not_id_segments() {
    let mut pkg =
        json!({"body":{"name":"renamed"},"metadata":{"extern.cli":{"mount":"/field/work"}}});
    let op = |id: &str, member: &str, hints: Value| json!({"id":{"id":id},"body":{"memberName":member,"signature":{"parameters":[]}},"metadata":{"extern.cli":hints}});
    let host = op(
        "opaque/42",
        "notes/audit/asOf",
        json!({"aliases":["x/y","/global"]}),
    );
    let mode = op(
        "other",
        "batch",
        json!({"modeOf":{"of":"notes/audit/asOf","flag":"all"}}),
    );
    let hidden = op("private", "quiet", json!({"hidden":true,"name":"get size"}));
    let build = |pkg: &Value| {
        Catalog::published(
            [&host, &mode, &hidden].into_iter().map(|r| (r, Some(pkg))),
            |_| false,
        )
        .unwrap()
    };
    let c = build(&pkg);
    for path in ["field work notes audit as-of", "field work x y", "global"] {
        let mut words: Vec<_> = path.split(' ').map(String::from).collect();
        assert_eq!(c.parse(&words).unwrap().address, "opaque/42");
        words.push("--all".into());
        assert_eq!(c.parse(&words).unwrap().address, "other");
    }
    let help = c.published_help(&["field".into(), "work".into()]).unwrap();
    assert!(!help.contains("get") && !help.contains("batch"));
    assert_eq!(
        c.parse(&["field", "work", "get", "size"].map(String::from))
            .unwrap()
            .address,
        "private"
    );
    pkg["metadata"]["extern.cli"]["mount"] = json!("relative");
    assert!(build(&pkg).commands.is_empty());
    pkg["metadata"]["extern.cli"]["mount"] = json!("/");
    assert_eq!(
        build(&pkg)
            .parse(&["notes", "audit", "as-of"].map(String::from))
            .unwrap()
            .address,
        "opaque/42"
    );
    pkg["metadata"] = json!({});
    assert!(build(&pkg).published_help(&[]).unwrap().contains("renamed"));
    let mut invalid = host.clone();
    invalid["metadata"]["bdp.cli.paths"] = Value::Null;
    assert!(
        Catalog::published([(&invalid, Some(&pkg))].into_iter(), |_| false)
            .unwrap()
            .commands
            .is_empty()
    );
}

#[test]
fn inferred_acronyms_keep_uppercase_runs_together() {
    let paths = infer(
        &json!({"body":{"name":"sample"}}),
        &json!({"memberName":"notes/readURL2Now"}),
        &Value::Null,
    )
    .unwrap();
    assert_eq!(
        paths[0]["words"],
        json!(["sample", "notes", "read-url2-now"])
    );
}

pub(super) fn argument(p: &Param, raw: &str, flag: &str) -> Result<Value, Refusal> {
    let text = raw.trim_start();
    if p.ty["kind"] == "ref" && !text.starts_with('{') {
        return reference(raw);
    }
    if is_array(&p.ty) && p.ty["element"]["kind"] == "ref" && !text.starts_with('[') {
        return csv_record(raw, false)
            .map_err(Refusal)?
            .iter()
            .map(|v| reference(v))
            .collect::<Result<Vec<_>, _>>()
            .map(Value::Array);
    }
    let typed = match p.ty["kind"].as_str() {
        Some("ref") => text.starts_with('{'),
        Some("array" | "set") => text.starts_with('['),
        Some("union") => serde_json::from_str::<Value>(raw).is_ok(),
        Some("record" | "any") => true,
        _ => false,
    };
    if typed {
        serde_json::from_str::<&serde_json::value::RawValue>(raw)
            .map_err(|_| Refusal(format!("{flag}: expected one JSON value")))?;
        let request = format!(r#"{{"arguments":{{"value":{raw}}}}}"#);
        let mut doc = bdp_protocol::rc811::request::decode(request.as_bytes())
            .map_err(|_| Refusal(format!("{flag}: invalid JSON value")))?;
        if doc["arguments"].as_object().is_none_or(|a| a.len() != 1) {
            return refuse("expected one JSON value");
        }
        return Ok(doc["arguments"]["value"].take());
    }
    p.convert(raw, flag)
}

#[test]
fn record_occupies_one_argument_only() {
    let row = json!({"id":{"id":"a"},"metadata":{"bdp.cli.paths":[{"words":["test"],"outside":true}]},
        "body":{"signature":{"parameters":[{"name":"value","type":{"kind":"record","open":true,"properties":[]},"required":true}]}}});
    let c = Catalog::published([(&row, None)].into_iter(), |_| false).unwrap();
    let parse = |s: &str| c.parse(&["test".into(), format!("--value={s}")]);
    assert!(parse("{}").is_ok());
    assert!(parse(r#"{}},"metadata":{"#).is_err());
    assert!(parse(r#"{"a":1,"a":2}"#).is_err());
}

pub(super) fn reference(raw: &str) -> Result<Value, Refusal> {
    let (id, pin) = raw
        .split_once('@')
        .map_or((raw, None), |(id, r)| (id, Some(r)));
    if !id.split('/').all(bdp_protocol::route::rc8::name_segment) || pin == Some("") {
        return refuse("expected a local ID or ID@revision");
    }
    let mut result = json!({"id":id});
    if let Some(rev) = pin {
        result["rev"] = json!(rev)
    }
    Ok(result)
}

#[test]
fn pins_on_single_and_repeated_references() {
    let row = json!({"id":{"id":"a"},"metadata":{"bdp.cli.paths":[{"words":["test"],"outside":true}]},
        "body":{"signature":{"parameters":[{"name":"value","type":{"kind":"ref"},"required":true},{"name":"items","type":{"kind":"array","element":{"kind":"ref"}},"required":true}]}}});
    let c = Catalog::published([(&row, None)].into_iter(), |_| false).unwrap();
    let call = c
        .parse(
            &[
                "test",
                "--value",
                "a+ b/%@r+1",
                "--items",
                "a@1,b",
                "--items",
                "a@1",
            ]
            .map(String::from),
        )
        .unwrap();
    assert_eq!(
        Value::Object(call.arguments),
        json!({"value":{"id":"a+ b/%","rev":"r+1"},"items":[{"id":"a","rev":"1"},{"id":"b"},{"id":"a","rev":"1"}]})
    );
    assert!(reference("a@").is_err());
    let parse = |raw: &str| c.parse(&["test", "--value", "one", "--items", raw].map(String::from));
    for raw in ["a@r ", r#""a@r ""#] {
        assert_eq!(
            parse(raw).unwrap().arguments["items"],
            json!([{"id":"a","rev":"r "}])
        );
    }
    assert!(parse("a@1,,b").is_err());
}
