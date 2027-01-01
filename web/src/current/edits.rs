//! Core edits address body and metadata separately. Preserve absent inputs.
use super::{Guard, Refusal, Result};
use serde_json::{Value, json};

#[derive(clap::Args, Default)]
pub(super) struct Initial {
    /// Type ID, package path or unique suffix, e.g. issue or demo/issue. Add --help to see property flags.
    #[arg(long = "type")]
    name: Option<String>,
    #[arg(long)]
    authority: Option<String>,
    #[arg(long)]
    properties: Option<String>,
    #[arg(long)]
    metadata: Option<String>,
    #[arg(long = "set-property", value_name = "K=V")]
    properties_set: Vec<String>,
    #[arg(long = "set-metadata", value_name = "K=V")]
    metadata_set: Vec<String>,
}

#[derive(clap::Args)]
pub(super) struct Create {
    #[command(flatten)]
    initial: Initial,
    /// Complete JSON body instead of property initializers.
    #[arg(long, conflicts_with_all=["properties","properties_set"])]
    body: Option<String>,
    /// Request exactly this ID. Omit both ID options to delegate allocation.
    #[arg(long, conflicts_with="id_prefix", value_parser=clap::builder::NonEmptyStringValueParser::new())]
    id: Option<String>,
    /// Allocate with this literal prefix, including any trailing slash.
    #[arg(long, value_parser=clap::builder::NonEmptyStringValueParser::new())]
    id_prefix: Option<String>,
}

#[derive(clap::Args)]
pub(super) struct Update {
    #[command(flatten)]
    guard: Guard,
    #[command(flatten)]
    initial: Initial,
    #[arg(long = "unset-property")]
    properties_remove: Vec<String>,
    #[arg(long = "unset-metadata")]
    metadata_remove: Vec<String>,
    #[arg(long)]
    replace_properties: Option<String>,
    #[arg(long)]
    replace_metadata: Option<String>,
    /// JSON Patch relative to the body document.
    #[arg(long)]
    patch_properties: Option<String>,
    /// JSON Patch relative to the metadata document.
    #[arg(long)]
    patch_metadata: Option<String>,
    #[arg(long,num_args=0..=1,require_equals=true,default_missing_value="true")]
    upsert: Option<bool>,
    #[arg(long,num_args=0..=1,require_equals=true,default_missing_value="true")]
    if_absent: Option<bool>,
}

