//! Request flags are scoped to one anonymous command. Never register them
//! globally, or reinterpret connection, server or local administration options.
use super::{Cli, current, discovery, resolve_target, run};
use anyhow::Result;
use bdp_cli::project::Refusal;
use bdp_protocol::rc811::{Discovery, with_command_discovery};
use clap::CommandFactory;
use serde_json::{Value, value::RawValue};
use std::{
    collections::{BTreeMap, HashSet},
    ffi::OsString,
};

fn syntax(name: &str) -> Option<clap::Command> {
    let cmd = match name {
        "scope" | "types" | "operations" | "call" => Cli::command(),
        "changes" | "revisions" => current::history::syntax(),
        "create" | "update" | "delete" | "show" | "list" | "export" | "import" => current::syntax(),
        _ => return None,
    };
    cmd.find_subcommand(name).cloned()
}

fn bare(name: &str) -> bool {
    name.starts_with(|c: char| c.is_ascii_lowercase())
        && name
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
}

pub(crate) fn reserved(cmd: &clap::Command, name: &str) -> bool {
    matches!(
        name,
        "help" | "version" | "output-mode" | "rc811" | "actor" | "actor-id" | "provenance" | "principal" | "select" | "requested-id" | "id-root"
    ) || Cli::command()
        .get_arguments()
        .chain(cmd.get_arguments())
        .any(|a| {
            a.get_long() == Some(name) || a.get_all_aliases().is_some_and(|v| v.contains(&name))
        })
}

type Bag = BTreeMap<String, Box<RawValue>>;
struct Scan<'a> {
    flags: Vec<(usize, &'a str, Option<&'a str>)>,
    first: usize,
    scope: Option<String>,
    store: Option<String>,
    explicit: Option<(usize, usize)>,
    help: bool,
}

// Find only plausible application invocations. Resolve value arity and the
// actual command again after reading declarations, before removing ANY flag.
fn scan(args: &[OsString]) -> Option<Scan<'_>> {
    scan_command(args, None)
}

fn scan_command<'a>(
    args: &'a [OsString],
    declared: Option<&BTreeMap<&str, &Value>>,
) -> Option<Scan<'a>> {
    let mut package = false;
    let mut scan = Scan {
        flags: vec![],
        first: 0,
        scope: None,
        store: None,
        explicit: None,
        help: false,
    };
    let mut it = args.iter().enumerate().skip(1);
    let mut maybe_value = false;

    while let Some((i, word)) = it.next() {
        let s = word.to_str()?;
        if s == "--" {
            break;
        }
        if matches!(s, "--help" | "-h") {
            scan.help = true;
            continue;
        }
        if let Some(opt) = s.strip_prefix("--") {
            let (key, v) = opt
                .split_once('=')
                .map_or((opt, None), |(k, v)| (k, Some(v)));
            if matches!(
                key,
                "scope" | "store" | "actor" | "actor-id" | "provenance" | "principal" | "output-format" | "request-metadata"
            ) {
                let value = match v {
                    Some(x) => x,
                    None => it.next()?.1.to_str().filter(|x| !x.starts_with('-'))?,
                };
                match key {
                    "scope" => {
                        scan.scope = Some(value.into());
                    }
                    "store" => {
                        scan.store = Some(value.into());
                    }
                    "request-metadata" => {
                        scan.explicit = Some((i, i + if v.is_some() { 1 } else { 2 }))
                    }
                    _ => {}
                }
                maybe_value = false;
            } else {
                scan.flags.push((i, key, v));
                if scan.first == 0 && v.is_none() {
                    // The first pass can only identify a possible command.
                    // Resolve leading values by declared arity on the second.
                    if let Some(hints) = declared {
                        let d = hints.get(key)?;
                        if !scalar(&d["type"], "bool") {
                            it.next()?.1.to_str().filter(|s| !s.starts_with("--"))?;
                        }
                    } else {
                        maybe_value = true;
                    }
                } else {
                    maybe_value = false;
                }
            }
        } else if scan.first == 0 {
            if s == "core" && !package {
                package = !maybe_value;
                maybe_value = false;
                continue;
            }
            if syntax(s).is_some() && !(package && matches!(s, "call" | "scope")) {
                scan.first = i;
            } else if !maybe_value {
                return None;
            }
            maybe_value = false;
        }
    }
    if scan.first == 0 {
        return None;
    }
    let cmd = syntax(args[scan.first].to_str()?)?;
    scan.flags
        .retain(|(i, k, _)| (declared.is_none() && *i < scan.first) || !reserved(&cmd, k));
    (scan.help || !scan.flags.is_empty()).then_some(scan)
}

