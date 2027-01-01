//! Typed commands, projected from reflection (bdp-cli §6, §6.1, §6.2; donnabox/bdp-rs#51).
//!
//! The client ships no package knowledge. It reads the member beads `stdlib/reflect` answers —
//! each operation's signature and `extern.cli` hints, each type's property hints — and renders
//! commands from them. [`Catalog::from_members`] builds the command table; [`Catalog::parse`]
//! turns one command line into the call it makes ([`Call`]) or the reason it is refused
//! ([`Refusal`]). Nothing is sent from here.
//!
//! Where the hints are read (bdp-cli §6.1):
//! * an operation's own hints (`name`, `aliases`, `hidden`, `modeOf`): the operation bead's
//!   `metadata.extern.cli`;
//! * a parameter's (`positional`, `flag`, `aliases`, `short`, `default`, `hidden`, `source`,
//!   `filters`): the parameter's own `metadata.extern.cli`;
//! * a property's (`filters` and the rest): the property's own `metadata.extern.cli`, in the
//!   BeadType's `bodySchema`.
//!
//! Values are typed by the parameter's BeadSchema: scalars, literal unions, arrays (comma lists,
//! and a repeated flag appends), refs. Core spelling comes from `metadata.lumen.type` or legacy
//! JSON Schema citations. The client accepts short forms for `FieldPath` (`status` is `["body","status"]`) and `SortKey`
//! (`priority:desc`). A `date-time` string takes `2026-12-24`, `+2d`, `today`; a `duration` takes
//! `30m` (`PT30M`). Those spellings are the client's, not the spec's: bdp-cli does not pin them yet.
//!
//! The `scope` parameter (type Core `Scope`) is never a flag: the connection supplies it.

use std::collections::{BTreeMap, HashMap};

use serde_json::{Map, Value, json};

/// The call a command line makes.
#[derive(Debug, Clone, PartialEq)]
pub struct Call {
    /// The operation's `memberName`, its path (`issue/dep/add`).
    pub path: String,
    /// Where it is called: the member bead's `id`.
    pub address: String,
    /// The arguments, by parameter name, as the `Request` will carry them.
    pub arguments: Map<String, Value>,
    /// Local output switches are consumed only when the operation leaves them free.
    pub json_output: bool,
    pub long_output: bool,
    /// Client-only expression over a successful Stdlib query response.
    pub eval: Option<String>,
    /// What the parse decided that a reader may want to know (a mode, an alias, a default).
    pub notes: Vec<String>,
}

/// Why a command line makes no call.
#[derive(Debug, Clone, PartialEq)]
pub struct Refusal(pub String);

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Refusal {}

fn refuse<T>(msg: impl Into<String>) -> Result<T, Refusal> {
    Err(Refusal(msg.into()))
}

/// The flags every command accepts (bdp-cli §2). They shape the request or the printing, not the
/// arguments, so the projection consumes them and leaves them to the client.
const UNIVERSAL: &[(&str, bool)] = &[
    ("remote", true),
    ("principal", true),
    ("select", true),
    ("include", true),
    ("omit", true),
    ("expand", true),
    ("output-mode", true),
    ("output-format", true),
    ("if-revision", true),
];

#[derive(Debug, Clone)]
struct Param {
    about: String,
    name: String,
    ty: Value,
    integer_prefix: Option<String>,
    required: bool,
    hints: Value,
    /// Core aliases that have a CLI spelling of their own.
    lumen_type: Option<String>,
    /// The record property this parameter sets: `metadata.bdp.property`, else its own name.
    property: String,
}

fn unprefix<'a>(raw: &'a str, ty: &Value, prefix: Option<&str>) -> &'a str {
    if ty["kind"] == "scalar" && ty["of"] == "integer" {
        if let Some(digits) = prefix.and_then(|p| raw.strip_prefix(p)) {
            if digits.bytes().all(|c| c.is_ascii_digit()) {
                return digits;
            }
        }
    }
    raw
}

// Inline JSON Schema can carry a string or string enum behind a local
// reference. Treat it like a string flag without guessing from its name.
fn inline_string(ty: &Value) -> bool {
    let schema = &ty["jsonSchema"];
    if ty["kind"] != "json-type" || schema["kind"] != "inline" {
        return false;
    }
    let Ok(root) = serde_json::from_str::<Value>(schema["text"].as_str().unwrap_or("")) else {
        return false;
    };
    let mut node = &root;
    for _ in 0..32 {
        if let Some(reference) = node["$ref"].as_str() {
            let Some(next) = reference
                .strip_prefix('#')
                .and_then(|path| root.pointer(path))
            else {
                return false;
            };
            node = next;
            continue;
        }
        return node["type"] == "string"
            || node["enum"]
                .as_array()
                .is_some_and(|v| !v.is_empty() && v.iter().all(Value::is_string))
            || node["anyOf"]
                .as_array()
                .is_some_and(|v| !v.is_empty() && v.iter().all(|a| a["const"].is_string()));
    }
    false
}

impl Param {
    fn bool_flag(&self) -> bool {
        is_bool(&self.ty)
            || (self.ty["kind"] == "json-type" && self.lumen_type.as_deref() == Some("bool"))
    }
    fn connection_scope(&self) -> bool {
        const CORE: &str =
            "https://github.com/gastownhall/bdp/specs/generated/schema/core.schema.json";
        let schema = &self.ty["jsonSchema"];
        self.lumen_type.as_deref() == Some("Scope")
            || self.inline_scope()
            || (self.ty["kind"] == "json-type"
                && matches!(
                    self.ty["id"].as_str(),
                    Some("/$defs/Scope" | "#/$defs/Scope")
                )
                && ((schema["kind"] == "url" && schema["url"] == CORE)
                    || (schema.is_null() && is_cited(&self.ty, "Scope"))))
    }

    fn inline_scope(&self) -> bool {
        // A native signature may inline Core Scope without a source type name.
        // Match all three alternatives, independent of order. A domain parameter
        // merely named "scope" or another URI union still belongs to the caller.
        if self.lumen_type.is_some() || self.name != "scope" || self.ty["kind"] != "union" {
            return false;
        }
        let Some(arms) = self.ty["options"].as_array() else {
            return false;
        };
        arms.len() == 3
            && arms
                .iter()
                .any(|a| a["kind"] == "literal" && a.get("value") == Some(&Value::Null))
            && arms
                .iter()
                .any(|a| a["kind"] == "literal" && a["value"] == "uri")
            && arms.iter().any(|a| {
                a["kind"] == "scalar" && a["of"] == "string" && a["constraints"]["format"] == "uri"
            })
    }

    fn convert(&self, raw: &str, flag: &str) -> Result<Value, Refusal> {
        let raw = unprefix(raw, &self.ty, self.integer_prefix.as_deref());
        match self.lumen_type.as_deref() {
            Some("ResourceRef") if !raw.trim_start().starts_with('{') && !raw.is_empty() => {
                Ok(json!({"id":raw}))
            }
            Some("PathString" | "Rev") if !raw.starts_with('"') => Ok(json!(raw)),
            Some("FieldPath") => Ok(field_path(raw)),
            Some("[ResourceRef]") if !raw.trim_start().starts_with('[') => {
                convert_list(raw, flag, |id| convert(&json!({"kind":"ref"}), id, flag))
            }
            Some("[FieldPath]") => convert_list(raw, flag, |s| Ok(field_path(s))),
            Some("[SortKey]") => convert_list(raw, flag, |s| sort_key(s, flag)),
            _ => convert(&self.ty, raw, flag),
        }
    }
}

#[derive(Debug, Clone)]
struct Op {
    published: bool,
    asbuilt: bool,
    standard: bool,
    stdlib_query: bool,
    about: String,
    path: String,
    address: String,
    params: Vec<Param>,
    hints: Value,
}

#[derive(Debug, Clone)]
struct Prop {
    name: String,
    ty: Value,
    integer_prefix: Option<String>,
    hints: Value,
}

/// The commands a scope's reflected members project to.
#[derive(Debug, Clone, Default)]
pub struct Catalog {
    ops: Vec<Op>,
    strict_flags: bool,
    /// A command's words, and the operation it runs.
    commands: BTreeMap<Vec<String>, usize>,
    /// The commands left out of help listings (`hidden`, and the aliases).
    unlisted: Vec<Vec<String>>,
    /// A mode's target path, and each `(flag, operation)` that rides on it.
    modes: HashMap<String, Vec<(String, usize)>>,
    /// A type's path, and its record properties.
    types: HashMap<String, Vec<Prop>>,
    type_hints: HashMap<String, Value>,
    /// A type's path, and its ancestors nearest first (BeadType `supertypes`).
    supertypes: HashMap<String, Vec<String>>,
    /// A type's path, and the operation it registers for each write verb (`metadata.bdp.create`).
    registrations: HashMap<String, BTreeMap<String, String>>,
    /// The scope's `defaultType`, or `$BDP_DEFAULT_TYPE` (bdp-cli §6.2): the type of a create that
    /// names none. A package never supplies one.
    default_type: Option<String>,
}

fn cli_of(metadata: Option<&Value>) -> Value {
    metadata
        .and_then(|m| m.pointer("/extern/cli"))
        .cloned()
        .unwrap_or(Value::Null)
}

/// Core's RelationshipType refines BeadType and carries the same body schema.
pub fn is_bead_type(kind: &str) -> bool {
    matches!(kind, "BeadType" | "beadtype" | "beadtype/relationship-type")
}

/// bdp-cli §6.2: a camelCase segment lowers to its dashed word (`addWaiter` → `add-waiter`).
pub fn dashed(segment: &str) -> String {
    let mut out = String::new();
    for (i, c) in segment.chars().enumerate() {
        if c.is_uppercase() && i > 0 {
            out.push('-');
        }
        out.extend(c.to_lowercase());
    }
    out
}

/// Core §2.1: a type path kebab-cases each segment of the declared name (`issue/Task` is
/// `issue/task`). Types are keyed, compared and sent in this form, whichever form `reflect` served
/// or a hint (`filters.from: "issue/Issue"`, a source reference) names.
pub fn type_path(name: &str) -> String {
    name.split('/').map(dashed).collect::<Vec<_>>().join("/")
}

/// bdp-cli §6.2: the command is the path without its package, each segment lowered.
pub fn derived_words(path: &str) -> Vec<String> {
    path.split('/')
        .skip(1)
        .filter(|s| !s.is_empty())
        .map(dashed)
        .collect()
}

fn is_cited(ty: &Value, name: &str) -> bool {
    ty["kind"] == "json-type"
        && ty["id"]
            .as_str()
            .is_some_and(|id| id == format!("#/$defs/{name}"))
}

fn is_bool(ty: &Value) -> bool {
    ty["kind"] == "scalar" && ty["of"] == "bool"
}

fn is_array(ty: &Value) -> bool {
    ty["kind"] == "array" || ty["kind"] == "set"
}