// Check duplicate names and numeric fidelity before constructing a Value.
// RawValue also prevents a fragment from supplying extra argument fields.
pub(super) fn parse(raw: &str) -> Result<Value> {
    let token = serde_json::from_str::<&serde_json::value::RawValue>(raw)
        .map_err(|_| Refusal("expected one JSON value".into()))?;
    let doc = format!(r#"{{"arguments":{{"value":{}}}}}"#, token.get());
    Ok(crate::request::decode(doc.as_bytes())
        .map_err(|_| Refusal("invalid, duplicate or inexact JSON".into()))?["arguments"]["value"]
        .take())
}

fn keyed(initial: Option<String>, sets: Vec<String>) -> Result<Option<Value>> {
    if initial.is_none() && sets.is_empty() {
        return Ok(None);
    }
    let mut fields = initial
        .as_deref()
        .map(parse)
        .transpose()?
        .unwrap_or_else(|| json!({}));
    let map = fields
        .as_object_mut()
        .ok_or_else(|| Refusal("expected an object".into()))?;
    for entry in sets {
        let (k, v) = entry
            .split_once('=')
            .filter(|(k, _)| !k.is_empty())
            .ok_or_else(|| Refusal("expected K=V".into()))?;
        let value = if serde_json::from_str::<&serde_json::value::RawValue>(v).is_ok() {
            parse(v)?
        } else {
            Value::from(v)
        };
        if map.insert(k.into(), value).is_some() {
            return Err(Refusal("duplicate edit key".into()).into());
        }
    }
    Ok(Some(fields))
}

fn edit(
    fields: Option<Value>,
    remove: Vec<String>,
    replace: Option<String>,
    patch: Option<String>,
) -> Result<Option<Value>> {
    if (fields.is_some() || !remove.is_empty()) as u8
        + replace.is_some() as u8
        + patch.is_some() as u8
        > 1
    {
        return Err(Refusal("conflicting document edits".into()).into());
    }
    if let Some(raw) = replace {
        return Ok(Some(json!({"kind":"replace","value":parse(&raw)?})));
    }
    if let Some(raw) = patch {
        let ops = parse(&raw)?;
        if !ops.is_array() {
            return Err(Refusal("expected a JSON Patch array".into()).into());
        }
        return Ok(Some(json!({"kind":"jsonpatch","operations":ops})));
    }
    if remove.is_empty() {
        return Ok(fields.map(|value| json!({"kind":"merge","value":value})));
    }
    let mut keys = std::collections::HashSet::new();
    let mut ops = vec![];
    if let Some(Value::Object(values)) = fields {
        for (key, value) in values {
            ops.push(json!({"op":"add","path":format!("/{}",crate::ptr_seg(&key)),"value":value}));
            keys.insert(key);
        }
    }
    for key in remove {
        let path = format!("/{}", crate::ptr_seg(&key));
        if !keys.insert(key) {
            return Err(Refusal("duplicate edit key".into()).into());
        }
        ops.push(json!({"op":"remove","path":path}));
    }
    Ok(Some(json!({"kind":"jsonpatch","operations":ops})))
}

impl Initial {
    fn bind(self, args: &mut Value) -> Result<(Option<Value>, Option<Value>)> {
        if let Some(name) = self.name {
            args["type"] = Value::from(name);
        }
        if let Some(authority) = self.authority {
            args["authority"] = Value::from(authority);
        }
        Ok((
            keyed(self.properties, self.properties_set)?,
            keyed(self.metadata, self.metadata_set)?,
        ))
    }
}

impl Create {
    pub(super) fn arguments(self) -> Result<String> {
        let mut args = json!({});
        let (fields, metadata) = self.initial.bind(&mut args)?;
        if let Some(body) = self.body.as_deref().map(parse).transpose()?.or(fields) {
            // This projection has no independently established non-bead
            // contract. Generic Create accepting any JSON is insufficient.
            if !body.is_object() {
                return Err(Refusal("expected a bead body object".into()).into());
            }
            args["body"] = body;
        }
        if let Some(metadata) = metadata {
            args["metadata"] = metadata;
        }
        if let Some(id) = self.id {
            args["requestedId"] = json!({"kind":"exact","value":id});
        } else if let Some(prefix) = self.id_prefix {
            args["requestedId"] = json!({"kind":"prefix","value":prefix});
        }
        Ok(args.to_string())
    }
}

impl Update {
    pub(super) fn arguments(self) -> Result<String> {
        let mut args = json!({});
        let (body, metadata) = self.initial.bind(&mut args)?;
        if let Some(v) = edit(
            body,
            self.properties_remove,
            self.replace_properties,
            self.patch_properties,
        )? {
            args["body"] = v;
        }
        if let Some(v) = edit(
            metadata,
            self.metadata_remove,
            self.replace_metadata,
            self.patch_metadata,
        )? {
            args["metadata"] = v;
        }
        if let Some(v) = self.upsert {
            args["upsert"] = v.into();
        }
        if let Some(v) = self.if_absent {
            args["ifAbsent"] = v.into();
        }
        let mut fields = self.guard.fields()?;
        for (key, value) in args.as_object().unwrap() {
            fields.push(format!(r#""{key}":{value}"#));
        }
        Ok(format!("{{{}}}", fields.join(",")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::current::Command;
    use clap::Parser;

    fn arguments(argv: &[&str]) -> Result<Value> {
        let command = Command::try_parse_from(std::iter::once("bdp").chain(argv.iter().copied()))?;
        let raw = match command {
            Command::Create(input) => input.arguments()?,
            Command::Update(input) => input.arguments()?,
            _ => unreachable!(),
        };
        Ok(serde_json::from_str(&raw)?)
    }

    #[test]
    fn create_identity() {
        for (flag, kind) in [("--id", "exact"), ("--id-prefix", "prefix")] {
            assert_eq!(
                arguments(&["create", flag, "notes/"]).unwrap(),
                json!({"requestedId":{"kind":kind,"value":"notes/"}})
            );
            for tail in [vec![], vec![""], vec!["a", flag, "b"]] {
                let mut a = vec!["create", flag];
                a.extend(tail);
                assert!(arguments(&a).is_err());
            }
        }
        assert!(arguments(&["create", "--id", "a", "--id-prefix", "x"]).is_err());
        assert!(arguments(&["create", "--requested-id", "{}"]).is_err());
    }

    #[test]
    fn create_preserves_whole_values_and_omission() {
        for raw in ["null", "[]", "false", "0", r#""text""#] {
            assert!(arguments(&["create", "--type", "Card", "--body", raw]).is_err());
        }
        let expected =
            json!({"type":"Card","authority":"urn:cards","body":{"nested":[null,false,0]}});
        for flag in ["--properties", "--body"] {
            assert_eq!(
                arguments(&[
                    "create",
                    "--type",
                    "Card",
                    "--authority",
                    "urn:cards",
                    flag,
                    r#"{"nested":[null,false,0]}"#
                ])
                .unwrap(),
                expected
            );
        }
        assert_eq!(
            arguments(&["create", "--type", "Card"]).unwrap(),
            json!({"type":"Card"})
        );
        assert_eq!(
            arguments(&[
                "create",
                "--properties",
                "{}",
                "--set-property",
                "a=0",
                "--set-metadata",
                "a=false"
            ])
            .unwrap(),
            json!({"body":{"a":0},"metadata":{"a":false}})
        );
    }

    #[test]
    fn check_raw_numbers_before_building_edit_values() {
        for n in ["1000000000000000.3", "-10000000000000003e-1", "0.1"] {
            let body = format!(r#"{{"a":[{n}]}}"#);
            let field = format!("a={n}");
            let create = arguments(&["create", "--type", "Card", "--body", &body]);
            let update = arguments(&["update", "a", "--set-metadata", &field]);
            assert_eq!(create.is_ok(), n == "0.1");
            assert_eq!(update.is_ok(), n == "0.1");
        }
    }

    #[test]
    fn compose_each_document_independently() {
        let result = arguments(&[
            "update",
            "--target",
            "a",
            "--if-revision",
            "p",
            "--properties",
            r#"{"b":null}"#,
            "--set-property",
            "x=hello",
            "--unset-metadata",
            "a/b~",
            "--set-metadata",
            "x=0",
        ])
        .unwrap();
        assert_eq!(
            result,
            json!({"target":{"id":"a"},"ifRevision":"p","body":{"kind":"merge","value":{"x":"hello","b":null}},"metadata":{"kind":"jsonpatch","operations":[{"op":"add","path":"/x","value":0},{"op":"remove","path":"/a~1b~0"}]}})
        );
        let ops = r#"[{"op":"move","from":"/a","path":"/b"}]"#;
        let result = arguments(&[
            "update",
            "a",
            "--patch-properties",
            ops,
            "--replace-metadata",
            "{}",
        ])
        .unwrap();
        assert_eq!(result["body"]["operations"], parse(ops).unwrap());
        assert_eq!(result["metadata"], json!({"kind":"replace","value":{}}));
    }

    #[test]
    fn refuse_overlapping_or_ambiguous_edits() {
        for argv in [
            &["create", "--body", "{}", "--properties", "{}"][..],
            &["create", "--properties", "{}", "--body", "{}"],
            &["create", "--set-property", "a=1", "--body", "{}"],
            &["create", "--unset-property", "x"],
            &["create", "--metadata", r#"{"a":{"k":1,"\u006b":2}}"#],
            &[
                "create",
                "--set-property",
                "a=1",
                "--properties",
                r#"{"a":1}"#,
            ],
            &[
                "update",
                "a",
                "--patch-properties",
                "[]",
                "--unset-property",
                "a",
            ],
            &[
                "update",
                "a",
                "--set-metadata",
                "a=1",
                "--unset-metadata",
                "a",
            ],
            &[
                "update",
                "a",
                "--unset-property",
                "x",
                "--unset-property",
                "x",
            ],
            &[
                "update",
                "a",
                "--replace-metadata",
                "{}",
                "--metadata",
                "{}",
            ],
            &["update", "a@p", "--properties", "{}"],
        ] {
            assert!(arguments(argv).is_err(), "{argv:?}");
        }
    }
}
