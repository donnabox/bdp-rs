//! Preserve interleaved filter order. Only the visible declaration can type
//! a property flag. Never infer its type from the contents of a result row.
use super::{Refusal, Result, edits, filter};
use bdp_protocol::rc811::operator::Selected;
use serde_json::{Value, json};
use std::collections::BTreeMap;

fn invalid() -> Refusal {
    Refusal("expected one unambiguous List filter and value".into())
}

type Flags = BTreeMap<String, Option<(String, String, String)>>;

fn flags(rows: &[Value], name: &str, authority: Option<&str>) -> Result<Flags> {
    let candidates = rows
        .iter()
        .filter(|r| authority.is_none_or(|a| r["body"]["packageAuthority"] == a))
        .collect::<Vec<_>>();
    let exact = rows
        .iter()
        .filter(|r| r["id"]["id"] == name)
        .collect::<Vec<_>>();
    let target = match exact.as_slice() {
        [r] if authority.is_none_or(|a| r["body"]["packageAuthority"] == a) => *r,
        [] => {
            let suffix = format!("/{name}");
            let matching = candidates
                .iter()
                .filter(|r| {
                    r["body"]["memberName"]
                        .as_str()
                        .is_some_and(|m| m == name || m.ends_with(&suffix))
                })
                .collect::<Vec<_>>();
            let [r] = matching.as_slice() else {
                return Err(invalid().into());
            };
            **r
        }
        _ => return Err(invalid().into()),
    };
    let mut declarations = vec![target];
    for parent in target["body"]["supertypes"]
        .as_array()
        .into_iter()
        .flatten()
    {
        let mut parents = rows.iter().filter(|r| {
            r["body"]["packageAuthority"] == parent["authority"]
                && r["body"]["memberName"] == parent["memberName"]
        });
        declarations.push(parents.next().ok_or_else(invalid)?);
        if parents.next().is_some() {
            return Err(invalid().into());
        }
    }
    let mut out = Flags::new();
    for row in declarations {
        for p in row["body"]["bodySchema"]["properties"]
            .as_array()
            .into_iter()
            .flatten()
        {
            if p["type"]["kind"] != "scalar" {
                continue;
            }
            let field = p["name"].as_str().ok_or_else(invalid)?;
            let ty = p["type"]["of"].as_str().ok_or_else(invalid)?;
            let mut register = |key: String, op: &str| {
                let item = (field.into(), op.to_owned(), ty.into());
                let slot = out.entry(key).or_insert_with(|| Some(item.clone()));
                if slot.as_ref() != Some(&item) {
                    *slot = None;
                }
            };
            register(bdp_cli::project::dashed(field), "eq");
            for hint in p["metadata"]["extern.cli"]["filters"]
                .as_array()
                .into_iter()
                .flatten()
            {
                if hint["arm"] == "compare" {
                    register(
                        hint["flag"].as_str().ok_or_else(invalid)?.into(),
                        hint["op"].as_str().ok_or_else(invalid)?,
                    );
                }
            }
        }
    }
    Ok(out)
}