fn table(caps: &Value) -> BTreeMap<&str, &Value> {
    let mut hints = BTreeMap::new();
    let mut seen = HashSet::new();
    for d in caps["requestMetadata"].as_array().into_iter().flatten() {
        if let Some(key) = d["metadata"]["extern.cli"]["flag"]
            .as_str()
            .filter(|k| bare(k))
        {
            if seen.insert(key) {
                hints.insert(key, d);
            } else {
                hints.remove(key);
            }
        }
    }
    hints
}

fn scalar(t: &Value, kind: &str) -> bool {
    t["of"] == kind
        || t["options"]
            .as_array()
            .is_some_and(|a| a.iter().any(|x| x["of"] == kind))
}

fn bind(args: &[OsString], scan: &Scan<'_>, caps: &Value) -> Result<(Vec<OsString>, String)> {
    let mut hints = table(caps);
    let resolved = scan_command(args, Some(&hints))
        .ok_or_else(|| Refusal("expected an application command after service options".into()))?;
    if resolved.scope != scan.scope || resolved.store != scan.store {
        return Err(Refusal("ambiguous target".into()).into());
    }
    let scan = &resolved;
    let cmd = syntax(args[scan.first].to_str().unwrap()).unwrap();
    hints.retain(|k, _| !reserved(&cmd, k));
    let mut removed = HashSet::new();
    let mut bag = Bag::new();
    if let Some((i, end)) = scan.explicit {
        let text = args[i]
            .to_str()
            .unwrap()
            .split_once('=')
            .map(|(_, v)| v)
            .unwrap_or_else(|| args[i + 1].to_str().unwrap());
        bag = serde_json::from_str(text)?;
        removed.extend(i..end);
    }
    for &(i, key, inline) in &scan.flags {
        if cmd.get_name()=="list" && i>scan.first && !hints.contains_key(key){continue}
        let d = hints
            .get(key)
            .ok_or_else(|| Refusal(format!("unknown option --{key}")))?;
        // Removing a hint must not fill a preceding missing operation
        // value with the next positional operand.
        let prev = args[i - 1].to_string_lossy();
        if cmd.get_arguments().any(|a| {
            let long = prev.strip_prefix("--").is_some_and(|k| {
                a.get_long() == Some(k) || a.get_all_aliases().is_some_and(|v| v.contains(&k))
            });
            let short = a.get_short().is_some_and(|c| prev == format!("-{c}"));
            (long || short) && a.get_action().takes_values() && !a.is_require_equals_set()
        }) {
            return Err(Refusal(format!("missing value for {prev}")).into());
        }
        let ty = &d["type"];
        let boolean = scalar(ty, "bool");
        let text = match inline {
            Some(v) => v,
            None if boolean => "true",
            None => {
                let value = args
                    .get(i + 1)
                    .and_then(|x| x.to_str())
                    .filter(|s| !s.starts_with("--") && !matches!(*s, "-h" | "-V" | "-n"))
                    .ok_or_else(|| Refusal(format!("--{key} requires a value")))?;
                removed.insert(i + 1);
                value
            }
        };
        let name = d["name"].as_str().unwrap();
        let numeric = scalar(ty, "integer") || scalar(ty, "number");
        let raw = if numeric || boolean {
            text.to_owned()
        } else {
            serde_json::to_string(text)?
        };
        let raw = RawValue::from_string(raw).map_err(|_| Refusal(format!("invalid --{key}")))?;
        if bag.insert(name.to_owned(), raw).is_some() {
            return Err(Refusal(format!("duplicate request metadata {name}")).into());
        }
        removed.insert(i);
    }
    let mut out = vec![args[0].clone()];
    if !bag.is_empty() {
        out.push(format!("--request-metadata={}", serde_json::to_string(&bag)?).into());
    }
    out.extend(
        args.iter()
            .enumerate()
            .skip(1)
            .filter(|(i, _)| !removed.contains(i))
            .map(|(_, v)| v.clone()),
    );
    let mut help = String::new();
    if scan.help {
        for (key, d) in hints {
            let about = d["about"].as_str().unwrap_or("").escape_default();
            let default = d
                .get("default")
                .map(|v| format!(" [default: {}]", v.to_string().escape_default()))
                .unwrap_or_default();
            help.push_str(&format!(
                "  --{key}  {}\n",
                format!("{about}{default}").trim_start()
            ));
        }
    }
    Ok((out, help))
}