impl Catalog {
    /// Build the table from `reflect`'s answer: an array of whole member beads. Operation and
    /// BeadType members are read; any other member kind is skipped. Two operations claiming one
    /// command is the package's error (`cli-command-derived`), refused here as it would fail the
    /// package's build.
    pub fn from_members(members: &Value) -> Result<Self, Refusal> {
        let Some(list) = members.as_array() else {
            return refuse("reflect did not answer an array of members");
        };
        let mut c = Catalog::default();
        let mut roots = BTreeMap::new();
        let mut qualified_v0 = Vec::new();
        for m in list {
            let body = &m["body"];
            let Some(path) = body["memberName"].as_str() else {
                if m.get("memberName").is_some() {
                    return refuse(
                        "this service reflects bare member bodies. Typed commands need whole member beads with ids and CLI metadata. Use bdp core list for primitive inventory",
                    );
                }
                continue;
            };
            // A service may return a member relative to its package binding
            // (e.g. "gate/addWaiter") or the complete path. Keep the address
            // verbatim for calls and derive command words from a qualified path.
            let address = m["id"]["id"].as_str().unwrap_or(path);
            let path = address
                .trim_start_matches('/')
                .strip_prefix("sys/packages/")
                .filter(|installed| {
                    installed
                        .split_once('/')
                        .is_some_and(|(_, member)| member == path)
                })
                .unwrap_or(path);
            match m["type"].as_str() {
                Some("operation" | "package/Operation" | "Operation") => {
                    let params = body["signature"]["parameters"]
                        .as_array()
                        .map(|ps| {
                            ps.iter()
                                .filter_map(|p| {
                                    let name = p["name"].as_str()?.to_string();
                                    let property =
                                        p.pointer("/metadata/bdp/property").and_then(Value::as_str);
                                    Some(Param {
                                        about: p["about"].as_str().unwrap_or_default().to_owned(),
                                        property: property
                                            .map_or_else(|| name.clone(), str::to_string),
                                        name,
                                        ty: p["type"].clone(),
                                        integer_prefix: p
                                            .pointer("/metadata/bdp/integerPrefix")
                                            .and_then(Value::as_str)
                                            .map(str::to_owned),
                                        lumen_type: p
                                            .pointer("/metadata/lumen/type")
                                            .and_then(Value::as_str)
                                            .map(|s| s.split_whitespace().collect()),
                                        required: p["required"].as_bool().unwrap_or(false),
                                        hints: cli_of(p.get("metadata")),
                                    })
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    let address = address.to_owned();
                    let about = body["about"].as_str().unwrap_or_default().to_owned();
                    let mut hints = cli_of(m.get("metadata"));
                    if matches!(m["type"].as_str(), Some("package/Operation" | "Operation"))
                        && hints.get("mount").is_none()
                    {
                        if !hints.is_null() && !hints.is_object() {
                            return refuse(format!("{path}: expected object CLI metadata"));
                        }
                        if let Some((binding, _)) = address
                            .trim_start_matches('/')
                            .strip_prefix("sys/packages/")
                            .and_then(|s| s.split_once('/'))
                        {
                            hints["mount"] = Value::String(binding.to_owned());
                        }
                    }
                    // Package identity, not the installation name or a list of known verbs,
                    // determines which packages the client also mounts at the root.
                    let authority = &body["packageAuthority"];
                    let standard = authority["scope"] == "uri"
                        && matches!(
                            authority["id"].as_str(),
                            Some(
                                "https://pkg.gastownhall.dev/core"
                                    | "https://pkg.gastownhall.dev/stdlib"
                            )
                        );
                    #[cfg(bdp_lumen)]
                    let stdlib_query = crate::query::installed(body);
                    #[cfg(not(bdp_lumen))]
                    let stdlib_query = false;
                    let asbuilt = authority["scope"] == "uri"
                        && authority["id"]
                            == "https://github.com/gastownhall/beads/blob/main/internal/httpapi/spec/openapi.v0.yaml"
                        && address.starts_with("sys/packages/asbuilt/");
                    c.ops.push(Op {
                        published: false,
                        asbuilt,
                        standard,
                        stdlib_query,
                        about,
                        path: path.to_string(),
                        address,
                        params,
                        hints,
                    });
                }
                Some(kind) if is_bead_type(kind) => {
                    let props = body["bodySchema"]["properties"]
                        .as_array()
                        .map(|ps| {
                            ps.iter()
                                .filter_map(|p| {
                                    Some(Prop {
                                        name: p["name"].as_str()?.to_string(),
                                        ty: p["type"].clone(),
                                        integer_prefix: p
                                            .pointer("/metadata/bdp/integerPrefix")
                                            .and_then(Value::as_str)
                                            .map(str::to_owned),
                                        hints: cli_of(p.get("metadata")),
                                    })
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    let path = type_path(path);
                    c.types.insert(path.clone(), props);
                    c.type_hints.insert(path.clone(), cli_of(m.get("metadata")));
                    let sup = body["supertypes"].as_array().into_iter().flatten();
                    let sup = sup
                        .filter_map(|t| t.as_str().or_else(|| t["type"].as_str()))
                        .map(type_path);
                    let mut sup: Vec<String> = sup.collect();
                    // A service that resolves no chain answers `supertypes: []` and keeps the
                    // declared parent; ancestors() then follows `refines` type by type.
                    if sup.is_empty() {
                        sup.extend(
                            body["refines"]["type"]
                                .as_str()
                                .or(body["refines"].as_str())
                                .map(type_path),
                        );
                    }
                    c.supertypes.insert(path.clone(), sup);
                    if let Some(reg) = m.pointer("/metadata/bdp").and_then(Value::as_object) {
                        let reg = reg.iter().filter_map(|(verb, op)| {
                            Some((verb.clone(), op.as_str()?.to_string()))
                        });
                        c.registrations.insert(path, reg.collect());
                    }
                }
                _ => {}
            }
        }
        for (i, op) in c.ops.iter().enumerate() {
            if let Some(mode) = op.hints.get("modeOf") {
                let (Some(of), Some(flag)) = (mode["of"].as_str(), mode["flag"].as_str()) else {
                    return refuse(format!("{}: `modeOf` needs `of` and `flag`", op.path));
                };
                if op.hints.get("name").is_some() {
                    return refuse(format!(
                        "{}: a mode cannot also declare a command name",
                        op.path
                    ));
                }
                check_client_flag(&op.path, flag)?;
                let modes = c.modes.entry(of.to_string()).or_default();
                if let Some((_, other)) = modes.iter().find(|(f, _)| f == flag) {
                    return refuse(format!(
                        "--{flag} on {of} selects both {} and {}",
                        c.ops[*other].path, op.path
                    ));
                }
                modes.push((flag.to_string(), i));
                continue;
            }
            let mut words: Vec<String> = match op.hints["name"].as_str() {
                Some(n) => n.split_whitespace().map(str::to_string).collect(),
                None if !op.path.contains('/') => vec![dashed(&op.path)],
                None => derived_words(&op.path),
            };
            let root = (op.standard && op.hints["hidden"] != true && !words.is_empty())
                .then(|| words.clone());
            // Some catalogs propagate the package mount to each member.
            // Command aliases are already absolute and never inherit it.
            if let Some(mount) = op.hints["mount"].as_str() {
                words.splice(
                    0..0,
                    mount
                        .split('/')
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned),
                );
            }
            if let Some(root) = root.filter(|r| *r != words) {
                // Never pick between two installations by discovery order.
                roots
                    .entry(root)
                    .and_modify(|entry| *entry = None)
                    .or_insert(Some((i, words.clone())));
            }
            if words.is_empty() {
                continue; // A package's own root has no command.
            }
            if op.hints["hidden"] == true {
                c.unlisted.push(words.clone());
            }
            if op.asbuilt && op.hints.get("mount").is_none() && op.hints["hidden"] != true {
                let qualified = std::iter::once("asbuilt".to_string())
                    .chain(words.clone())
                    .collect();
                qualified_v0.push((qualified, i));
            }
            if let Some(other) = c.commands.insert(words.clone(), i) {
                return refuse(format!(
                    "`{}` is the command of both {} and {}",
                    words.join(" "),
                    c.ops[other].path,
                    op.path
                ));
            }
            for alias in op.hints["aliases"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
            {
                let aw: Vec<String> = alias
                    .split('/')
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .collect();
                if aw.is_empty() {
                    return refuse(format!("{}: empty command alias", op.path));
                }
                if let Some(other) = c.commands.insert(aw.clone(), i) {
                    if other != i {
                        return refuse(format!(
                            "alias `{alias}` conflicts with {}",
                            c.ops[other].path
                        ));
                    }
                }
                if aw != words {
                    c.unlisted.push(aw);
                }
            }
        }
        // Keep explicit commands and aliases. Promote a unique standard member
        // for both help and dispatch, retaining the mounted spelling as an alias.
        // Preserve v0's qualified spelling without shadowing an explicit command.
        for (qualified, index) in qualified_v0 {
            c.commands.entry(qualified).or_insert(index);
        }
        for (root, candidate) in roots {
            let Some((index, mounted)) = candidate else {
                continue;
            };
            if let Some(&owner) = c.commands.get(&root) {
                if owner != index {
                    continue;
                }
                c.unlisted.retain(|w| w != &root);
            } else {
                if c.commands
                    .iter()
                    .any(|(path, &owner)| owner != index && path.starts_with(&root))
                {
                    continue;
                }
                c.commands.insert(root, index);
            }
            c.unlisted.push(mounted);
        }
        Ok(c)
    }

    /// Every command, as its words, with the path it runs; aliases and hidden ones left out.
    pub fn listing(&self) -> Vec<(String, &str)> {
        self.commands
            .iter()
            .filter(|(w, _)| !self.unlisted.contains(w))
            .map(|(w, &i)| (w.join(" "), self.ops[i].path.as_str()))
            .collect()
    }

    pub fn has_command(&self, word: &str) -> bool {
        self.commands.contains_key(&[word.to_owned()][..])
    }

    pub fn summary(&self, path: &str) -> &str {
        let Some(op) = self.ops.iter().find(|o| o.path == path) else {
            return "";
        };
        let first = op.about.lines().next().unwrap_or_default();
        first.find(". ").map_or(first, |i| &first[..=i])
    }

    /// Reject unhandled client options instead of silently dropping them at execution.
    pub fn for_execution(mut self) -> Self {
        self.strict_flags = true;
        self
    }

    /// Show the immediate children of a package node. A node may also be callable.
    /// Alias paths and hidden operations resolve normally, but never add a row.
    pub fn surface_help(&self, words: &[String]) -> Result<String, Refusal> {
        self.surface_help_for(words, "bdp asdesired")
    }

    pub fn surface_help_for(&self, words: &[String], root: &str) -> Result<String, Refusal> {
        let mut children = BTreeMap::new();
        for (path, &idx) in &self.commands {
            if path.len() <= words.len() || !path.starts_with(words) || self.unlisted.contains(path)
            {
                continue;
            }
            let child = &path[words.len()];
            let about = if path.len() == words.len() + 1 {
                self.summary(&self.ops[idx].path).to_owned()
            } else {
                format!("Operations under {child}")
            };
            children.entry(child).or_insert(about);
        }
        let prefix = if words.is_empty() {
            root.to_string()
        } else {
            format!("{root} {}", words.join(" "))
        };
        let mut sections =
            if words.is_empty() || (!children.is_empty() && !self.commands.contains_key(words)) {
                vec![format!("Usage:\n  {prefix} <command> [flags]")]
            } else {
                self.operation_help(words, root)?
            };
        if !children.is_empty() {
            let rows = children
                .into_iter()
                .map(|(name, about)| (name.clone(), about))
                .collect();
            help_rows(&mut sections, "Available Commands", rows);
            sections.push(format!(
                "Use \"{prefix} <command> --help\" for more information about a command."
            ));
        }
        help_rows(
            &mut sections,
            "Global Flags",
            vec![
                ("-h, --help".into(), "Show help for this command".into()),
                (
                    "-R, --remote <TARGET>".into(),
                    "Select a registered name or endpoint".into(),
                ),
                (
                    "    --principal <ID>".into(),
                    "Acting principal for this call".into(),
                ),
                (
                    "    --output-format <markdown|json|jsonl>".into(),
                    "Markdown (default), JSON or JSONL (collections)".into(),
                ),
            ],
        );
        Ok(sections.join("\n\n"))
    }

    /// Render the same parameter spec used by parse, including aliases and derived flags.
    pub fn help(&self, argv: &[String]) -> Result<String, Refusal> {
        let children: Vec<_> = self
            .commands
            .iter()
            .filter(|(words, _)| {
                words.len() > argv.len()
                    && words.starts_with(argv)
                    && !self.unlisted.contains(words)
            })
            .map(|(words, &idx)| {
                format!(
                    "  {:24} {}",
                    words.join(" "),
                    self.summary(&self.ops[idx].path)
                )
            })
            .collect();
        if !children.is_empty() && !self.commands.contains_key(argv) {
            return Ok(format!(
                "Usage: bdp {} <command>\n\nCommands\n{}",
                argv.join(" "),
                children.join("\n")
            ));
        }
        let mut sections = self.operation_help(argv, "bdp")?;
        if !children.is_empty() {
            sections.push(format!("Commands\n{}", children.join("\n")));
        }
        Ok(sections.join("\n\n"))
    }

    fn operation_help(&self, argv: &[String], prefix: &str) -> Result<Vec<String>, Refusal> {
        let (mut cmd, base, rest) = self.find(argv)?;
        let base_op = &self.ops[base];
        let mode = self.mode(base_op, rest)?;
        let mut i = base;
        if let Some((index, target)) = mode {
            cmd.push(' ');
            cmd.push_str(rest[index].split('=').next().unwrap_or_default());
            i = target;
        } else if base_op.path == "stdlib/create" {
            let named = rest
                .first()
                .filter(|w| !w.starts_with('-'))
                .map(|w| self.resolve_type(w))
                .transpose()?
                .flatten();
            if named.is_some() {
                cmd.push(' ');
                cmd.push_str(&rest[0]);
            }
            if let Some(ty) = named.as_ref().or(self.default_type.as_ref()) {
                i = self.registered(ty, "create").unwrap_or(base);
            }
        } else if base_op.path == "stdlib/update" {
            i = self
                .default_type
                .as_deref()
                .and_then(|t| self.registered(t, "update"))
                .unwrap_or(base);
        }
        let op = &self.ops[i];
        let spec = self.spec(i)?;
        let mut sections = Vec::new();
        if !op.about.is_empty() {
            sections.push(op.about.clone());
        }
        if let Some(long) = op.hints["longHelp"].as_str() {
            sections.push(long.to_owned());
        }
        if op.stdlib_query {
            sections.push(
                r#"--where accepts a JSON QueryExpr or a quoted Lumen predicate.
  Example: --where 'body.status == "open" && body.priority < 3'"#
                    .to_owned(),
            );
        }
        let usage = self.usage(&cmd, i, &spec);
        sections.push(format!(
            "Usage:\n  {prefix} {usage}\nOperation: {}",
            op.address
        ));
        let mut paths: Vec<_> = self
            .commands
            .iter()
            .filter(|(_, idx)| **idx == base)
            .map(|(path, _)| path)
            .collect();
        paths.sort_by_key(|path| self.unlisted.contains(path));
        let aliases: Vec<_> = paths.iter().map(|path| path.join(" ")).collect();
        if aliases.len() > 1 {
            sections.push(format!("Aliases:\n  {}", aliases.join(", ")));
        }
        if base_op.path == "stdlib/create" && rest.is_empty() && !self.types.is_empty() {
            let mut types: Vec<_> = self.types.keys().map(String::as_str).collect();
            types.sort_unstable();
            let mut text = format!("Types:\n  {}", types.join(", "));
            if let Some(ty) = &self.default_type {
                text.push_str(&format!("\n  Default type: {ty}"));
            }
            sections.push(text);
        }
        let args = spec
            .positionals
            .iter()
            .map(|&pi| &op.params[pi])
            .filter(|p| p.hints["hidden"] != true)
            .map(|p| (format!("<{}>", dashed(&p.name)), p.help_text(false)))
            .collect();
        help_rows(&mut sections, "Arguments", args);

        let mut flags = BTreeMap::new();
        for (long, kind) in &spec.flags {
            if let Some(row) = kind.help_row(long, op, &spec, true) {
                flags.insert(long, row);
            }
        }
        for (flag, target) in self.modes.get(&base_op.path).into_iter().flatten() {
            let target = *target;
            if mode.is_some()
                || flags.contains_key(flag)
                || self.ops[target].hints["hidden"] == true
            {
                continue;
            }
            let target_spec = self.spec(target)?;
            let row = match target_spec.flags.get(flag) {
                // The mode's argument is required only once that mode is chosen.
                Some(kind) => kind.help_row(flag, &self.ops[target], &target_spec, false),
                None => Some((
                    format!("    --{flag}"),
                    self.summary(&self.ops[target].path).to_owned(),
                )),
            };
            if let Some(row) = row {
                flags.insert(flag, row);
            }
        }
        let local_eval = String::from("eval");
        if op.stdlib_query && !spec.flags.contains_key("eval") {
            flags.insert(
                &local_eval,
                (
                    "--eval EXPR".into(),
                    "Evaluate Lumen locally on rows after remote filtering, selection and limit"
                        .into(),
                ),
            );
        }
        help_rows(&mut sections, "Flags", flags.into_values().collect());
        Ok(sections)
    }

    /// The scope's default type (bdp-cli §6.2), for a create that names none.
    pub fn with_default_type(mut self, ty: Option<String>) -> Self {
        self.default_type = ty.as_deref().map(type_path);
        self
    }

    /// The call `argv` (the words after the client's own name) makes, or why it makes none.
    pub fn parse(&self, argv: &[String]) -> Result<Call, Refusal> {
        let (words, op, rest) = self.find(argv)?;
        let mut notes = Vec::new();
        // Type dispatch (asdesired "At the CLI: the type is the subcommand"). Its CLI hint is
        // unruled (G5), so the generic writes are recognized by path until it is.
        let mut call = match self.ops[op].path.as_str() {
            "stdlib/create" if self.mode(&self.ops[op], rest)?.is_some() => {
                self.parse_op(&words, op, rest, &mut notes, true)?
            }
            "stdlib/create" => self.dispatch_create(&words, op, rest, &mut notes)?,
            "stdlib/update" => self.dispatch_update(&words, op, rest, &mut notes)?,
            _ => self.parse_op(&words, op, rest, &mut notes, true)?,
        };
        // A parameter named "type" on an unrelated operation may be an enum.
        if self.ops[op].path == "stdlib/update" {
            if let Some(word) = call.arguments.get("type").and_then(Value::as_str) {
                if let Some(path) = self.resolve_type(word)? {
                    call.arguments.insert("type".into(), Value::String(path));
                }
            }
        }
        call.notes.extend(notes);
        Ok(call)
    }

    /// A type word (`task`, the last segment dashed, bdp-cli §6.2) or path, to the type's path;
    /// `None` when it names no type the scope knows.
    fn resolve_type(&self, word: &str) -> Result<Option<String>, Refusal> {
        if word.contains('/') && self.types.contains_key(&type_path(word)) {
            return Ok(Some(type_path(word)));
        }
        let mut hits: Vec<&String> = self
            .types
            .keys()
            .filter(|p| p.rsplit('/').next().map(dashed).as_deref() == Some(word))
            .collect();
        hits.sort();
        match hits.as_slice() {
            [] => Ok(None),
            [one] => Ok(Some((*one).clone())),
            many => {
                let many: Vec<&str> = many.iter().map(|p| p.as_str()).collect();
                refuse(format!(
                    "type word `{word}` names {}; give a type path",
                    many.join(" and ")
                ))
            }
        }
    }

    /// `ty` and its ancestors, nearest first: each type's `supertypes`, or its `refines` parent
    /// followed upward. A cycle stops at the first repeat.
    fn ancestors(&self, ty: &str) -> Vec<String> {
        let mut out = vec![ty.to_string()];
        let mut k = 0;
        while k < out.len() {
            for t in self.supertypes.get(&out[k]).into_iter().flatten() {
                if !out.contains(t) {
                    out.push(t.clone());
                }
            }
            k += 1;
        }
        out
    }

    /// The operation `ty` registers for `verb`: its own, else its nearest supertype's.
    fn registered(&self, ty: &str, verb: &str) -> Option<usize> {
        let path = self
            .ancestors(ty)
            .iter()
            .find_map(|t| self.registrations.get(t)?.get(verb))?;
        self.ops.iter().position(|o| &o.path == path)
    }

    /// `create [<type>] …`: a first argument that names a type is the type, else the default type;
    /// the type's registered create takes the rest, else `stdlib/create` does.
    fn dispatch_create(
        &self,
        cmd: &str,
        generic: usize,
        argv: &[String],
        notes: &mut Vec<String>,
    ) -> Result<Call, Refusal> {
        let named = match argv.first() {
            // A scope with no installed types accepts an ad-hoc type path.
            Some(w) if self.types.is_empty() && !w.starts_with('-') => Some(w.clone()),
            Some(w) if !w.starts_with('-') => self.resolve_type(w)?,
            _ => None,
        };
        let mut rest = if named.is_some() {
            argv[1..].to_vec()
        } else {
            argv.to_vec()
        };
        let mut flagged = None;
        let mut i = 0;
        while i < rest.len() && rest[i] != "--" {
            let value = match rest[i].as_str() {
                "--type" | "-t" => {
                    rest.remove(i);
                    if i == rest.len() || rest[i].starts_with('-') {
                        return refuse("--type needs a value");
                    }
                    rest.remove(i)
                }
                word if word.starts_with("--type=") || word.starts_with("-t") => {
                    let word = rest.remove(i);
                    word.strip_prefix("--type=")
                        .unwrap_or(&word[2..])
                        .trim_start_matches('=')
                        .to_string()
                }
                _ => {
                    i += 1;
                    continue;
                }
            };
            if named.is_some() || flagged.is_some() {
                return refuse("give the create type only once");
            }
            if value.is_empty() {
                return refuse("--type needs a value");
            }
            let resolved = self.resolve_type(&value)?;
            if resolved.is_none() && !self.types.is_empty() && !value.contains('/') {
                return refuse(format!(
                    "unknown type `{value}`; use a reflected type word or a qualified path"
                ));
            }
            flagged = Some(resolved.unwrap_or(value));
        }
        let ty = match named.or(flagged) {
            Some(t) => t,
            None => match &self.default_type {
                Some(t) => {
                    notes.push(format!("no type named: the scope's default type {t}"));
                    t.clone()
                }
                None => {
                    return refuse(format!(
                        "`{cmd}` needs a type: name one, or set the scope's defaultType"
                    ));
                }
            },
        };
        match self.registered(&ty, "create") {
            Some(reg) => {
                notes.push(format!("{ty} registers {}", self.ops[reg].path));
                let mut call = self.parse_op(cmd, reg, &rest, notes, true)?;
                call.arguments.insert("type".into(), Value::String(ty));
                Ok(call)
            }
            None => {
                let mut with_type = vec![ty];
                with_type.extend(rest.iter().cloned());
                self.parse_op(cmd, generic, &with_type, notes, true)
            }
        }
    }

    /// `update <ids> …`: with only `stdlib/update`'s flags, the generic update (each ref gets its
    /// own type's); with a flag only the default type's registered update has, that operation.
    fn dispatch_update(
        &self,
        cmd: &str,
        generic: usize,
        argv: &[String],
        notes: &mut Vec<String>,
    ) -> Result<Call, Refusal> {
        let err = match self.parse_op(cmd, generic, argv, notes, true) {
            Ok(call) => return Ok(call),
            Err(e) => e,
        };
        let reg = self
            .default_type
            .as_deref()
            .and_then(|t| self.registered(t, "update"));
        match reg {
            Some(reg)
                if err.0.starts_with("unknown flag") || err.0.starts_with("unknown short flag") =>
            {
                notes.push(format!(
                    "a flag only {} has: it is called",
                    self.ops[reg].path
                ));
                self.parse_op(cmd, reg, argv, notes, true)
            }
            _ => Err(err),
        }
    }

    fn find<'a>(&self, argv: &'a [String]) -> Result<(String, usize, &'a [String]), Refusal> {
        let Some(first) = argv.first() else {
            return refuse("no command");
        };
        let max = self.commands.keys().map(Vec::len).max().unwrap_or(1);
        for n in (1..=max.min(argv.len())).rev() {
            if let Some(&i) = self.commands.get(&argv[..n]) {
                return Ok((argv[..n].join(" "), i, &argv[n..]));
            }
        }
        let group: Vec<String> = self
            .commands
            .keys()
            .filter(|w| w.len() > 1 && &w[0] == first)
            .map(|w| format!("`{}`", w.join(" ")))
            .collect();
        if !group.is_empty() {
            return refuse(format!(
                "`{first}` needs a subcommand: {}",
                group.join(", ")
            ));
        }
        let firsts: Vec<&str> = self.commands.keys().map(|w| w[0].as_str()).collect();
        refuse(format!(
            "unknown command `{first}`{}",
            suggest(first, firsts.into_iter())
        ))
    }

    fn mode(&self, op: &Op, argv: &[String]) -> Result<Option<(usize, usize)>, Refusal> {
        let mut selected = None;
        for (k, word) in argv.iter().take_while(|w| *w != "--").enumerate() {
            for (flag, target) in self.modes.get(&op.path).into_iter().flatten() {
                if word.strip_prefix("--").and_then(|s| s.split('=').next()) == Some(flag.as_str())
                {
                    if selected.is_some() {
                        return refuse("choose only one operation mode");
                    }
                    selected = Some((k, *target));
                }
            }
        }
        Ok(selected)
    }

    fn parse_op(
        &self,
        cmd: &str,
        op_i: usize,
        argv: &[String],
        notes: &mut Vec<String>,
        modes: bool,
    ) -> Result<Call, Refusal> {
        let op = &self.ops[op_i];
        if modes {
            if let Some((k, target)) = self.mode(op, argv)? {
                notes.push(format!("{} selects {}", argv[k], self.ops[target].path));
                let mut rest = argv.to_vec();
                // A mode such as create --graph FILE also supplies the target's input.
                let flag = rest[k].trim_start_matches('-').split('=').next().unwrap();
                if !self.spec(target)?.flags.contains_key(flag) {
                    rest.remove(k);
                }
                return self.parse_op(cmd, target, &rest, notes, false);
            }
        }
        let spec = self.spec(op_i)?;
        let mut args: Map<String, Value> = Map::new();
        let mut positionals: Vec<String> = Vec::new();
        let (mut json_output, mut long_output) = (false, false);
        let mut eval = None;
        let mut wheres: Vec<(String, Value)> = Vec::new();
        let mut selector = Map::new();
        let update = self
            .default_type
            .as_deref()
            .and_then(|t| self.registered(t, "update"))
            == Some(op_i);
        let mut k = 0;
        while k < argv.len() {
            let tok = &argv[k];
            if tok == "--" {
                positionals.extend(argv[k + 1..].iter().cloned());
                break;
            }
            if !(tok.starts_with('-') && tok.len() > 1) {
                positionals.push(tok.clone());
                k += 1;
                continue;
            }
            let (name, inline) = if let Some(long) = tok.strip_prefix("--") {
                match long.split_once('=') {
                    Some((n, v)) => (n.to_string(), Some(v.to_string())),
                    None => (long.to_string(), None),
                }
            } else {
                let mut cs = tok[1..].chars();
                let c = cs.next().expect("a short flag");
                let rest: String = cs.collect();
                match (spec.shorts.get(&c), spec.ambiguous.get(&c)) {
                    (Some(long), _) => {
                        let value = (!rest.is_empty())
                            .then(|| rest.strip_prefix('=').unwrap_or(&rest).to_owned());
                        (long.clone(), value)
                    }
                    (None, Some(both)) => {
                        let both: Vec<String> = both.iter().map(|f| format!("--{f}")).collect();
                        return refuse(format!(
                            "-{c} is ambiguous for `{cmd}`: the package gives it to {}",
                            both.join(" and ")
                        ));
                    }
                    (None, None) => return refuse(format!("unknown short flag -{c} for `{cmd}`")),
                }
            };
            let take = |k: &mut usize| -> Result<String, Refusal> {
                if let Some(v) = &inline {
                    return Ok(v.clone());
                }
                *k += 1;
                argv.get(*k)
                    .cloned()
                    .ok_or_else(|| Refusal(format!("--{name} needs a value")))
            };
            let Some(kind) = spec.flags.get(&name) else {
                if op.stdlib_query && name == "eval" {
                    if eval.is_some() {
                        return refuse("--eval may only be supplied once");
                    }
                    eval = Some(take(&mut k)?);
                    k += 1;
                    continue;
                }
                if inline.is_none() && matches!(name.as_str(), "json" | "long") {
                    if name == "json" {
                        json_output = true;
                    } else {
                        long_output = true;
                    }
                    k += 1;
                    continue;
                }
                if let Some((_, valued)) = UNIVERSAL.iter().find(|(u, _)| *u == name) {
                    if self.strict_flags {
                        return refuse(format!(
                            "--{name} is not supported for this operation; see bdp core --help"
                        ));
                    }
                    if *valued {
                        take(&mut k)?;
                    }
                    notes.push(format!("--{name} is a universal flag (bdp-cli §2); it does not change the arguments"));
                    k += 1;
                    continue;
                }
                return refuse(format!(
                    "unknown flag --{name} for `{cmd}`{}",
                    suggest(&name, spec.flags.keys().map(String::as_str))
                        .replace("did you mean ", "did you mean --")
                ));
            };
            match kind {
                FlagKind::Param { param, alias_of } => {
                    let p = &op.params[*param];
                    // Check the bound parameter so a second spelling cannot
                    // replace a guard or switch already supplied by its alias.
                    let revision_guard = p.name == "ifRevision" && !is_array(&p.ty);
                    if (p.bool_flag() || revision_guard || op.published && !is_array(&p.ty))
                        && args.contains_key(&p.name)
                    {
                        return refuse(format!("duplicate --{name}"));
                    }
                    let v = if p.bool_flag() {
                        match &inline {
                            None => Value::Bool(true),
                            Some(s) => p.convert(s, &format!("--{name}"))?,
                        }
                    } else {
                        let raw = take(&mut k)?;
                        if op.published && inline.is_none() && raw.starts_with("--") {
                            return refuse(format!("--{name} needs a value"));
                        }
                        if revision_guard && raw.is_empty() {
                            return refuse(format!("--{name} needs a revision"));
                        }
                        if update
                            && raw.is_empty()
                            && !p.required
                            && p.name != "unset"
                            && p.name != "set"
                            && op.params.iter().any(|q| q.name == "unset")
                        {
                            put(&mut args, "unset", json!([["body", p.property]]));
                            k += 1;
                            continue;
                        }
                        if op.published {
                            published::argument(p, &raw, &format!("--{name}"))?
                        } else if op.stdlib_query && p.name == "where" {
                            if args.contains_key("where") {
                                return refuse("duplicate --where");
                            }
                            if raw.trim_start().starts_with('{') {
                                p.convert(&raw, &format!("--{name}"))?
                            } else {
                                Err::<Value, _>("Lumen query unavailable")
                                    .map_err(|e| Refusal(format!("--{name}: {e}")))?
                            }
                        } else if p.name == "authority"
                            && p.ty["kind"] == "record"
                            && !raw.trim_start().starts_with('{')
                        {
                            if raw.is_empty() {
                                return refuse("--authority needs a reference");
                            }
                            json!({"id": raw})
                        } else {
                            p.convert(&raw, &format!("--{name}"))?
                        }
                    };
                    if let Some(a) = alias_of {
                        notes.push(format!("--{name} is an alias of --{a}"));
                    }
                    put(&mut args, &p.name, v);
                }
                FlagKind::Preset { selector: preset } => {
                    if inline.is_some() {
                        return refuse(format!("--{name} takes no value"));
                    }
                    for (key, items) in preset
                        .as_object()
                        .ok_or_else(|| Refusal(format!("invalid selector for --{name}")))?
                    {
                        if !items.is_array() {
                            return refuse(format!("invalid selector {key} for --{name}"));
                        }
                        put(&mut selector, key, items.clone());
                    }
                }
                FlagKind::Selector => {
                    let value = take(&mut k)?;
                    put(&mut selector, &name, json!([value]));
                }
                FlagKind::File { param, stdin } => {
                    let p = &op.params[*param];
                    let path = take(&mut k)?;
                    let text = read_source(&path, *stdin, &name)?;
                    let v = if p.ty["kind"] == "scalar" && p.ty["of"] == "string" {
                        Value::String(text)
                    } else {
                        serde_json::from_str(&text)
                            .map_err(|e| Refusal(format!("--{name}: {path} is not JSON: {e}")))?
                    };
                    notes.push(format!(
                        "--{name} {path}: `{}` read from {}",
                        p.name,
                        if path == "-" {
                            "standard input"
                        } else {
                            "the file"
                        }
                    ));
                    put(&mut args, &p.name, v);
                }
                FlagKind::Filter {
                    param,
                    prop,
                    filter,
                } => {
                    let cond = filter_condition(prop, filter, &name, &mut || take(&mut k))?;
                    wheres.push((
                        op.params[*param].name.clone(),
                        json!({ "kind": "cond", "condition": cond }),
                    ));
                }
            }
            k += 1;
        }

        if !selector.is_empty() {
            let select = args
                .entry("select")
                .or_insert_with(|| json!({}))
                .as_object_mut()
                .ok_or_else(|| Refusal("--select needs a selector object".into()))?;
            for (key, items) in selector {
                if select.get(&key).is_some_and(|v| !v.is_array()) {
                    return refuse(format!("--select {key} needs an array"));
                }
                put(select, &key, items);
            }
        }

        // Positionals by slot; an array in the last slot takes the rest (cli-positional-rest).
        let mut given: Vec<String> = args.keys().cloned().collect();
        let mut queue = positionals
            .into_iter()
            .collect::<std::collections::VecDeque<_>>();
        for (slot, &pi) in spec.positionals.iter().enumerate() {
            if queue.is_empty() {
                break;
            }
            let p = &op.params[pi];
            let last = slot + 1 == spec.positionals.len();
            let stdin_ok = p.hints.pointer("/source/stdin") == Some(&Value::Bool(true));
            // A positional value is one element, never a comma list (asdesired "Array arguments at
            // the CLI", bdp#871 56a64765): `close "a,b"` is the one ref `a,b`. Only flags split.
            let v = if op.published && is_array(&p.ty) && p.ty["element"]["kind"] == "ref" {
                let n = if last { queue.len() } else { 1 };
                Value::Array(
                    queue
                        .drain(..n)
                        .map(|s| published::reference(&s))
                        .collect::<Result<_, _>>()?,
                )
            } else if p.lumen_type.as_deref() == Some("[ResourceRef]") {
                let count = if last { queue.len() } else { 1 };
                let refs = queue
                    .drain(..count)
                    .map(|id| convert(&json!({"kind":"ref"}), &id, &p.name))
                    .collect::<Result<Vec<_>, _>>()?;
                Value::Array(refs)
            } else if is_array(&p.ty) && last {
                let vals: Vec<String> = queue.drain(..).collect();
                convert_each(&p.ty, &vals, &format!("<{}>", dashed(&p.name)))?
            } else {
                let tok = queue.pop_front().expect("non-empty");
                if tok == "-" && stdin_ok {
                    notes.push(format!("`{}` read from standard input", p.name));
                    Value::String(read_source("-", true, &p.name)?)
                } else if is_array(&p.ty) {
                    convert_each(&p.ty, &[tok], &format!("<{}>", dashed(&p.name)))?
                } else {
                    if op.published {
                        published::argument(p, &tok, &format!("<{}>", dashed(&p.name)))?
                    } else {
                        p.convert(&tok, &format!("<{}>", dashed(&p.name)))?
                    }
                }
            };
            // A positional array and its flag fill one parameter, positionals first.
            let v = match (v, args.remove(&p.name)) {
                (Value::Array(mut a), Some(Value::Array(b))) => {
                    a.extend(b);
                    Value::Array(a)
                }
                (v, _) => v,
            };
            args.insert(p.name.clone(), v);
            given.push(p.name.clone());
        }
        if !queue.is_empty() {
            let extra: Vec<String> = queue.into_iter().collect();
            return refuse(format!(
                "too many arguments: {} (usage: {})",
                extra.join(" "),
                self.usage(cmd, op_i, &spec)
            ));
        }

        // Filter flags fold into one `where` per parameter (G2).
        let mut by_param: BTreeMap<String, Vec<Value>> = BTreeMap::new();
        for (p, c) in wheres {
            by_param.entry(p).or_default().push(c);
        }
        for (p, mut cs) in by_param {
            if let Some(existing) = args.remove(&p) {
                cs.insert(0, existing);
            }
            let v = if cs.len() == 1 {
                cs.remove(0)
            } else {
                json!({ "kind": "all", "of": cs })
            };
            args.insert(p.clone(), v);
            given.push(p);
        }

        // Defaults, typed by the parameter's own type; then what is still missing. A typed
        // parameter's default yields to the same member of the open record (`body` on create, `set`
        // on update): asdesired "Type-owned writes".
        let open: Vec<String> = ["body", "set"]
            .iter()
            .filter_map(|k| args.get(*k)?.as_object())
            .flat_map(|o| o.keys().cloned())
            .collect();
        for p in &op.params {
            if given.contains(&p.name) || open.contains(&p.property) {
                continue;
            }
            if let Some(d) = p.hints.get("default") {
                let v = match d {
                    Value::String(s) if !(p.ty["kind"] == "scalar" && p.ty["of"] == "string") => {
                        p.convert(s, &format!("the default of `{}`", p.name))?
                    }
                    other => other.clone(),
                };
                notes.push(format!("`{}` = {v}: the CLI default", p.name));
                args.insert(p.name.clone(), v);
            }
        }
        // RC6 named Calls require a present local Scope regardless of how the
        // signature spells its type. Optional connection parameters may be omitted.
        for p in &op.params {
            if p.required && p.connection_scope() {
                args.entry(p.name.clone()).or_insert(Value::Null);
            }
        }
        bind_stdin_lines(&op.params, &mut args, || read_source("-", true, "flags"))?;
        let missing: Vec<String> = op
            .params
            .iter()
            .filter(|p| p.required && !args.contains_key(&p.name))
            .map(|p| format!("`{}`", p.name))
            .collect();
        if !missing.is_empty() {
            return refuse(format!(
                "missing {} (usage: {})",
                missing.join(", "),
                self.usage(cmd, op_i, &spec)
            ));
        }
        Ok(Call {
            path: op.path.clone(),
            address: op.address.clone(),
            arguments: args,
            json_output,
            long_output,
            eval,
            notes: std::mem::take(notes),
        })
    }

    fn usage(&self, cmd: &str, op_i: usize, spec: &Spec) -> String {
        let op = &self.ops[op_i];
        let mut words = vec![cmd.to_string()];
        for &pi in &spec.positionals {
            let p = &op.params[pi];
            if p.hints["hidden"] == true {
                continue;
            }
            let w = format!(
                "<{}>{}",
                dashed(&p.name),
                if is_array(&p.ty) { "..." } else { "" }
            );
            words.push(if p.required { w } else { format!("[{w}]") });
        }
        words.push("[flags]".into());
        words.join(" ")
    }

    /// One command's positionals and flags (bdp-cli §6.2 `cli-own-flags`).
    fn spec(&self, op_i: usize) -> Result<Spec, Refusal> {
        let op = &self.ops[op_i];
        let mut s = Spec::default();
        let mut slots: Vec<(i64, usize)> = Vec::new();
        for (pi, p) in op.params.iter().enumerate() {
            if p.connection_scope() {
                continue; // The connection supplies it.
            }
            let h = &p.hints;
            if p.name == "select" && (p.ty["kind"] == "record" || is_cited(&p.ty, "selector")) {
                for name in ["include", "omit", "expand"] {
                    s.add(&op.path, name, FlagKind::Selector)?;
                }
                let from = op
                    .params
                    .iter()
                    .find_map(|p| p.hints.pointer("/filters/from")?.as_str())
                    .map(type_path)
                    .or_else(|| self.default_type.clone());
                if let Some(ty) = from {
                    for ancestor in self.ancestors(&ty) {
                        let Some(hints) = self.type_hints.get(&ancestor) else {
                            continue;
                        };
                        for preset in hints["selectors"].as_array().into_iter().flatten() {
                            let Some(flag) = preset["flag"].as_str() else {
                                continue;
                            };
                            s.add(
                                &op.path,
                                flag,
                                FlagKind::Preset {
                                    selector: preset["selector"].clone(),
                                },
                            )?;
                        }
                    }
                }
            }
            if let Some(from) = h.pointer("/filters/from").and_then(Value::as_str) {
                // A generic scope can serve list/count without hosting the issue package.
                // Only synthesize property flags for types actually reflected.
                let props = self.types.get(&type_path(from)).into_iter().flatten();
                for prop in props {
                    for f in prop.hints["filters"].as_array().into_iter().flatten() {
                        let Some(flag) = f["flag"].as_str() else {
                            continue;
                        };
                        s.add(
                            &op.path,
                            flag,
                            FlagKind::Filter {
                                param: pi,
                                prop: prop.clone(),
                                filter: f.clone(),
                            },
                        )?;
                        if let Some(c) = f["short"].as_str().and_then(|c| c.chars().next()) {
                            s.short(&op.path, c, flag)?;
                        }
                    }
                }
                if h.get("flag").is_none() && self.types.contains_key(&type_path(from)) {
                    continue;
                }
            }
            let source = h.get("source");
            if let Some(file) = source.and_then(|x| x["file"].as_str()) {
                let stdin = source.is_some_and(|x| x["stdin"] == true);
                s.add(&op.path, file, FlagKind::File { param: pi, stdin })?;
            }
            if let Some(slot) = h["positional"].as_i64() {
                slots.push((slot, pi));
            }
            let has_own =
                !(h.get("positional").is_some() || source.is_some()) || h.get("flag").is_some();
            if !has_own {
                continue;
            }
            let flag = h["flag"]
                .as_str()
                .map(str::to_string)
                .unwrap_or_else(|| dashed(&p.name));
            s.add(
                &op.path,
                &flag,
                FlagKind::Param {
                    param: pi,
                    alias_of: None,
                },
            )?;
            if let Some(c) = h["short"].as_str().and_then(|c| c.chars().next()) {
                s.short(&op.path, c, &flag)?;
            }
            for a in h["aliases"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
            {
                s.add(
                    &op.path,
                    a,
                    FlagKind::Param {
                        param: pi,
                        alias_of: Some(flag.clone()),
                    },
                )?;
            }
        }
        slots.sort();
        for (n, (slot, _)) in slots.iter().enumerate() {
            if *slot != n as i64 {
                return refuse(format!(
                    "{}: positional slots are not contiguous from 0",
                    op.path
                ));
            }
        }
        s.positionals = slots.into_iter().map(|(_, pi)| pi).collect();
        Ok(s)
    }
}

#[derive(Debug, Clone)]
enum FlagKind {
    Selector,
    Preset {
        selector: Value,
    },
    Param {
        param: usize,
        alias_of: Option<String>,
    },
    File {
        param: usize,
        stdin: bool,
    },
    Filter {
        param: usize,
        prop: Prop,
        filter: Value,
    },
}

fn help_rows(sections: &mut Vec<String>, title: &str, rows: Vec<(String, String)>) {
    let Some(width) = rows.iter().map(|(name, _)| name.chars().count()).max() else {
        return;
    };
    let mut section = format!("{title}:");
    for (name, about) in rows {
        let row = format!(
            "  {name:width$}  {}",
            about.split_whitespace().collect::<Vec<_>>().join(" ")
        );
        section.push('\n');
        section.push_str(row.trim_end());
    }
    sections.push(section);
}

impl Param {
    fn help_text(&self, show_required: bool) -> String {
        let mut about = self.about.clone();
        if about.is_empty() && self.ty["kind"] == "union" {
            let options = self.ty["options"].as_array().into_iter().flatten();
            let names: Option<Vec<_>> = options.map(|v| v["value"].as_str()).collect();
            if let Some(names) = names.filter(|n| !n.is_empty()) {
                about = format!("One of {}.", names.join(", "));
            }
        }
        if let Some(default) = self.hints.get("default") {
            about.push_str(&format!(" (default {default})"));
        } else if show_required && self.required && self.hints.get("positional").is_none() {
            about.push_str(" (required)");
        }
        about
    }
}

/// Use the wire type when no Core spelling is available. Never expand a schema
/// into a help label: records can be recursive and literal unions very large.
fn help_value(ty: &Value) -> String {
    match ty["kind"].as_str() {
        Some("scalar") => ty["constraints"]["format"]
            .as_str()
            .or_else(|| ty["of"].as_str())
            .unwrap_or("value")
            .to_owned(),
        Some("array" | "set") => format!("{}...", help_value(&ty["element"])),
        Some("ref") => "id".into(),
        Some("record" | "json-type" | "d-u") => "json".into(),
        _ => "value".into(),
    }
}

impl FlagKind {
    fn help_row(
        &self,
        long: &str,
        op: &Op,
        spec: &Spec,
        show_required: bool,
    ) -> Option<(String, String)> {
        let short = spec
            .shorts
            .iter()
            .find(|(_, name)| *name == long)
            .map(|(ch, _)| format!("-{ch}, "))
            .unwrap_or_else(|| "    ".into());
        let mut label = format!("{short}--{long}");
        let (value, about) = match self {
            Self::Preset { .. } => (None, "Apply this selector.".into()),
            Self::Selector => {
                let value = if long == "expand" { "name" } else { "pointer" };
                (Some(value.into()), "Select fields in the result.".into())
            }
            Self::Param { param, alias_of } => {
                let p = &op.params[*param];
                if p.hints["hidden"] == true {
                    return None;
                }
                let value = if p.name == "authority" && p.ty["kind"] == "record" {
                    Some("id".into())
                } else {
                    (!p.bool_flag())
                        .then(|| p.lumen_type.clone().unwrap_or_else(|| help_value(&p.ty)))
                };
                let about = alias_of.as_ref().map_or_else(
                    || p.help_text(show_required),
                    |other| format!("Alias for --{other}."),
                );
                (value, about)
            }
            Self::File { param, stdin } => {
                let p = &op.params[*param];
                if p.hints["hidden"] == true {
                    return None;
                }
                let mut about = p.help_text(show_required);
                if *stdin {
                    about.push_str(" Use - for standard input.");
                }
                (Some("file".into()), about)
            }
            Self::Filter {
                param,
                prop,
                filter,
            } => {
                if op.params[*param].hints["hidden"] == true || prop.hints["hidden"] == true {
                    return None;
                }
                let test = filter["op"]
                    .as_str()
                    .or_else(|| filter["arm"].as_str())
                    .unwrap_or_default();
                let value = match filter["arm"].as_str() {
                    Some("has" | "missing") => None,
                    Some("compare") if is_bool(&prop.ty) => None,
                    Some("matches") => Some("pattern".into()),
                    _ if test == "in" => Some(format!("{}...", help_value(&prop.ty))),
                    _ => Some(help_value(&prop.ty)),
                };
                (value, format!("Filter {} ({test}).", prop.name))
            }
        };
        if let Some(value) = value {
            label.push_str(&format!(" <{value}>"));
        }
        Some((label, about))
    }
}

#[derive(Debug, Default)]
struct Spec {
    positionals: Vec<usize>,
    flags: BTreeMap<String, FlagKind>,
    shorts: HashMap<char, String>,
    ambiguous: HashMap<char, Vec<String>>,
}

fn check_client_flag(path: &str, flag: &str) -> Result<(), Refusal> {
    if matches!(flag, "output-mode" | "output-format" | "request-metadata") {
        return refuse(format!("{path}: --{flag} is reserved by the client"));
    }
    Ok(())
}

impl Spec {
    /// `cli-flag-clash`: no flag comes from two places on one command.
    fn add(&mut self, path: &str, flag: &str, kind: FlagKind) -> Result<(), Refusal> {
        check_client_flag(path, flag)?;
        if self.flags.insert(flag.to_string(), kind).is_some() {
            return refuse(format!("{path}: the package declares --{flag} twice"));
        }
        Ok(())
    }

    /// A short flag two flags claim is AMBIGUOUS: refused when used, naming both, rather than
    /// failing the whole command or letting one silently win. (`cli-flag-clash` names long flags
    /// only; asdesired's `issue/ready` gives `-s` to `--sort` and to the `--status` filter.)
    fn short(&mut self, _path: &str, c: char, flag: &str) -> Result<(), Refusal> {
        if let Some(both) = self.ambiguous.get_mut(&c) {
            both.push(flag.to_string());
            return Ok(());
        }
        match self.shorts.insert(c, flag.to_string()) {
            Some(other) if other != flag => {
                self.shorts.remove(&c);
                self.ambiguous.insert(c, vec![other, flag.to_string()]);
            }
            _ => {}
        }
        Ok(())
    }
}

fn put(args: &mut Map<String, Value>, name: &str, v: Value) {
    match (args.get_mut(name), v) {
        (Some(Value::Array(a)), Value::Array(b)) => a.extend(b),
        (_, v) => {
            args.insert(name.to_string(), v);
        }
    }
}

fn read_source(path: &str, stdin_ok: bool, flag: &str) -> Result<String, Refusal> {
    if path == "-" {
        if !stdin_ok {
            return refuse(format!(
                "--{flag}: this parameter does not read standard input"
            ));
        }
        let mut s = String::new();
        std::io::Read::read_to_string(&mut std::io::stdin(), &mut s)
            .map_err(|e| Refusal(format!("--{flag}: {e}")))?;
        return Ok(s);
    }
    std::fs::read_to_string(path).map_err(|e| Refusal(format!("--{flag}: cannot read {path}: {e}")))
}

/// The closest names, for an error.
fn suggest<'a>(word: &str, candidates: impl Iterator<Item = &'a str>) -> String {
    let mut near: Vec<(usize, &str)> = candidates
        .map(|c| (distance(word, c), c))
        .filter(|(d, c)| *d <= 2.max(word.len() / 3) && *c != word)
        .collect();
    near.sort();
    near.dedup_by(|a, b| a.1 == b.1);
    let near: Vec<&str> = near.into_iter().take(3).map(|(_, c)| c).collect();
    if near.is_empty() {
        String::new()
    } else {
        format!("; did you mean {}?", near.join(", "))
    }
}

fn distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut prev = row[0];
        row[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let cur = row[j + 1];
            row[j + 1] = (prev + usize::from(ca != *cb)).min(row[j] + 1).min(cur + 1);
            prev = cur;
        }
    }
    row[b.len()]
}

/// The condition one filter flag adds (bdp-cli §6.1 `CliFilter`, Core `listCondition`), kind-tagged
/// like every protocol union (core.lumen "Wire encoding"); the `QueryExpr` around it is too (stdlib).
fn filter_condition(
    prop: &Prop,
    f: &Value,
    flag: &str,
    take: &mut dyn FnMut() -> Result<String, Refusal>,
) -> Result<Value, Refusal> {
    let field = json!(["body", prop.name]);
    let arm = f["arm"].as_str().unwrap_or_default();
    match arm {
        // `cli-filter-arm`: an arm that takes no value is a bool flag.
        "has" | "missing" => Ok(json!({ "kind": arm, "field": field })),
        "compare" if is_bool(&prop.ty) => Ok(
            json!({ "kind": "compare", "field": field, "op": f["op"].as_str().unwrap_or("eq"), "value": true }),
        ),
        // Core's `matches` names its matcher; a CliFilter does not, so this client asks for a
        // substring match, the reading of a `--title-contains`.
        "matches" => Ok(
            json!({ "kind": "matches", "field": field, "pattern": take()?, "using": "substring" }),
        ),
        "compare" => {
            let op = f["op"].as_str().unwrap_or("eq");
            let raw = take()?;
            let value = if op == "in" {
                Value::Array(
                    csv_list(&raw)
                        .map_err(|e| Refusal(format!("--{flag}: {e}")))?
                        .iter()
                        .map(|s| {
                            convert(
                                &prop.ty,
                                unprefix(s, &prop.ty, prop.integer_prefix.as_deref()),
                                &format!("--{flag}"),
                            )
                        })
                        .collect::<Result<_, _>>()?,
                )
            } else {
                convert(
                    &prop.ty,
                    unprefix(&raw, &prop.ty, prop.integer_prefix.as_deref()),
                    &format!("--{flag}"),
                )?
            };
            Ok(json!({ "kind": "compare", "field": field, "op": op, "value": value }))
        }
        other => refuse(format!(
            "--{flag}: this client does not build a `{other}` condition"
        )),
    }
}

/// asdesired "Array arguments at the CLI" (Donna, 2026-12-13): an array flag takes a comma list in
/// one argument, CSV-quoted where a value holds a comma, and a repeated flag appends. Each raw value
/// is split that way and every piece converted to the element type.
fn convert_list(
    raw: &str,
    flag: &str,
    element: impl Fn(&str) -> Result<Value, Refusal>,
) -> Result<Value, Refusal> {
    csv_list(raw)
        .map_err(|e| Refusal(format!("{flag}: {e}")))?
        .iter()
        .map(|s| element(s))
        .collect::<Result<_, _>>()
        .map(Value::Array)
}

// The proposed package pairs --flags with a stdin-only list. File and
// positional sources already have their own explicit "-" handling.
fn bind_stdin_lines(
    params: &[Param],
    args: &mut Map<String, Value>,
    read: impl FnOnce() -> Result<String, Refusal>,
) -> Result<(), Refusal> {
    if args.get("flags") != Some(&Value::Bool(true)) {
        return Ok(());
    }
    let mut sources = params.iter().filter(|p| {
        is_array(&p.ty)
            && p.hints["source"]["stdin"] == true
            && p.hints["source"].get("file").is_none()
            && p.hints.get("positional").is_none()
            && !args.contains_key(&p.name)
    });
    let Some(p) = sources.next() else {
        return Ok(());
    };
    if sources.next().is_some() {
        return refuse("ambiguous stdin source for --flags");
    }
    let lines: Vec<_> = read()?
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    if !lines.is_empty() {
        args.insert(p.name.clone(), convert_each(&p.ty, &lines, "--flags")?);
    }
    Ok(())
}

/// Each raw value whole, converted to the element type: a positional array's elements.
fn convert_each(ty: &Value, raws: &[String], flag: &str) -> Result<Value, Refusal> {
    raws.iter()
        .map(|raw| convert(&ty["element"], raw, flag))
        .collect::<Result<_, _>>()
        .map(Value::Array)
}

/// The values one comma list holds, as a CSV record: a field in double quotes may hold commas, and
/// `""` inside it is a quote. An unquoted field is trimmed and dropped when empty (`a,,b` is two).
pub fn csv_list(raw: &str) -> Result<Vec<String>, String> {
    csv_record(raw, true)
}

// Preserve opaque IDs and pins in published CSV operands. Legacy projections
// retain their original whitespace and empty-field behavior.
fn csv_record(raw: &str, trim: bool) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    let mut chars = raw.chars().peekable();
    loop {
        while trim && chars.peek().is_some_and(|c| *c == ' ' || *c == '\t') {
            chars.next();
        }
        if chars.peek() == Some(&'"') {
            chars.next();
            let mut field = String::new();
            loop {
                match chars.next() {
                    Some('"') if chars.peek() == Some(&'"') => {
                        chars.next();
                        field.push('"');
                    }
                    Some('"') => break,
                    Some(c) => field.push(c),
                    None => return Err(format!("unterminated quote in {raw:?}")),
                }
            }
            while trim && chars.peek().is_some_and(|c| *c == ' ' || *c == '\t') {
                chars.next();
            }
            match chars.next() {
                None => {
                    out.push(field);
                    return Ok(out);
                }
                Some(',') => out.push(field),
                Some(c) => return Err(format!("`{c}` after a quoted value in {raw:?}")),
            }
        } else {
            let mut field = String::new();
            let ended = loop {
                match chars.next() {
                    Some(',') => break false,
                    None => break true,
                    Some('"') => {
                        return Err(format!("a quote inside an unquoted value in {raw:?}"));
                    }
                    Some(c) => field.push(c),
                }
            };
            let field = if trim { field.trim() } else { field.as_str() };
            if !trim || !field.is_empty() {
                out.push(field.to_string());
            }
            if ended {
                return Ok(out);
            }
        }
    }
}

/// One command-line word as a value of the BeadSchema `ty`.
pub fn convert(ty: &Value, raw: &str, flag: &str) -> Result<Value, Refusal> {
    match ty["kind"].as_str().unwrap_or_default() {
        "scalar" => scalar(ty, raw, flag),
        "literal" => {
            if ty["value"].as_str() == Some(raw) {
                Ok(ty["value"].clone())
            } else {
                refuse(format!("{flag}: `{raw}` is not {}", ty["value"]))
            }
        }
        "union" => {
            let options = ty["options"].as_array().cloned().unwrap_or_default();
            if options.iter().all(|o| o["kind"] == "literal") {
                if let Some(o) = options.iter().find(|o| o["value"].as_str() == Some(raw)) {
                    return Ok(o["value"].clone());
                }
                let names: Vec<String> = options
                    .iter()
                    .map(|o| {
                        o["value"]
                            .as_str()
                            .map(str::to_string)
                            .unwrap_or_else(|| o["value"].to_string())
                    })
                    .collect();
                return refuse(format!(
                    "{flag}: `{raw}` is not one of: {}",
                    names.join(", ")
                ));
            }
            let mut last = Refusal(format!("{flag}: `{raw}` matches no option"));
            for o in &options {
                match convert(o, raw, flag) {
                    Ok(v) => return Ok(v),
                    Err(e) => last = e,
                }
            }
            Err(last)
        }
        "array" | "set" => convert_list(raw, flag, |s| convert(&ty["element"], s, flag)),
        "ref" => {
            if raw.is_empty() {
                refuse(format!("{flag}: an id is empty"))
            } else {
                // A bare CLI id becomes a Core ResourceRef, including in an array.
                Ok(json!({"id": raw}))
            }
        }
        "json-type" if inline_string(ty) && !raw.starts_with('"') => Ok(json!(raw)),
        "json-type" if is_cited(ty, "FieldPath") => Ok(field_path(raw)),
        "json-type" if is_cited(ty, "SortKey") => sort_key(raw, flag),
        _ => serde_json::from_str(raw).map_err(|_| {
            Refusal(format!(
                "{flag}: takes JSON, such as '{{\"key\": \"value\"}}'"
            ))
        }),
    }
}

/// Lower one body-relative sort shorthand.
pub fn sort_key(raw: &str, flag: &str) -> Result<Value, Refusal> {
    let (field, dir) = raw.split_once(':').unwrap_or((raw, ""));
    match dir {
        "" => Ok(json!({ "field": field_path(field) })),
        "asc" | "desc" => Ok(json!({ "field": field_path(field), "direction": dir })),
        _ => refuse(format!(
            "{flag}: `{raw}`: a sort key is `<field>` or `<field>:desc`"
        )),
    }
}

fn field_path(raw: &str) -> Value {
    let mut v = vec![Value::String("body".into())];
    v.extend(
        raw.split(['.', '/'])
            .filter(|s| !s.is_empty())
            .map(|s| Value::String(s.into())),
    );
    Value::Array(v)
}

fn scalar(ty: &Value, raw: &str, flag: &str) -> Result<Value, Refusal> {
    let c = &ty["constraints"];
    match ty["of"].as_str().unwrap_or_default() {
        "bool" => match raw {
            "true" => Ok(Value::Bool(true)),
            "false" => Ok(Value::Bool(false)),
            _ => refuse(format!("{flag}: `{raw}` is not true or false")),
        },
        "integer" => {
            let n: i64 = raw
                .parse()
                .map_err(|_| Refusal(format!("{flag}: `{raw}` is not an integer{}", range(c))))?;
            let f = n as f64;
            if c["minimum"].as_f64().is_some_and(|m| f < m)
                || c["maximum"].as_f64().is_some_and(|m| f > m)
            {
                return refuse(format!("{flag}: `{raw}` is out of range{}", range(c)));
            }
            Ok(json!(n))
        }
        "number" => {
            let n: f64 = raw
                .parse()
                .map_err(|_| Refusal(format!("{flag}: `{raw}` is not a number")))?;
            serde_json::Number::from_f64(n)
                .map(Value::Number)
                .ok_or_else(|| Refusal(format!("{flag}: `{raw}` is not a finite number")))
        }
        _ => {
            let s = match c["format"].as_str() {
                Some("date-time") => timestamp(raw).ok_or_else(|| {
                    Refusal(format!("{flag}: `{raw}` is not a time: write `2026-12-24`, `+2d`, `tomorrow`, or RFC 3339"))
                })?,
                Some("duration") => duration(raw).ok_or_else(|| {
                    Refusal(format!("{flag}: `{raw}` is not a duration: write `2h`, `30m`, `7d`, or ISO 8601 such as `PT2H`"))
                })?,
                _ => raw.to_string(),
            };
            let len = s.chars().count() as u64;
            if c["minLength"].as_u64().is_some_and(|m| len < m) {
                return refuse(format!(
                    "{flag}: `{raw}` is shorter than {}",
                    c["minLength"]
                ));
            }
            if c["maxLength"].as_u64().is_some_and(|m| len > m) {
                return refuse(format!("{flag}: `{raw}` is longer than {}", c["maxLength"]));
            }
            Ok(Value::String(s))
        }
    }
}

fn range(c: &Value) -> String {
    match (c["minimum"].as_f64(), c["maximum"].as_f64()) {
        (Some(a), Some(b)) => format!(" ({a} to {b})"),
        (Some(a), None) => format!(" (at least {a})"),
        (None, Some(b)) => format!(" (at most {b})"),
        _ => String::new(),
    }
}

/// A duration as ISO 8601: `30m` is `PT30M`, `2d` is `P2D`, `1w` is `P7D`; ISO 8601 passes.
pub fn duration(raw: &str) -> Option<String> {
    if raw.starts_with('P') {
        return Some(raw.to_string());
    }
    let unit = raw.chars().last()?;
    let n: u64 = raw[..raw.len() - unit.len_utf8()].trim().parse().ok()?;
    Some(match unit {
        's' => format!("PT{n}S"),
        'm' => format!("PT{n}M"),
        'h' => format!("PT{n}H"),
        'd' => format!("P{n}D"),
        'w' => format!("P{}D", n * 7),
        _ => return None,
    })
}

/// A time as RFC 3339 UTC: `+2d` (from now), `now`, `today`, `tomorrow`, a date, or RFC 3339.
pub fn timestamp(raw: &str) -> Option<String> {
    use time::format_description::well_known::Rfc3339;
    let now = time::OffsetDateTime::from_unix_timestamp(1767225600)
        .ok()?
        .replace_nanosecond(0)
        .ok()?;
    let fmt = |t: time::OffsetDateTime| t.format(&Rfc3339).ok();
    if let Some(rel) = raw.strip_prefix('+') {
        let unit = rel.chars().last()?;
        let n: i64 = rel[..rel.len() - 1].parse().ok()?;
        let d = match unit {
            'm' => time::Duration::minutes(n),
            'h' => time::Duration::hours(n),
            'd' => time::Duration::days(n),
            'w' => time::Duration::weeks(n),
            _ => return None,
        };
        return fmt(now + d);
    }
    let midnight = now.replace_time(time::Time::MIDNIGHT);
    match raw {
        "now" => return fmt(now),
        "today" => return fmt(midnight),
        "tomorrow" => return fmt(midnight + time::Duration::days(1)),
        _ => {}
    }
    let b = raw.as_bytes();
    if b.len() == 10
        && b[4] == b'-'
        && b[7] == b'-'
        && raw.chars().filter(char::is_ascii_digit).count() == 8
    {
        return Some(format!("{raw}T00:00:00Z"));
    }
    time::OffsetDateTime::parse(raw, &Rfc3339)
        .ok()
        .map(|_| raw.to_string())
}

#[cfg(test)]
mod tests {
    #[test]
    fn projected_numbers_refuse_nonfinite_and_overflow_before_dispatch() {
        let param = json!({"name":"ratio","required":false,"type":{"kind":"scalar","of":"number"}});
        let row = op("tools/measure", json!([param]), Value::Null);
        let catalog = Catalog::from_members(&json!([row])).unwrap();
        for raw in [
            "NaN",
            "-NaN",
            "+nan",
            "inf",
            "-Inf",
            "+Infinity",
            "-infinity",
            "1e309",
            "-1E+309",
            "2e308",
        ] {
            for flag in [format!("--ratio {raw}"), format!("--ratio={raw}")] {
                let err = catalog
                    .parse(&argv(&format!("measure {flag}")))
                    .unwrap_err();
                assert!(err.0.contains("--ratio"), "{flag}: {err:?}");
            }
        }
        for (raw, expected) in [
            ("-0.125", -0.125),
            ("0", 0.0),
            ("1e308", 1e308),
            ("-1e308", -1e308),
        ] {
            let call = catalog
                .parse(&argv(&format!("measure --ratio {raw}")))
                .unwrap();
            assert_eq!(call.arguments["ratio"].as_f64(), Some(expected));
        }
    }

    #[test]
    fn revision_guard_is_scalar_even_on_relocated_commands() {
        for name in ["update", "delete"] {
            let param = json!({"name":"ifRevision","type":{"kind":"scalar","of":"string"},
                "required":false,"metadata":{"extern":{"cli":{"flag":"if-revision"}}}});
            let mut row = op(&format!("example/{name}"), json!([param]), Value::Null);
            row["id"]["id"] = json!(format!("moved/{name}"));
            let c = Catalog::from_members(&json!([row])).unwrap();
            let parse = |tail: &str| c.parse(&argv(&format!("{name} {tail}")));
            assert!(!parse("").unwrap().arguments.contains_key("ifRevision"));
            assert_eq!(
                parse("--if-revision r1").unwrap().arguments["ifRevision"],
                "r1"
            );
            for left in ["--if-revision r1", "--if-revision=r1"] {
                for right in [
                    "--if-revision r1",
                    "--if-revision=r1",
                    "--if-revision r2",
                    "--if-revision=r2",
                ] {
                    let err = parse(&format!("{left} {right}")).unwrap_err();
                    assert!(err.0.contains("duplicate --if-revision"));
                }
            }
        }
        let labels = json!({"name":"ifRevision","required":false,"type":{"kind":"array",
            "element":{"kind":"scalar","of":"string"}}});
        let row = op("tools/collect", json!([labels]), Value::Null);
        let c = Catalog::from_members(&json!([row])).unwrap();
        let v = c
            .parse(&argv("collect --if-revision x --if-revision y,x"))
            .unwrap();
        assert_eq!(v.arguments["ifRevision"], json!(["x", "y", "x"]));
    }

    #[test]
    fn registered_update_never_treats_an_empty_guard_as_a_field_clear() {
        let row = op(
            "example/update",
            json!([
                {"name":"ifRevision","type":{"kind":"scalar","of":"string"},"required":false},
                {"name":"title","type":{"kind":"scalar","of":"string"},"required":false},
                {"name":"unset","type":{"kind":"array","element":{"kind":"any"}},"required":false}
            ]),
            Value::Null,
        );
        let mut c = Catalog::from_members(&json!([row]))
            .unwrap()
            .with_default_type(Some("Note".into()));
        c.registrations
            .entry(c.default_type.clone().unwrap())
            .or_default()
            .insert("update".into(), c.ops[0].path.clone());
        let clear = c.parse(&argv("update --title=")).unwrap();
        assert_eq!(clear.arguments["unset"], json!([["body", "title"]]));
        for args in [
            "update --if-revision=",
            "update --if-revision= --if-revision r2",
        ] {
            assert!(
                c.parse(&argv(args))
                    .unwrap_err()
                    .0
                    .contains("--if-revision")
            );
        }
    }

    #[test]
    fn reflected_boolean_switch_is_single_valued() {
        let param = json!({"name":"includeSystem","required":false,"default":false,
            "type":{"kind":"scalar","of":"bool"}});
        let row = op("tools/browse", json!([param]), Value::Null);
        let c = Catalog::from_members(&json!([row])).unwrap();
        let parse = |tail: &str| c.parse(&argv(&format!("browse {tail}")));
        assert!(!parse("").unwrap().arguments.contains_key("includeSystem"));
        assert_eq!(
            parse("--include-system").unwrap().arguments["includeSystem"],
            true
        );
        assert_eq!(
            parse("--include-system=false").unwrap().arguments["includeSystem"],
            false
        );
        for tail in [
            "--include-system --include-system",
            "--include-system=false --include-system",
            "--include-system --include-system=false",
        ] {
            assert!(
                parse(tail)
                    .unwrap_err()
                    .0
                    .contains("duplicate --include-system")
            );
        }
    }
    use super::*;

    fn op(path: &str, params: Value, metadata: Value) -> Value {
        json!({ "id": {"id": path}, "type": "operation", "body": { "memberName": path, "signature": { "parameters": params } }, "metadata": metadata })
    }

    #[test]
    fn asbuilt_commands_keep_installed_addresses_and_root_names() {
        let mut rows = vec![];
        for member in bdp_v0::operation_decls() {
            let mut row = op(&member.member_name, json!([]), Value::Null);
            row["id"]["id"] = json!(member.address.unwrap());
            row["body"]["packageAuthority"] = json!({"scope":"uri","id":"https://github.com/gastownhall/beads/blob/main/internal/httpapi/spec/openapi.v0.yaml"});
            rows.push(row);
        }
        let catalog = Catalog::from_members(&Value::Array(rows)).unwrap();
        let help = catalog.help(&["asbuilt".into()]).unwrap();
        for member in bdp_v0::operation_decls() {
            let command = dashed(&member.member_name);
            let root = catalog.commands[&vec![command.clone()]];
            assert_eq!(
                catalog.commands[&vec!["asbuilt".into(), command.clone()]],
                root
            );
            assert_eq!(catalog.ops[root].address, member.address.unwrap());
            assert!(help.contains(&format!("asbuilt {command}")));
        }
    }

    #[test]
    fn standard_commands_mount_by_authority_and_keep_installed_addresses() {
        for (package, member, command) in [
            ("core", "create", "create"),
            ("core", "update", "update"),
            ("core", "delete", "delete"),
            ("core", "show", "show"),
            ("stdlib", "query", "query"),
            ("stdlib", "deleteMany", "delete-many"),
            ("stdlib", "team/findAll", "team find-all"),
        ] {
            let mut row = op(member, json!([]), Value::Null);
            let address = format!("sys/packages/alternate/{member}");
            row["type"] = json!("Operation");
            row["id"]["id"] = json!(address);
            row["body"]["packageAuthority"] = json!({
                "scope":"uri", "id":format!("https://pkg.gastownhall.dev/{package}"), "rev":"r1"
            });
            for mount in [None, Some("custom")] {
                if let Some(m) = mount {
                    row["metadata"] = json!({"extern":{"cli":{"mount":m}}});
                }
                let c = Catalog::from_members(&json!([row])).unwrap();
                assert_eq!(c.listing()[0].0, command);
                let direct = c.parse(&argv(command)).unwrap();
                let qualified = format!("{} {command}", mount.unwrap_or("alternate"));
                assert_eq!(direct.address, address);
                assert_eq!(direct, c.parse(&argv(&qualified)).unwrap());
            }
        }
    }

    #[test]
    fn standard_roots_respect_explicit_commands_hidden_members_and_conflicts() {
        let mut row = op("list", json!([]), json!({"extern":{"cli":{"name":"list"}}}));
        row["type"] = json!("package/Operation");
        row["id"]["id"] = json!("sys/packages/core/list");
        row["body"]["packageAuthority"] =
            json!({"scope":"uri","id":"https://pkg.gastownhall.dev/core","rev":"r1"});
        let catalog = |m: &Value| Catalog::from_members(&json!([m])).unwrap();
        let c = catalog(&row);
        assert_eq!(c.listing(), vec![("list".into(), "core/list")]);
        assert_eq!(
            c.parse(&argv("core list")).unwrap(),
            c.parse(&argv("list")).unwrap()
        );
        let explicit = op(
            "app/list",
            json!([]),
            json!({"extern":{"cli":{"name":"list"}}}),
        );
        let c = Catalog::from_members(&json!([row, explicit])).unwrap();
        assert!(c.listing().contains(&("list".into(), "app/list")));
        let mut second = row.clone();
        second["id"]["id"] = json!("sys/packages/other/list");
        assert!(
            !Catalog::from_members(&json!([row, second]))
                .unwrap()
                .has_command("list")
        );
        for (pointer, value) in [
            (
                "/body/packageAuthority/id",
                json!("https://other.invalid/core"),
            ),
            ("/metadata/extern/cli", json!({"hidden":true})),
        ] {
            let mut other = row.clone();
            *other.pointer_mut(pointer).unwrap() = value;
            assert!(!catalog(&other).has_command("list"));
        }
    }

    fn argv(s: &str) -> Vec<String> {
        s.split_whitespace().map(str::to_string).collect()
    }

    #[test]
    fn required_connection_scopes_are_explicit_and_optional_ones_stay_absent() {
        let mut param = json!({"name":"scope","required":true,"type":{"kind":"union"},
            "metadata":{"lumen":{"type":"Scope"}}});
        let parse = |param: &Value| {
            let member = op("sample/read", json!([param]), Value::Null);
            Catalog::from_members(&json!([member]))
                .unwrap()
                .parse(&argv("read"))
        };
        assert_eq!(
            Value::Object(parse(&param).unwrap().arguments),
            json!({"scope":null})
        );
        param["metadata"] = Value::Null;
        param["type"] = json!({"kind":"json-type","id":"/$defs/Scope","jsonSchema":{
            "kind":"url","url":"https://github.com/gastownhall/bdp/specs/generated/schema/core.schema.json"}});
        assert_eq!(
            Value::Object(parse(&param).unwrap().arguments),
            json!({"scope":null})
        );
        param["required"] = json!(false);
        assert!(parse(&param).unwrap().arguments.is_empty());
        param["required"] = json!(true);
        param["type"]["jsonSchema"]["url"] = json!("https://example.org/domain.json");
        assert!(parse(&param).unwrap_err().to_string().contains("scope"));
    }

    #[test]
    fn flags_reads_stdin_only_lists_as_ordered_typed_lines() {
        let member = op(
            "sample/check",
            json!([
                {"name":"inputs","type":{"kind":"array","element":{"kind":"ref"}},
                 "metadata":{"extern":{"cli":{"source":{"stdin":true}}}}},
                {"name":"flags","type":{"kind":"scalar","of":"bool"}}
            ]),
            Value::Null,
        );
        let catalog = Catalog::from_members(&json!([member])).unwrap();
        let params = &catalog.ops[0].params;
        let mut args = Map::new();
        bind_stdin_lines(params, &mut args, || panic!("no flag")).unwrap();
        args.insert("flags".into(), json!(false));
        bind_stdin_lines(params, &mut args, || panic!("disabled")).unwrap();
        args.insert("flags".into(), json!(true));
        bind_stdin_lines(params, &mut args, || Ok("a\r\n b \n\na\n".into())).unwrap();
        assert_eq!(args["inputs"], json!([{"id":"a"},{"id":"b"},{"id":"a"}]));
    }

    #[test]
    fn surface_help_lists_only_visible_children_and_keeps_aliases_on_the_leaf() {
        let mut named = op(
            "sample/team/review",
            json!([
                {"name":"internal","type":{"kind":"ref"},"metadata":{"extern":{"cli":{"hidden":true,"positional":0}}}},
                {"name":"status","type":{"kind":"union","options":[
                    {"kind":"literal","value":"open"},{"kind":"literal","value":"closed"}
                ]},"metadata":{"extern":{"cli":{"default":"open"}}}}
            ]),
            json!({"extern":{"cli":{"aliases":["/team/check"]}}}),
        );
        named["body"]["about"] = json!("Review a team. More detail.");
        let hidden = op(
            "sample/private/doWork",
            json!([]),
            json!({"extern":{"cli":{"hidden":true}}}),
        );
        let nested = op("sample/team/sub/deep", json!([]), Value::Null);
        let c = Catalog::from_members(&json!([named, hidden, nested])).unwrap();
        let root = c.surface_help(&[]).unwrap();
        assert!(root.contains("team") && !root.contains("private") && !root.contains("review"));
        let group = c.surface_help(&argv("team")).unwrap();
        assert!(group.contains("Review a team.") && group.contains("sub"));
        assert!(
            !group.contains("More detail") && !group.contains("check") && !group.contains("deep")
        );
        let leaf = c.surface_help(&argv("team check")).unwrap();
        assert!(leaf.contains("team review, team check") && leaf.contains("More detail."));
        assert!(leaf.contains("open, closed") && leaf.contains("default \"open\""));
        assert!(!leaf.contains("internal"));
        for help in [root, group, leaf] {
            assert!(help.contains("-R, --remote <TARGET>"));
            assert!(!help.contains("--scope"));
        }
    }

    #[test]
    fn mode_inputs_are_required_only_in_the_selected_mode() {
        let base = op("sample/load", json!([]), Value::Null);
        let mode = op(
            "sample/loadBatch",
            json!([{
                "name":"payload", "type":{"kind":"record"}, "required":true,
                "metadata":{"extern":{"cli":{"source":{"file":"batch","stdin":true}}}}
            }]),
            json!({"extern":{"cli":{"modeOf":{"of":"sample/load","flag":"batch"}}}}),
        );
        let c = Catalog::from_members(&json!([base, mode])).unwrap();
        let help = c.surface_help(&argv("load")).unwrap();
        assert!(help.contains("--batch <file>") && help.contains("standard input"));
        assert!(!help.contains("(required)"));
        let help = c.surface_help(&argv("load --batch")).unwrap();
        assert!(help.contains("bdp asdesired load --batch") && help.contains("(required)"));
    }

    #[test]
    fn lumen_reference_lists_combine_positional_and_repeated_flags() {
        let c = Catalog::from_members(&json!([
            op("pkg/link", json!([{"name":"refs","type":{"kind":"json-type"},
                "metadata":{"lumen":{"type":"[ResourceRef]"},"extern":{"cli":{"positional":0,"flag":"refs"}}}}]), Value::Null)
        ])).unwrap();
        let call = c
            .parse(&argv("link a b --refs c,d --refs //there/e@r"))
            .unwrap();
        assert_eq!(
            call.arguments["refs"],
            json!([{"id":"a"},{"id":"b"},{"id":"c"},{"id":"d"},{"id":"//there/e@r"}])
        );
    }

    #[test]
    fn a_command_is_derived_from_the_path_without_its_package() {
        assert_eq!(
            derived_words("issue/gate/addWaiter"),
            ["gate", "add-waiter"]
        );
        assert_eq!(derived_words("stdlib/label/listAll"), ["label", "list-all"]);
        assert_eq!(dashed("getUrl"), "get-url");
    }

    #[test]
    fn name_and_aliases_override_and_modes_have_no_command() {
        let c = Catalog::from_members(&json!([
            op("pkg/doThing", json!([]), json!({"extern": {"cli": {"name": "do", "aliases": ["/again/do"]}}})),
            op("pkg/other", json!([{"name": "r", "type": {"kind": "ref"}, "required": true, "metadata": {"extern": {"cli": {"positional": 0}}}}]),
               json!({"extern": {"cli": {"modeOf": {"of": "pkg/doThing", "flag": "other"}}}})),
        ]))
        .unwrap();
        assert_eq!(c.listing(), [("do".to_string(), "pkg/doThing")]);
        assert_eq!(c.parse(&argv("again do")).unwrap().path, "pkg/doThing");
        let m = c.parse(&argv("do x --other")).unwrap();
        assert_eq!(
            (m.path.as_str(), &m.arguments),
            (
                "pkg/other",
                &json!({"r": {"id":"x"}}).as_object().unwrap().clone()
            )
        );
        assert!(
            c.parse(&argv("other x")).is_err(),
            "a mode has no command of its own"
        );
    }

    #[test]
    fn named_selector_and_explicit_read_flags_share_one_argument() {
        let members = json!([
            op("demo/search", json!([
                {"name":"select","type":{"kind":"record","properties":[],"open":false}},
                {"name":"where","type":{"kind":"d-u","arms":[]},
                 "metadata":{"extern":{"cli":{"filters":{"from":"demo/Item"}}}}}
            ]), Value::Null),
            {"type":"beadtype","body":{"memberName":"demo/Item"},
             "metadata":{"extern":{"cli":{"selectors":[
                 {"flag":"brief","selector":{"omit":["/body/detail"]}}
             ]}}}}
        ]);
        let c = Catalog::from_members(&members).unwrap();
        assert!(c.help(&argv("search")).unwrap().contains("--brief"));
        let call = c
            .parse(&argv("search --brief --omit /body/notes --expand author"))
            .unwrap();
        assert_eq!(
            call.arguments["select"],
            json!({"omit":["/body/detail","/body/notes"],"expand":["author"]})
        );
        assert!(c.parse(&argv("search --brief=false")).is_err());
    }

    #[test]
    fn relative_member_names_use_the_binding_and_preserve_absolute_aliases() {
        let mut member = op(
            "gate/addWaiter",
            json!([]),
            json!({"extern":{"cli":{
                "mount":"/work/items", "aliases":["/wait"]
            }}}),
        );
        member["id"]["id"] = json!("/sys/packages/demo/gate/addWaiter");
        let c = Catalog::from_members(&json!([member])).unwrap();
        assert_eq!(
            c.listing(),
            [("work items gate add-waiter".into(), "demo/gate/addWaiter")]
        );
        for spelling in ["work items gate add-waiter", "wait"] {
            assert_eq!(
                c.parse(&argv(spelling)).unwrap().address,
                "/sys/packages/demo/gate/addWaiter"
            );
        }
    }

    #[test]
    fn mode_names_and_duplicate_mode_flags_are_rejected() {
        let hints = json!({"extern":{"cli":{"modeOf":{"of":"a/find","flag":"all"}}}});
        let mut members = json!([
            op("a/find", json!([]), Value::Null),
            op("a/all", json!([]), hints.clone()),
            op("a/other", json!([]), hints)
        ]);
        assert!(
            Catalog::from_members(&members)
                .unwrap_err()
                .0
                .contains("--all on a/find")
        );
        members.as_array_mut().unwrap().pop();
        let c = Catalog::from_members(&members).unwrap();
        assert_eq!(c.parse(&argv("find --all")).unwrap().path, "a/all");
        assert!(c.surface_help(&argv("find")).unwrap().contains("--all"));
        for flag in ["output-mode", "output-format", "request-metadata"] {
            let mut bad = members.clone();
            bad[1]["metadata"]["extern"]["cli"]["modeOf"]["flag"] = json!(flag);
            assert!(Catalog::from_members(&bad).unwrap_err().0.contains(flag));
        }
        members[1]["metadata"]["extern"]["cli"]["name"] = json!("listed");
        assert!(
            Catalog::from_members(&members)
                .unwrap_err()
                .0
                .contains("command name")
        );
    }

    #[test]
    fn two_operations_on_one_command_fail_the_catalog() {
        let e = Catalog::from_members(&json!([
            op("a/x", json!([]), json!(null)),
            op("b/x", json!([]), json!(null))
        ]))
        .unwrap_err();
        assert!(e.0.contains("both a/x and b/x"), "{e}");
    }

    #[test]
    fn a_flag_from_two_places_is_refused() {
        let c = Catalog::from_members(&json!([op(
            "p/x",
            json!([
                {"name": "a", "type": {"kind": "scalar", "of": "string"}, "metadata": {"extern": {"cli": {"flag": "same"}}}},
                {"name": "b", "type": {"kind": "scalar", "of": "string"}, "metadata": {"extern": {"cli": {"aliases": ["same"]}}}}
            ]),
            json!(null)
        )]))
        .unwrap();
        assert!(c.parse(&argv("x")).unwrap_err().0.contains("--same twice"));
    }

    #[test]
    fn projected_flags_cannot_capture_format_controls() {
        for flag in ["output-mode", "output-format", "request-metadata"] {
            for (name, hints) in [
                ("value", json!({"flag":flag, "short":"x"})),
                ("value", json!({"aliases":[flag], "short":"x"})),
                (flag, json!({"short":"x"})),
            ] {
                let c = Catalog::from_members(&json!([op(
                    "p/x",
                    json!([{
                        "name":name, "type":{"kind":"scalar","of":"string"},
                        "metadata":{"extern":{"cli":hints}}
                    }]),
                    Value::Null
                )]))
                .unwrap();
                assert!(c.parse(&argv("x -x data")).unwrap_err().0.contains(flag));
                assert!(
                    c.parse(&argv(&format!("x --{flag} data")))
                        .unwrap_err()
                        .0
                        .contains(flag)
                );
                assert!(c.surface_help(&argv("x")).unwrap_err().0.contains(flag));
            }
        }
    }

    #[test]
    fn a_short_two_flags_claim_is_refused_only_when_used() {
        let c = Catalog::from_members(&json!([op(
            "p/x",
            json!([
                {"name": "a", "type": {"kind": "scalar", "of": "string"}, "metadata": {"extern": {"cli": {"short": "s"}}}},
                {"name": "b", "type": {"kind": "scalar", "of": "string"}, "metadata": {"extern": {"cli": {"short": "s"}}}}
            ]),
            json!(null)
        )]))
        .unwrap();
        assert!(c.parse(&argv("x --a 1")).is_ok());
        let e = c.parse(&argv("x -s 1")).unwrap_err();
        assert!(
            e.0.contains("-s is ambiguous") && e.0.contains("--a and --b"),
            "{e}"
        );
    }

    /// asdesired "Array arguments at the CLI": CSV quoting in one argument.
    #[test]
    fn comma_lists_take_csv_quoting() {
        let ok = |raw: &str| csv_list(raw).unwrap();
        assert_eq!(ok(r#""x,y",z"#), ["x,y", "z"]);
        assert_eq!(ok("a, b,,c,"), ["a", "b", "c"]);
        assert_eq!(ok(r#""say ""hi""",b"#), [r#"say "hi""#, "b"]);
        assert_eq!(ok(r#""""#), [""]);
        assert!(ok("").is_empty());
        assert!(csv_list(r#""open"#).is_err());
        assert!(csv_list(r#""a"b"#).is_err());
        assert!(csv_list(r#"a"b"#).is_err());
    }

    #[test]
    fn values_follow_the_schema() {
        let inline = |v: Value| json!({"kind":"json-type","jsonSchema":{"kind":"inline","text":v.to_string()}});
        let mode = inline(
            json!({"$ref":"#/$defs/Mode","$defs":{"Mode":{"anyOf":[{"const":"lexical"},{"const":"semantic"}]}}}),
        );
        assert_eq!(
            convert(&mode, "lexical", "--mode").unwrap(),
            json!("lexical")
        );
        assert_eq!(
            convert(&inline(json!({"type":"string"})), "false", "--text").unwrap(),
            json!("false")
        );
        assert!(!inline_string(&inline(json!({"$ref":"#"}))));
        assert!(!inline_string(&inline(
            json!({"anyOf":[{"const":"out"},{"const":false}]})
        )));
        let int =
            json!({"kind": "scalar", "of": "integer", "constraints": {"minimum": 0, "maximum": 4}});
        assert_eq!(convert(&int, "3", "-p").unwrap(), json!(3));
        assert!(convert(&int, "7", "-p").is_err());
        assert!(convert(&int, "high", "-p").is_err());
        let e = json!({"kind": "union", "options": [{"kind": "literal", "value": "a"}, {"kind": "literal", "value": "b"}]});
        assert_eq!(convert(&e, "b", "-t").unwrap(), json!("b"));
        assert!(
            convert(&e, "c", "-t")
                .unwrap_err()
                .0
                .contains("one of: a, b")
        );
        let arr = json!({"kind": "array", "element": {"kind": "scalar", "of": "string"}});
        assert_eq!(convert(&arr, "x,y", "-l").unwrap(), json!(["x", "y"]));
        assert_eq!(duration("30m").as_deref(), Some("PT30M"));
        assert_eq!(
            timestamp("2026-12-24").as_deref(),
            Some("2026-12-24T00:00:00Z")
        );
        let fp = json!({"kind": "json-type", "jsonSchema": {"kind": "url", "url": "u"}, "id": "#/$defs/FieldPath"});
        assert_eq!(
            convert(&fp, "status", "--group-by").unwrap(),
            json!(["body", "status"])
        );
    }
}

mod published;