pub(super) async fn parse(words: &[String], route: &Selected) -> Result<(Vec<String>, Vec<Value>)> {
    if words[0] != "list" {
        return Ok((words.to_vec(), vec![]));
    }
    let cmd = super::syntax();
    let list = cmd.find_subcommand("list").unwrap();
    let mut kept = vec![words[0].clone()];
    let mut pending = vec![];
    let (mut name, mut authority) = (None, None);
    let mut args = words[1..].iter();
    let mut properties = false;
    while let Some(word) = args.next() {
        if word == "--" {
            kept.push(word.clone());
            kept.extend(args.cloned());
            break;
        }
        let Some(raw) = word.strip_prefix("--") else {
            kept.push(word.clone());
            continue;
        };
        let (key, inline) = raw
            .split_once('=')
            .map_or((raw, None), |(k, v)| (k, Some(v)));
        let property = !matches!(key, "type" | "exact-type" | "authority" | "where");
        if property && crate::hints::reserved(list, key) {
            kept.push(word.clone());
            continue;
        }
        let value = inline
            .or_else(|| {
                args.next()
                    .map(String::as_str)
                    .filter(|v| !v.starts_with("--"))
            })
            .ok_or_else(invalid)?;
        match key {
            "type" | "exact-type" if value.trim().is_empty() || name.replace(value).is_some() => {
                return Err(invalid().into());
            }
            "authority" => {
                if value.is_empty() || authority.replace(value).is_some() {
                    return Err(invalid().into());
                }
                continue;
            }
            _ => {}
        }
        properties |= property;
        pending.push((key, value));
    }
    if name.is_none() && authority.is_some() {
        return Err(invalid().into());
    }
    let available = if properties {
        let (rows, source) = route.property_types(name).await.map_err(Refusal)?;
        flags(&rows, &source, authority)?
    } else {
        Flags::new()
    };
    let mut tests = vec![];
    for (key, raw) in pending {
        match key {
            "where" => tests.extend(filter::parse(&[raw.into()])?),
            "type" | "exact-type" => {
                let mut operand = json!({"type":raw});
                if let Some(a) = authority {
                    operand["authority"] = json!(a)
                }
                tests.push(json!({"kind":"is-type","type":operand,"match":if key=="type"{"is-a"}else{"exact"}}));
            }
            _ => {
                let (field, op, ty) = available
                    .get(key)
                    .and_then(Option::as_ref)
                    .ok_or_else(|| Refusal(format!("unknown or ambiguous option --{key}")))?;
                let value = if ty == "string" {
                    json!(raw)
                } else {
                    edits::parse(raw)?
                };
                if !match ty.as_str() {
                    "bool" => value.is_boolean(),
                    "string" => true,
                    "number" => value.is_number(),
                    "integer" => {
                        value.is_number()
                            && bdp_primitives::decimal(raw).is_some_and(|(_, _, p)| p >= 0)
                    }
                    _ => false,
                } {
                    return Err(invalid().into());
                }
                tests.push(json!({"kind":"compare","field":["body",field],"op":op,"value":value}));
            }
        }
    }
    Ok((kept, tests))
}

#[test]
fn declared_filters_require_one_visible_match() {
    let base = json!({"id":{"id":"base"},"body":{"packageAuthority":"u","memberName":"Base","bodySchema":{"properties":[{"name":"enabled","type":{"kind":"scalar","of":"bool"}}]}}});
    let row = json!({"id":{"id":"opaque"},"body":{"packageAuthority":"u","memberName":"review/Note","supertypes":[{"authority":"u","memberName":"Base"}],"bodySchema":{"properties":[{"name":"team-id","type":{"kind":"scalar","of":"number"}},{"name":"teamId","type":{"kind":"scalar","of":"string"}}]}}});
    let mut other = row.clone();
    other["body"]["packageAuthority"] = json!("v");
    other["id"]["id"] = json!("second");
    let rows = [base, row, other];
    assert!(flags(&rows, "Note", None).is_err());
    let allowed = flags(&rows, "Note", Some("u")).unwrap();
    assert_eq!(allowed["enabled"].as_ref().unwrap().2, "bool");
    assert!(allowed["team-id"].is_none());
    assert_eq!(flags(&rows, "opaque", None).unwrap(), allowed);
    assert!(flags(&rows, "ote", None).is_err());
}

#[test]
fn exact_identity_is_not_reinterpreted_as_another_authoritys_member() {
    let rows = [
        json!({"id":{"id":"opaque"},"body":{"memberName":"Note","packageAuthority":"a"}}),
        json!({"id":{"id":"other"},"body":{"memberName":"opaque","packageAuthority":"b"}}),
    ];
    assert!(flags(&rows, "opaque", Some("b")).is_err());
}