pub(super) async fn start(args: Vec<OsString>) -> Result<()> {
    let Some(scan) = scan(&args) else {
        return run(args).await;
    };
    let Some(base) = resolve_target(&scan.scope, &scan.store)?
        .as_deref()
        .and_then(discovery::remote_url)
    else {
        return run(args).await;
    };
    with_command_discovery(&base, |response| async {
        let answer = match response {
            Discovery::Legacy => return run(args.clone()).await,
            Discovery::InvalidMetadata(e) => return Err(Refusal(e).into()),
            Discovery::Answer(a) if a.status != 200 => return current::emit(a, false),
            Discovery::Answer(a) => a,
        };
        let pair: Value = serde_json::from_slice(&answer.bytes)?;
        let (raw, help) = bind(&args, &scan, &pair["capabilities"])?;
        run(raw).await?;
        if !help.is_empty() {
            super::write_bytes(help.as_bytes())?;
        }
        Ok(())
    })
    .await
    .map_err(anyhow::Error::msg)?
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn args(words: &[&str]) -> Vec<OsString> {
        std::iter::once("bdp")
            .chain(words.iter().copied())
            .map(OsString::from)
            .collect()
    }
    fn hint(name: &str, flag: &str) -> Value {
        json!({"name":name, "type":{"kind":"scalar","of":"string"},
              "metadata":{"extern.cli":{"flag":flag,"short":"x"}}})
    }
    #[test]
    fn eligible_long_names_only() {
        let caps = json!({"requestMetadata":[hint("a","requested-by"),hint("b","scope"),
            hint("c","output-format"),hint("d","limit"),hint("e","limit"),
            hint("f","_bad"),hint("g","badName"),hint("h","cursor"),
            hint("i","after"),hint("j","one-2"),hint("z","actor")],
            "replyMetadata":[hint("k","other")]});
        let words = args(&["core", "revisions", "--help"]);
        let (out, help) = bind(&words, &scan(&words).unwrap(), &caps).unwrap();
        assert_eq!(out, words);
        assert_eq!(
            help.split_whitespace().collect::<Vec<_>>(),
            ["--one-2", "--requested-by"]
        );
        assert!(!table(&caps).contains_key("limit"));
    }

    #[test]
    fn leading_string_can_name_a_command() {
        let caps = json!({"requestMetadata":[hint("a","requested-by")]});
        for word in [
            "show",
            "core",
            "list",
            "connect",
            "server",
            "operations",
            "scope",
        ] {
            let inline = format!("--requested-by={word}");
            let args_scope = args(&["--requested-by", word, "scope"]);
            let (result, _) = bind(&args_scope, &scan(&args_scope).unwrap(), &caps).unwrap();
            let expected = format!("--request-metadata={}", json!({"a":word}));
            assert_eq!(result, args(&[&expected, "scope"]));
            for words in [
                &["--requested-by", word, "list"][..],
                &[&inline, "list"],
                &["list", "--requested-by", word],
            ] {
                let raw = args(words);
                let (result, _) = bind(&raw, &scan(&raw).unwrap(), &caps).unwrap();
                let bag = format!("--request-metadata={}", json!({"a":word}));
                assert_eq!(result, args(&[&bag, "list"]));
            }
        }
    }

    #[test]
    fn never_rewrite_command_or_consume_operands() {
        let caps = json!({"requestMetadata":[hint("a","requested-by"),hint("b","limit"),
            hint("c","type"),hint("d","if-revision"),hint("e","scope")]});
        for words in [
            &["core", "connect", "--clear"][..],
            &["serve", "--bind", "127.0.0.1:0"],
            &["connect", "--requested-by=x"],
            &["core", "call", "--requested-by=x"],
            &["show", "--", "--requested-by=x"],
            &["list", "--limit", "1"],
            &["core", "create", "--type", "T"],
            &["delete", "a", "--if-revision=r"],
        ] {
            assert!(scan(&args(words)).is_none(), "{words:?}");
        }
        for words in [
            &["create", "--type", "--requested-by=x", "T"][..],
            &["--requested-by", "show", "core", "serve"],
            &["--requested-by", "scope"],
            &["--requested-by", "list", "connect"],
            &["scope", "--requested-by", "--scope", "http://localhost/"],
        ] {
            let raw = args(words);
            assert!(
                bind(&raw, &scan(&raw).unwrap(), &caps).is_err(),
                "{words:?}"
            );
        }
        let words = args(&[
            "--requested-by=--scope",
            "core",
            "list",
            "--limit",
            "1",
            "--",
            "--requested-by=x",
        ]);
        let (bound, _) = bind(&words, &scan(&words).unwrap(), &caps).unwrap();
        assert_eq!(
            bound,
            args(&[
                r#"--request-metadata={"a":"--scope"}"#,
                "core",
                "list",
                "--limit",
                "1",
                "--",
                "--requested-by=x"
            ])
        );
    }
}
