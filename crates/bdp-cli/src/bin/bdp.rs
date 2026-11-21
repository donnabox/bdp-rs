// `bdp` — the canonical Beads Protocol CLI: a generic, discovery-driven rep<T> HTTP client.
//
// Two layers, one coherent command tree (clap builder):
//   * GENERIC verbs — the core BDP primitives over the rep<T> envelope: connect, scope-inspect,
//     create, show, list, update, delete, call. These work against ANY rep<T> backend.
//   * TYPED pack commands — generated AT RUNTIME from the backend's discovery
//     (`GET /sys/capabilities` → `packs`): per-type property flags with CLI hints and per-operation
//     signatures. So `bdp issue create "<title>" --priority 1 -a alice` and `bdp issue claim <ref>`
//     and `bdp issue dep add <source> <target>` exist only because the connected service advertises
//     the Issue pack — the CLI hardcodes NO pack. (Lydia-pinned discovery-signatures contract.)
//
// Connection: `--scope <uri>` › `$BDP_SCOPE` › saved default (`bdp connect <uri>`) › localhost:8787.

use std::io::Write as _;

use anyhow::{anyhow, bail, Context, Result};
use clap::{Arg, ArgAction, ArgMatches, Command};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use bdp_protocol::http::{self, Outgoing};

const DEFAULT_SERVER: &str = "http://127.0.0.1:8787";

// Build-time codegen from catalog.json (see build.rs): GENERATED_PACK_VERSIONS / GENERATED_OP_PATHS
// / GENERATED_CREATE_TYPES. Validated at build time; a renderer-contract test keeps them in step
// with the runtime bootstrap.
#[allow(dead_code, non_snake_case)]
mod generated {
    include!(concat!(env!("OUT_DIR"), "/catalog_gen.rs"));
}

// =============================================================================
// Discovery catalog DTOs (client-side mirror of what /sys/capabilities serves)
// =============================================================================

#[derive(Debug, Clone, Deserialize)]
struct Discovery {
    #[serde(default)]
    packs: Vec<Pack>,
    /// Scope-level deployment default create type (decision B) — a runtime fact from discovery, not
    /// a pack hint. Absent offline (the static catalog carries only `packs`).
    #[serde(rename = "defaultType", default)]
    default_type: Option<String>,
    /// The scope's primitive capabilities — read to gate `--expand` (needs server-side selectors).
    #[serde(default)]
    capabilities: Vec<Value>,
}

/// Does the scope advertise server-side selector (projection) support on any read primitive?
fn selector_supported(caps: &[Value]) -> bool {
    caps.iter().any(|c| c.as_object()
        .map(|o| o.values().any(|v| v.get("selector").and_then(Value::as_bool).unwrap_or(false)))
        .unwrap_or(false))
}

#[derive(Debug, Clone, Deserialize)]
struct Pack {
    name: String,
    #[serde(default)]
    version: Option<String>,
    #[serde(default)]
    cli: PackCli,
    #[serde(default)]
    types: Vec<TypeDesc>,
    #[serde(default)]
    operations: Vec<OpDesc>,
}

#[derive(Debug, Clone, Deserialize)]
struct PackCli {
    /// Where the pack's commands mount: "/" = top-level (flat), else a prefix (default = pack name).
    mount: Option<String>,
}
impl Default for PackCli {
    fn default() -> Self { PackCli { mount: None } }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct TypeDesc {
    r#type: String,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    extends: Option<String>,
    #[serde(rename = "abstract", default)]
    is_abstract: bool,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    summary: Option<String>,
    #[serde(rename = "edgeFlags", default, skip_serializing_if = "Vec::is_empty")]
    edges: Vec<EdgeDesc>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    properties: Vec<PropDesc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct EdgeDesc {
    flag: String,
    #[serde(default)]
    summary: String,
    op: String,
    #[serde(rename = "self")]
    self_: String,
    other: String,
    #[serde(default)]
    args: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PropDesc {
    name: String,
    #[serde(rename = "type", default)]
    r#type: String,
    #[serde(default)]
    required: bool,
    /// A derived/computed member (read-only) — never a create/update flag; used for output shaping.
    #[serde(default, skip_serializing_if = "is_false")]
    computed: bool,
    #[serde(default, skip_serializing_if = "CliHints::is_empty")]
    cli: CliHints,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct CliHints {
    #[serde(skip_serializing_if = "Option::is_none")]
    alias: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    positional: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    default: Option<Value>,
}

impl CliHints {
    fn is_empty(&self) -> bool {
        self.alias.is_none() && self.positional.is_none() && self.default.is_none()
    }
}

#[derive(Debug, Clone, Deserialize)]
struct OpDesc {
    path: String,
    #[serde(default)]
    cli: OpCli,
    #[serde(default)]
    summary: String,
    #[serde(default)]
    parameters: Vec<ParamDesc>,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct OpCli {
    /// The command name; spaces nest (`"dep add"` → `bdp dep add`). Default: path minus pack prefix.
    name: Option<String>,
}

impl Pack {
    /// The command path prefix this pack mounts under: [] for "/", else the mount/pack-name split.
    fn mount_prefix(&self) -> Vec<String> {
        match self.cli.mount.as_deref() {
            Some("/") => vec![],
            Some(m) => m.split('/').filter(|s| !s.is_empty()).map(String::from).collect(),
            None => vec![self.name.clone()],
        }
    }
}

impl OpDesc {
    /// The command-path segments for this op (its `cli.name` split on spaces, or the path minus the
    /// first segment).
    fn verb_segments(&self) -> Vec<String> {
        match &self.cli.name {
            Some(n) => n.split(' ').filter(|s| !s.is_empty()).map(String::from).collect(),
            None => self.path.split('/').skip(1).map(String::from).collect(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
struct ParamDesc {
    name: String,
    #[serde(rename = "type", default)]
    r#type: String,
    #[serde(default)]
    required: bool,
    #[serde(default)]
    cli: CliHints,
}

/// Leak a dynamically-built string to `&'static str` for clap's builder (clap needs `'static`
/// names/help; these live for the whole process anyway).
fn leak(s: String) -> &'static str {
    Box::leak(s.into_boxed_str())
}

// =============================================================================
// main — assemble the command tree (static + discovered), parse, dispatch
// =============================================================================

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let argv: Vec<String> = std::env::args().collect();
    // Resolve the scope from argv/$BDP_SCOPE/saved-default BEFORE building the tree, so the
    // discovered pack commands appear in `--help` too.
    let server = preresolve_server(&argv);
    let (packs, scope_default, selector_cap) = fetch_catalog(&server).await; // best-effort; static fallback offline

    let cmd = build_cli(&packs);
    let matches = cmd.get_matches_from(&argv);

    if let Err(e) = dispatch(&matches, &packs, scope_default.as_deref(), selector_cap).await {
        eprintln!("bdp: {e:#}");
        std::process::exit(1);
    }
}

fn build_cli(packs: &[Pack]) -> Command {
    let mut cmd = Command::new("bdp")
        .version(env!("CARGO_PKG_VERSION"))
        .about("Beads Protocol CLI — generic rep<T> verbs + typed commands discovered from the service")
        .arg_required_else_help(true)
        .subcommand_required(true)
        // ---- universal flags (bdp-cli.md §2): layered on EVERY command, generic and typed alike.
        .arg(Arg::new("scope").long("scope").global(true)
            .help("Target scope URI. Overrides $BDP_SCOPE / the saved default"))
        .arg(Arg::new("output-mode").long("output-mode").global(true).value_parser(["json", "raw", "text"])
            .help("json = pretty (default) · raw = compact · text = shape-aware (list→table, singleton→property view). (jsonl/ids deferred)"))
        .arg(Arg::new("raw").long("raw").global(true).action(ArgAction::SetTrue).help("Shortcut for --output-mode raw"))
        .arg(Arg::new("principal").long("principal").global(true).help("Acting principal id (rides in a write/call's provenance)"))
        .arg(Arg::new("include").long("include").global(true).action(ArgAction::Append).value_name("PTR").help("Projection: keep only these JSON-pointer subtrees (repeatable)"))
        .arg(Arg::new("omit").long("omit").global(true).action(ArgAction::Append).value_name("PTR").help("Projection: drop these subtrees (repeatable)"))
        .arg(Arg::new("expand").long("expand").global(true).action(ArgAction::Append).value_name("NAME").help("Projection: inline a named ref instead of leaving it a ref (repeatable)"))
        .arg(Arg::new("select").long("select").global(true).help("Projection shorthand (lowers to include/omit/expand)"))
        .arg(Arg::new("if-revision").long("if-revision").global(true).help("Optimistic-concurrency guard (If-Match) on a write"));

    // ---- generic verbs (the universal BDP primitives; create is unified below) ----
    cmd = cmd
        .subcommand(Command::new("connect").about("Save a default backend after reading its discovery")
            .arg(Arg::new("url").help("Backend base URL to save (omit to show current)"))
            .arg(Arg::new("clear").long("clear").action(ArgAction::SetTrue).help("Forget the saved default")))
        // §7 introspection: `scope` is the discovery doc (raw resources at /sys/capabilities, NOT a
        // rep); `type`/`pack` are convenience wrappers over the TypeDef/PackageDef descriptors.
        .subcommand(Command::new("scope")
            .about("scope — the discovery document (capabilities + packs); GET /sys/capabilities"))
        .subcommand(Command::new("type").about("type — inspect the scope's TypeDef graph (wrapper over show/list)")
            .subcommand_required(true).arg_required_else_help(true)
            .subcommand(Command::new("list").about("the full type graph the scope advertises"))
            .subcommand(Command::new("show").about("one type's descriptor (properties, extends, abstract, edges)")
                .arg(Arg::new("type").required(true).help("Type path, e.g. issue/bug"))))
        .subcommand(Command::new("pack").about("pack — inspect the scope's PackageDef set (wrapper over show/list)")
            .subcommand_required(true).arg_required_else_help(true)
            .subcommand(Command::new("list").about("the packs the scope advertises (name, version, mount)"))
            .subcommand(Command::new("show").about("one pack's descriptor (its types + operations)")
                .arg(Arg::new("pack").required(true).help("Pack name, e.g. issue"))))
        // §8 aliases — a human name bound to a resource ref.
        .subcommand(Command::new("alias").about("alias — bind a human name to a resource ref")
            .subcommand_required(true).arg_required_else_help(true)
            .subcommand(Command::new("set").about("create or update a binding")
                .arg(Arg::new("name").required(true)).arg(Arg::new("target").required(true)))
            .subcommand(Command::new("unset").about("remove a binding (the target is untouched)")
                .arg(Arg::new("name").required(true)))
            .subcommand(Command::new("resolve").about("the resource a name points at")
                .arg(Arg::new("name").required(true)))
            .subcommand(Command::new("isalias").about("whether NAME is an alias (vs a raw id)")
                .arg(Arg::new("name").required(true))))
        .subcommand(Command::new("show").about("show — read a resource (GET /<id>)")
            .arg(Arg::new("reference").required(true))
            .arg(Arg::new("revision").long("revision")))
        .subcommand(Command::new("list").about("list — a source<Resource> Page {items, cursor, head}")
            .arg(Arg::new("type").long("type"))
            .arg(Arg::new("where").long("where").action(ArgAction::Append).value_name("K=V"))
            .arg(Arg::new("has").long("has").action(ArgAction::Append))
            .arg(Arg::new("limit").long("limit"))
            .arg(Arg::new("cursor").long("cursor").help("resume after this Page cursor")))
        .subcommand(Command::new("delete").about("delete — retire a resource (needs --force)")
            .arg(Arg::new("reference").required(true))
            .arg(Arg::new("force").long("force").action(ArgAction::SetTrue)))
        .subcommand(Command::new("call").about("call — invoke an operation by path (POST /<name>:call)")
            .arg(Arg::new("name").required(true).help("Operation path, e.g. issue/claim"))
            .arg(Arg::new("arguments").long("arguments").default_value("{}").help("One JSON object {name: value}"))
            .arg(Arg::new("async").long("async").action(ArgAction::SetTrue)))
        // ---- the remaining core primitives (client senders; a scope 501s/omits what it doesn't offer).
        //      Route table pinned by Lydia (core.lumen §3, commit 30/N): /sys/* = system RESOURCES
        //      (get-addressed), /bdp/* = protocol OPERATIONS, :verb = action on a target, /sub = projection.
        .subcommand(Command::new("put").about("put — create-or-replace a resource at an id (PUT /<id>)")
            .arg(Arg::new("reference").required(true))
            .arg(Arg::new("type").long("type").required(true).help("Resource type path, e.g. issue/bug"))
            .arg(Arg::new("body").long("body").default_value("{}").help("Body JSON"))
            .arg(Arg::new("authority").long("authority").help("Authority ref JSON, e.g. {\"id\":\"pkg/x\"}"))
            .arg(Arg::new("metadata").long("metadata").help("Metadata JSON")))
        .subcommand(Command::new("revisions")
            .about("revisions — a resource's revision history (GET /<id>:revisions → Page)")
            .arg(Arg::new("reference").required(true))
            .arg(Arg::new("limit").long("limit"))
            .arg(Arg::new("cursor").long("cursor").help("resume after this Page cursor")))
        .subcommand(Command::new("pull").about("pull — read a Channel/changefeed (GET /<channel>; default sys/changes)")
            .arg(Arg::new("channel").help("Channel id (default: sys/changes)"))
            .arg(Arg::new("after").long("after").help("resume after this cursor"))
            .arg(Arg::new("from").long("from").help("fresh ordinal (xor --after)"))
            .arg(Arg::new("format").long("format").value_parser(["json", "jsonl", "sse"]).default_value("json")))
        .subcommand(Command::new("cancel").about("cancel — cancel an async call (POST /<asyncResultId>:cancel)")
            .arg(Arg::new("reference").required(true).help("AsyncResult id — the Location a 202 async call returned")))
        .subcommand(Command::new("push").about("push — append events to a sink Channel (POST /<channel>, JSONL body)")
            .arg(Arg::new("channel").required(true).help("Target Channel id"))
            .arg(Arg::new("file").long("file").help("Path to a JSONL file (else --data, else stdin)"))
            .arg(Arg::new("data").long("data").help("Inline JSONL string")))
        .subcommand(Command::new("export").about("export — a JSONL snapshot (GET /bdp/export)")
            .arg(Arg::new("type").long("type"))
            .arg(Arg::new("where").long("where").action(ArgAction::Append).value_name("K=V"))
            .arg(Arg::new("has").long("has").action(ArgAction::Append))
            .arg(Arg::new("revisions").long("revisions").action(ArgAction::SetTrue).help("emit every revision, not just current")))
        .subcommand(Command::new("import").about("import — replay a JSONL record stream (POST /bdp/import)")
            .arg(Arg::new("file").long("file").help("Path to a JSONL export file (else --data, else stdin)"))
            .arg(Arg::new("data").long("data").help("Inline JSONL string"))
            .arg(Arg::new("strategy").long("strategy").value_parser(["set-current", "history-restore"]).default_value("set-current")));

    // unified `create` + `update` — typed from the "/"-mounted pack's base type (if any), else generic.
    cmd = cmd.subcommand(create_cmd(root_pack_base(packs)));
    cmd = cmd.subcommand(update_cmd(root_pack_base(packs)));

    // ---- typed pack commands, placed per `cli.mount` ----
    for pack in packs {
        let prefix = pack.mount_prefix();
        let nodes = pack_op_nodes(pack);
        if prefix.is_empty() {
            for n in nodes { cmd = cmd.subcommand(n); } // flat (mount "/")
        } else {
            // nest under the prefix (one level — e.g. mount "issue")
            let mut group = Command::new(leak(prefix.join(" "))).about(leak(format!("The '{}' pack", pack.name)))
                .subcommand_required(true).arg_required_else_help(true);
            if let Some(base) = pack.types.iter().find(|t| t.r#type == pack.name) {
                group = group.subcommand(create_cmd(Some((pack, base))));
                group = group.subcommand(update_cmd(Some((pack, base))));
            }
            for n in nodes { group = group.subcommand(n); }
            cmd = cmd.subcommand(group);
        }
    }
    cmd
}

/// The "/"-mounted pack and its base type, if a pack mounts flat (so `create` is typed at root).
fn root_pack_base(packs: &[Pack]) -> Option<(&Pack, &TypeDesc)> {
    packs.iter().filter(|p| p.mount_prefix().is_empty())
        .find_map(|p| p.types.iter().find(|t| t.r#type == p.name).map(|t| (p, t)))
}

/// `create` (bdp-cli.md §6, 40/N) — INITIALIZERS only: the /body + /metadata key-setters that build
/// a fresh resource. The mutators (replace/unset/patch/raw --patch) are update-only (they presume
/// existing state) and are NOT offered here. Typed `--<prop>` flags are sugar over `--set-property`.
fn create_cmd(base: Option<(&Pack, &TypeDesc)>) -> Command {
    let mut c = Command::new("create").about("create — admit a new resource (initializers)")
        .arg(Arg::new("type").long("type").help("Explicit resource type path (overrides the typed default)"))
        .arg(Arg::new("kind").long("kind").help("Concrete subtype leaf (e.g. bug)"))
        .arg(Arg::new("id").long("id").help("Exact caller-proposed id"))
        .arg(Arg::new("properties").long("properties").value_name("JSON").help("Body object — merge-set its keys"))
        .arg(Arg::new("set-property").long("set-property").action(ArgAction::Append).value_name("K=V").help("Set /body/<k>"))
        .arg(Arg::new("metadata").long("metadata").value_name("JSON").help("Metadata object — merge-set its keys"))
        .arg(Arg::new("set-metadata").long("set-metadata").action(ArgAction::Append).value_name("K=V").help("Set /metadata/<k>"));
    if let Some((_, base)) = base {
        for p in base.properties.iter().filter(|p| !p.computed) {
            c = c.arg(prop_arg(p));
        }
        // cli.edge sugar — a repeatable flag per edge descriptor (e.g. --blocks, --blocked-by).
        for e in &base.edges {
            let flag: &'static str = leak(e.flag.clone());
            c = c.arg(Arg::new(flag).long(flag).action(ArgAction::Append).value_name("REF").help(leak(e.summary.clone())));
        }
    }
    c
}

/// `update` (bdp-cli.md §6, 40/N) — the full 5+5 write-modifier surface, all lowering to ONE
/// root-addressed JSON-Patch. Per sub-tree (/body, /metadata, independent): the KEY ops (typed
/// `--<prop>` / `--set-*` / `--unset-*` / merge-set `--properties`/`--metadata`) compose (an
/// overlapping key is refused); the WHOLE-tree ops (`--replace-*`, `--patch-*`) are each exclusive
/// with every other modifier on that sub-tree. Raw `--patch` is a root-addressed escape hatch
/// (reaches `/type`/`/authority`) and is exclusive with all structured modifiers.
fn update_cmd(base: Option<(&Pack, &TypeDesc)>) -> Command {
    let mut c = Command::new("update").about("update — the 5+5 write modifiers → one root-addressed patch")
        .arg(Arg::new("reference").required(true))
        // /body sub-tree
        .arg(Arg::new("properties").long("properties").value_name("JSON").help("/body: merge-set the object's keys"))
        .arg(Arg::new("replace-properties").long("replace-properties").value_name("JSON").help("/body: replace the whole body (exclusive on /body)"))
        .arg(Arg::new("set-property").long("set-property").action(ArgAction::Append).value_name("K=V").help("/body: set /body/<k>"))
        .arg(Arg::new("unset-property").long("unset-property").action(ArgAction::Append).value_name("K").help("/body: remove /body/<k>"))
        .arg(Arg::new("patch-properties").long("patch-properties").value_name("JSON").help("/body: JSON-Patch rebased under /body (exclusive on /body)"))
        // /metadata sub-tree (the mirror)
        .arg(Arg::new("metadata").long("metadata").value_name("JSON").help("/metadata: merge-set the object's keys"))
        .arg(Arg::new("replace-metadata").long("replace-metadata").value_name("JSON").help("/metadata: replace the whole record (exclusive on /metadata)"))
        .arg(Arg::new("set-metadata").long("set-metadata").action(ArgAction::Append).value_name("K=V").help("/metadata: set /metadata/<k>"))
        .arg(Arg::new("unset-metadata").long("unset-metadata").action(ArgAction::Append).value_name("K").help("/metadata: remove /metadata/<k>"))
        .arg(Arg::new("patch-metadata").long("patch-metadata").value_name("JSON").help("/metadata: JSON-Patch rebased under /metadata (exclusive on /metadata)"))
        // raw escape hatch — the whole rep (reaches /type, /authority); exclusive with all the above.
        .arg(Arg::new("patch").long("patch").value_name("JSON").help("raw root-addressed JSON-Patch over the whole rep (exclusive with all structured modifiers)"))
        // CAS guards (41/N) — PREPENDED `test` ops; compose with every modifier, NOT subject to the
        // whole-tree exclusivity; a mismatch refuses the write (`expectation-mismatch`).
        .arg(Arg::new("expect-property").long("expect-property").action(ArgAction::Append).value_name("F=V").help("CAS: require /body/<field> == value before writing (repeatable)"))
        .arg(Arg::new("expect-metadata").long("expect-metadata").action(ArgAction::Append).value_name("K=V").help("CAS: require /metadata/<key> == value before writing (repeatable)"));
    if let Some((_, base)) = base {
        for p in base.properties.iter().filter(|p| !p.computed) {
            c = c.arg(prop_arg_optional(p));
        }
    }
    c
}

/// A property flag for `update`: always an optional `--<name>` (never positional/required/defaulted,
/// since an update is partial), keeping the short-alias from the pack's cli hint.
fn prop_arg_optional(p: &PropDesc) -> Arg {
    let name: &'static str = leak(p.name.clone());
    let mut a = Arg::new(name).long(name);
    if let Some(al) = &p.cli.alias {
        if let Some(ch) = al.chars().next() { a = a.short(ch); }
    }
    a.help(leak(format!("set {} ({})", p.name, p.r#type)))
}

/// A clap Arg for a type property, honoring cli hints (positional index / alias letter / default).
fn prop_arg(p: &PropDesc) -> Arg {
    let name: &'static str = leak(p.name.clone());
    let mut a = Arg::new(name);
    if let Some(pos) = p.cli.positional {
        a = a.index((pos + 1) as usize).required(p.required);
    } else {
        a = a.long(name);
        if let Some(al) = &p.cli.alias {
            if let Some(ch) = al.chars().next() { a = a.short(ch); }
        }
    }
    if let Some(d) = &p.cli.default {
        a = a.default_value(leak(json_scalar_to_string(d)));
    }
    a.help(leak(format!("{} ({})", p.name, p.r#type)))
}

/// The top-level op command nodes for a pack, keyed by `cli.name` (first segment groups; the rest
/// nests one level). Returns the leaf/group commands to mount (flat or under the pack prefix).
fn pack_op_nodes(pack: &Pack) -> Vec<Command> {
    use std::collections::BTreeMap;
    let mut direct: Vec<Command> = Vec::new();
    let mut groups: BTreeMap<String, Vec<(String, &OpDesc)>> = BTreeMap::new();
    for op in &pack.operations {
        let segs = op.verb_segments();
        match segs.len() {
            0 => {}
            1 => direct.push(op_leaf_cmd(&segs[0], op)),
            _ => groups.entry(segs[0].clone()).or_default().push((segs[1..].join(" "), op)),
        }
    }
    let mut out = direct;
    for (group, leaves) in groups {
        let mut g = Command::new(leak(group.clone())).about(leak(format!("'{group}' operations")))
            .subcommand_required(true).arg_required_else_help(true);
        for (leaf_name, op) in leaves {
            g = g.subcommand(op_leaf_cmd(&leaf_name, op));
        }
        out.push(g);
    }
    out
}

/// A leaf command for one operation with an explicit name: positional params by cli.positional,
/// the rest as flags.
fn op_leaf_cmd(name: &str, op: &OpDesc) -> Command {
    let mut c = Command::new(leak(name.to_string())).about(leak(op.summary.clone()));
    for p in &op.parameters {
        let pname: &'static str = leak(p.name.clone());
        let mut a = Arg::new(pname);
        if let Some(pos) = p.cli.positional {
            a = a.index((pos + 1) as usize).required(p.required);
        } else {
            a = a.long(pname);
        }
        c = c.arg(a.help(leak(format!("{} ({})", p.name, p.r#type))));
    }
    c
}

// =============================================================================
// dispatch
// =============================================================================

async fn dispatch(m: &ArgMatches, packs: &[Pack], scope_default: Option<&str>, selector_cap: bool) -> Result<()> {
    let server = resolve_server(m)?;
    // --output-mode json (pretty, default) | raw (compact) | text (shape-aware); --raw ≡ raw.
    let mode = m.get_one::<String>("output-mode").map(String::as_str);
    let text = mode == Some("text");
    let raw = m.get_flag("raw") || mode == Some("raw");
    let pretty = !raw;
    // For the type/pack wrappers (§7) the default is tailored HUMAN output; only an explicit
    // json/raw returns the plain descriptor JSON (text stays human-like).
    let json_mode = m.get_flag("raw") || matches!(mode, Some("json") | Some("raw"));
    let (path, leaf) = matched_path(m);
    let head = path.first().map(String::as_str).unwrap_or("");

    // generic verbs (single-segment; `create` is unified with the root pack's typed create)
    if path.len() == 1 {
        match head {
            "connect" => return cmd_connect(m, leaf, pretty).await,
            "scope" => return finish(get(&server, "/sys/capabilities").await?, pretty),
            "show" => {
                let r = leaf.get_one::<String>("reference").unwrap();
                let mut q = selector_qs(leaf);
                if let Some(rev) = leaf.get_one::<String>("revision") { q.push(format!("revision={}", enc(rev))); }
                let p = if q.is_empty() { format!("/{}", enc(r)) } else { format!("/{}?{}", enc(r), q.join("&")) };
                return finish_read(get(&server, &p).await?, packs, leaf, selector_cap, pretty, text);
            }
            "list" => return finish_read(get(&server, &list_path(leaf)?).await?, packs, leaf, selector_cap, pretty, text),
            "update" => return do_update(&server, pretty, root_pack_base(packs), leaf).await,
            "delete" => {
                let r = leaf.get_one::<String>("reference").unwrap();
                if !leaf.get_flag("force") {
                    println!("{}", json!({ "preview": "delete", "reference": r, "note": "nothing deleted — re-run with --force" }));
                    return Ok(());
                }
                let mut headers = vec![];
                if let Some(rev) = leaf.get_one::<String>("if-revision") { headers.push(("if-match".into(), format!("\"{rev}\""))); }
                return finish(send(&server, "DELETE", &format!("/{}", enc(r)), vec![], headers).await?, pretty);
            }
            "call" => {
                let name = leaf.get_one::<String>("name").unwrap();
                let args = parse_json(leaf.get_one::<String>("arguments").unwrap(), "--arguments")?;
                return finish(do_call(&server, name, lower_arguments(&args)?, leaf.get_one::<String>("principal").map(String::as_str), leaf.get_flag("async")).await?, pretty);
            }
            "create" => return do_create(&server, pretty, root_pack_base(packs), scope_default, leaf).await,
            "put" => {
                let r = leaf.get_one::<String>("reference").unwrap();
                let ty = leaf.get_one::<String>("type").unwrap();
                let body = parse_json(leaf.get_one::<String>("body").map(String::as_str).unwrap_or("{}"), "--body")?;
                let mut req = json!({ "type": ty, "body": strip_ro(body) });
                if let Some(a) = leaf.get_one::<String>("authority") { req["authority"] = parse_json(a, "--authority")?; }
                if let Some(md) = leaf.get_one::<String>("metadata") { req["metadata"] = parse_json(md, "--metadata")?; }
                let mut headers = vec![("content-type".into(), "application/json".into())];
                if let Some(rev) = leaf.get_one::<String>("if-revision") { headers.push(("if-match".into(), format!("\"{rev}\""))); }
                return finish(send(&server, "PUT", &format!("/{}", enc(r)), serde_json::to_vec(&req)?, headers).await?, pretty);
            }
            "revisions" => {
                let r = leaf.get_one::<String>("reference").unwrap();
                let mut q: Vec<String> = Vec::new();
                if let Some(n) = leaf.get_one::<String>("limit") { q.push(format!("limit={n}")); }
                if let Some(c) = leaf.get_one::<String>("cursor") { q.push(format!("cursor={}", enc(c))); }
                // `:revisions` verb, NOT `/revisions` — ids contain slashes (32/N route fix).
                q.extend(selector_qs(leaf));
                let path = if q.is_empty() { format!("/{}:revisions", enc(r)) } else { format!("/{}:revisions?{}", enc(r), q.join("&")) };
                return finish_read(get(&server, &path).await?, packs, leaf, selector_cap, pretty, text);
            }
            "pull" => {
                let channel = leaf.get_one::<String>("channel").map(String::as_str).unwrap_or("sys/changes");
                let mut q: Vec<String> = Vec::new();
                if let Some(a) = leaf.get_one::<String>("after") { q.push(format!("after={}", enc(a))); }
                if let Some(f) = leaf.get_one::<String>("from") { q.push(format!("from={}", enc(f))); }
                if let Some(fmt) = leaf.get_one::<String>("format") { q.push(format!("format={fmt}")); }
                let path = if q.is_empty() { format!("/{}", enc_op(channel)) } else { format!("/{}?{}", enc_op(channel), q.join("&")) };
                return finish(get(&server, &path).await?, pretty);
            }
            "cancel" => {
                let r = leaf.get_one::<String>("reference").unwrap();
                return finish(send(&server, "POST", &format!("/{}:cancel", enc_op(r)), vec![], vec![]).await?, pretty);
            }
            "push" => {
                let channel = leaf.get_one::<String>("channel").unwrap();
                let body = read_payload(leaf)?;
                let headers = vec![("content-type".into(), "application/jsonl".into())];
                return finish(send(&server, "POST", &format!("/{}", enc_op(channel)), body, headers).await?, pretty);
            }
            "export" => {
                let mut q: Vec<String> = Vec::new();
                if let Some(t) = leaf.get_one::<String>("type") { q.push(format!("type={}", enc(t))); }
                for w in collect(leaf, "where") {
                    let (k, v) = w.split_once('=').ok_or_else(|| anyhow!("--where expects key=value, got '{w}'"))?;
                    q.push(format!("where.{}={}", enc(k), enc(v)));
                }
                for h in collect(leaf, "has") { q.push(format!("has={}", enc(&h))); }
                if leaf.get_flag("revisions") { q.push("revisions=true".into()); }
                let path = if q.is_empty() { "/bdp/export".to_string() } else { format!("/bdp/export?{}", q.join("&")) };
                return finish(get(&server, &path).await?, pretty);
            }
            "import" => {
                let body = read_payload(leaf)?;
                let strategy = leaf.get_one::<String>("strategy").map(String::as_str).unwrap_or("set-current");
                let headers = vec![("content-type".into(), "application/jsonl".into())];
                return finish(send(&server, "POST", &format!("/bdp/import?strategy={strategy}"), body, headers).await?, pretty);
            }
            _ => {}
        }
    }

    // §7 introspection wrappers (rendered from discovery's packs).
    if path.first().map(String::as_str) == Some("type") {
        return do_type(packs, &path, leaf, pretty, json_mode);
    }
    if path.first().map(String::as_str) == Some("pack") {
        return do_pack(packs, &path, leaf, pretty, json_mode);
    }
    if path.first().map(String::as_str) == Some("alias") {
        return do_alias(&server, pretty, &path, leaf).await;
    }

    // a pack-prefixed `create`/`update`, or a mounted pack operation
    if let Some(base) = find_typed(packs, &path, "create") {
        return do_create(&server, pretty, Some(base), scope_default, leaf).await;
    }
    if let Some(base) = find_typed(packs, &path, "update") {
        return do_update(&server, pretty, Some(base), leaf).await;
    }
    if let Some((_, op)) = find_op(packs, &path) {
        return dispatch_op(&server, pretty, op, leaf).await;
    }
    bail!("unknown command: {}", path.join(" "))
}

/// alias (§8, route pinned 38/N) — a human name bound to a resource ref at the well-known system
/// resource `/sys/aliases/<name>`: set=PUT, unset=DELETE, resolve/isalias=GET (existence).
async fn do_alias(server: &str, pretty: bool, path: &[String], leaf: &ArgMatches) -> Result<()> {
    let name = leaf.get_one::<String>("name").unwrap();
    let route = format!("/sys/aliases/{}", enc(name));
    match path.get(1).map(String::as_str).unwrap_or("") {
        "set" => {
            let target = leaf.get_one::<String>("target").unwrap();
            let body = json!({ "target": { "id": target } });
            finish(send(server, "PUT", &route, serde_json::to_vec(&body)?, vec![("content-type".into(), "application/json".into())]).await?, pretty)
        }
        "unset" => finish(send(server, "DELETE", &route, vec![], vec![]).await?, pretty),
        "resolve" => finish(get(server, &route).await?, pretty),
        "isalias" => {
            // a resolvable name is an alias; a 404 means it's a raw id (or absent). Report the bool.
            let resp = get(server, &route).await?;
            emit(&serde_json::to_vec(&json!({ "name": name, "isAlias": resp.status == 200 }))?, pretty)
        }
        other => bail!("unknown `alias` subcommand '{other}'"),
    }
}

/// `type` (§7) — a convenience wrapper over the scope's `TypeDef` graph, rendered from discovery.
/// `type list` shows the full graph (issue subtypes AND the rel<> dependency hierarchy); `type show`
/// one descriptor. Human output by default; an explicit `--output-mode`/`--raw` returns the JSON.
fn do_type(packs: &[Pack], path: &[String], leaf: &ArgMatches, pretty: bool, json_mode: bool) -> Result<()> {
    let all: Vec<&TypeDesc> = packs.iter().flat_map(|p| p.types.iter()).collect();
    match path.get(1).map(String::as_str).unwrap_or("") {
        "list" => {
            if json_mode { return emit(&serde_json::to_vec(&all.iter().map(|t| &t.r#type).collect::<Vec<_>>())?, pretty); }
            for t in &all {
                let tag = if t.is_abstract { " (abstract)" } else { "" };
                println!("{}{}", t.r#type, tag);
            }
            Ok(())
        }
        "show" => {
            let want = leaf.get_one::<String>("type").unwrap();
            let t = all.iter().find(|t| &t.r#type == want)
                .ok_or_else(|| anyhow!("no such type '{want}' (try `bdp type list`)"))?;
            if json_mode { return emit(&serde_json::to_vec(t)?, pretty); }
            println!("type: {}{}", t.r#type, if t.is_abstract { "  (abstract)" } else { "" });
            if let Some(e) = &t.extends { println!("extends: {e}"); }
            if !t.properties.is_empty() {
                println!("properties:");
                for p in &t.properties {
                    println!("  {} : {}{}", p.name, p.r#type, if p.required { "  (required)" } else { "" });
                }
            }
            for e in &t.edges { println!("edge: --{} → {}", e.flag, e.op); }
            Ok(())
        }
        other => bail!("unknown `type` subcommand '{other}'"),
    }
}

/// `pack` (§7) — a convenience wrapper over the scope's `PackageDef` set, rendered from discovery.
fn do_pack(packs: &[Pack], path: &[String], leaf: &ArgMatches, pretty: bool, json_mode: bool) -> Result<()> {
    match path.get(1).map(String::as_str).unwrap_or("") {
        "list" => {
            if json_mode {
                let brief: Vec<Value> = packs.iter().map(|p| json!({ "name": p.name, "version": p.version, "mount": p.mount_prefix().join("/") })).collect();
                return emit(&serde_json::to_vec(&brief)?, pretty);
            }
            for p in packs {
                println!("{} v{}  mount={}  ({} types, {} ops)",
                    p.name, p.version.as_deref().unwrap_or("?"),
                    if p.mount_prefix().is_empty() { "/".into() } else { p.mount_prefix().join(" ") },
                    p.types.len(), p.operations.len());
            }
            Ok(())
        }
        "show" => {
            let want = leaf.get_one::<String>("pack").unwrap();
            let p = packs.iter().find(|p| &p.name == want)
                .ok_or_else(|| anyhow!("no such pack '{want}' (try `bdp pack list`)"))?;
            if json_mode {
                return emit(&serde_json::to_vec(&json!({
                    "name": p.name, "version": p.version,
                    "types": p.types.iter().map(|t| &t.r#type).collect::<Vec<_>>(),
                    "operations": p.operations.iter().map(|o| &o.path).collect::<Vec<_>>(),
                }))?, pretty);
            }
            println!("pack: {} v{}", p.name, p.version.as_deref().unwrap_or("?"));
            println!("types ({}):", p.types.len());
            for t in &p.types { println!("  {}", t.r#type); }
            println!("operations ({}):", p.operations.len());
            for o in &p.operations { println!("  {}  — {}", o.path, o.summary); }
            Ok(())
        }
        other => bail!("unknown `pack` subcommand '{other}'"),
    }
}

/// Walk the matched subcommand chain to the leaf, returning its command path + the leaf matches.
fn matched_path(m: &ArgMatches) -> (Vec<String>, &ArgMatches) {
    let mut path = Vec::new();
    let mut cur = m;
    while let Some((name, sub)) = cur.subcommand() {
        path.push(name.to_string());
        cur = sub;
    }
    (path, cur)
}

/// Find the operation a matched command path names (`mount_prefix` + `cli.name` segments).
fn find_op<'a>(packs: &'a [Pack], path: &[String]) -> Option<(&'a Pack, &'a OpDesc)> {
    for pack in packs {
        let prefix = pack.mount_prefix();
        for op in &pack.operations {
            let mut full = prefix.clone();
            full.extend(op.verb_segments());
            if full == path {
                return Some((pack, op));
            }
        }
    }
    None
}

/// Find a pack-prefixed typed verb (`create`/`update`) for packs mounted under a prefix (not flat).
fn find_typed<'a>(packs: &'a [Pack], path: &[String], verb: &str) -> Option<(&'a Pack, &'a TypeDesc)> {
    for pack in packs {
        let prefix = pack.mount_prefix();
        if prefix.is_empty() { continue; }
        let mut full = prefix.clone();
        full.push(verb.into());
        if full == path {
            if let Some(base) = pack.types.iter().find(|t| t.r#type == pack.name) {
                return Some((pack, base));
            }
        }
    }
    None
}

/// create — the type is REQUIRED (no catalog default): `--type <path>` (+ raw `--body`), or the
/// typed base via `--kind <leaf>` (+ typed flags), or a deployment `$BDP_DEFAULT_TYPE`. A bare
/// `create` with none faults, listing the creatable types. `cli.edge` flags add relationships after.
async fn do_create(server: &str, pretty: bool, base: Option<(&Pack, &TypeDesc)>, scope_default: Option<&str>, leaf: &ArgMatches) -> Result<()> {
    let edges: &[EdgeDesc] = base.map(|(_, b)| b.edges.as_slice()).unwrap_or(&[]);
    // resolve the type — REQUIRED (no pack default, Donna 26/N): --type > --kind > $BDP_DEFAULT_TYPE
    // > scope `defaultType` (discovery).
    let ty = if let Some(t) = leaf.get_one::<String>("type") {
        t.clone()
    } else if let Some((pack, _)) = base {
        if let Some(k) = leaf.get_one::<String>("kind") {
            format!("{}/{}", pack.name, k)
        } else if let Some(d) = deployment_default_type() {
            d
        } else if let Some(d) = scope_default {
            d.to_string()
        } else {
            let creatable: Vec<&str> = base_concrete_types(pack);
            bail!("create requires a type: pass --type <path> or --kind <leaf> (creatable: {}).", creatable.join(", "));
        }
    } else {
        bail!("create requires --type <path>");
    };
    // INITIALIZERS (40/N): typed `--<prop>` is sugar over `--set-property` on /body; `--properties`
    // merge-sets a body object. An overlapping EXPLICIT key is refused; a typed DEFAULT (status→open,
    // priority→2) only fills a key not otherwise set, so `--properties '{"status":…}'` wins silently.
    let (typed_explicit, typed_default) = split_typed_by_source(base, leaf);
    let mut body = build_init(leaf, "properties", "set-property", &typed_explicit)?;
    for (k, v) in typed_default { body.entry(k).or_insert(v); }
    let md = build_init(leaf, "metadata", "set-metadata", &[])?;
    let mut req = json!({ "type": ty, "body": strip_ro(Value::Object(body)) });
    if !md.is_empty() { req["metadata"] = Value::Object(md); }
    if let Some(id) = leaf.get_one::<String>("id") { req["requestedId"] = json!({ "id": id }); }

    let resp = post(server, "/", &req, vec![]).await?;
    // apply cli.edge sugar only when an edge flag was actually used; else emit the plain create.
    let any_edges = edges.iter().any(|e| !collect(leaf, &e.flag).is_empty());
    if resp.status >= 400 || !any_edges {
        return finish(resp, pretty);
    }
    // the created pinned ref carries the id; apply each cli.edge flag as its op.
    let created: Value = serde_json::from_slice(&resp.body).unwrap_or(Value::Null);
    let new_id = created.get("id").and_then(|v| v.as_str()).map(String::from)
        .ok_or_else(|| anyhow!("create succeeded but returned no id for edge sugar"))?;
    let mut applied = Vec::new();
    for e in edges {
        for val in collect(leaf, &e.flag) {
            let mut args = e.args.as_object().cloned().unwrap_or_default();
            args.insert(e.self_.clone(), json!({ "id": new_id }));
            args.insert(e.other.clone(), json!({ "id": val }));
            let arguments = lower_arguments(&Value::Object(args))?;
            let r = do_call(server, &e.op, arguments, None, false).await?;
            let outcome: Value = serde_json::from_slice(&r.body).ok()
                .and_then(|v: Value| v.get("outcome").cloned()).unwrap_or(Value::Null);
            applied.push(json!({ "flag": e.flag, "target": val, "op": e.op, "outcome": outcome }));
        }
    }
    emit(&serde_json::to_vec(&json!({ "created": created, "edges": applied }))?, pretty)
}

/// Concrete (non-abstract) type names in a pack — the creatable set listed when `create` lacks a type.
fn base_concrete_types(pack: &Pack) -> Vec<&str> {
    pack.types.iter().filter(|t| !t.is_abstract).map(|t| t.r#type.as_str()).collect()
}

/// A deployment-level default create type (`$BDP_DEFAULT_TYPE`) — NOT a pack/catalog hint (per spec).
fn deployment_default_type() -> Option<String> {
    std::env::var("BDP_DEFAULT_TYPE").ok().filter(|s| !s.is_empty())
}

/// Invoke a discovered operation: map declared params to the arguments object, POST /<path>:call.
async fn dispatch_op(server: &str, pretty: bool, op: &OpDesc, leaf: &ArgMatches) -> Result<()> {
    let mut args = serde_json::Map::new();
    for p in &op.parameters {
        if let Some(v) = leaf.get_one::<String>(&p.name) {
            let val = if p.r#type.starts_with("ref<") { json!({ "id": v }) } else { coerce(v, &p.r#type) };
            args.insert(p.name.clone(), val);
        }
    }
    let arguments = lower_arguments(&Value::Object(args))?;
    let principal = leaf.get_one::<String>("principal").map(String::as_str);
    finish(do_call(server, &op.path, arguments, principal, false).await?, pretty)
}

async fn cmd_connect(top: &ArgMatches, sub: &ArgMatches, pretty: bool) -> Result<()> {
    if sub.get_flag("clear") {
        clear_default()?;
        println!("default backend cleared");
        return Ok(());
    }
    match sub.get_one::<String>("url") {
        Some(u) => {
            let resp = get(u, "/sys/capabilities").await.with_context(|| format!("connecting to {u}"))?;
            if resp.status != 200 { bail!("discovery failed: HTTP {} from {u}", resp.status); }
            save_default(u)?;
            println!("connected — default backend saved: {u}");
            emit(&resp.body, pretty)
        }
        None => {
            println!("default backend: {}", resolve_server(top)?);
            Ok(())
        }
    }
}

// =============================================================================
// HTTP + request building
// =============================================================================

fn host_of(server: &str) -> Result<String> {
    let s = server.trim_end_matches('/');
    let s = s.strip_prefix("http://").or_else(|| s.strip_prefix("https://")).unwrap_or(s);
    if s.is_empty() { bail!("empty server URL"); }
    Ok(s.to_string())
}

async fn send(server: &str, method: &str, target: &str, body: Vec<u8>, headers: Vec<(String, String)>) -> Result<http::HttpResponse> {
    let host = host_of(server)?;
    http::send(Outgoing { method, host: &host, target, headers, body }).await.map_err(|e| anyhow!("request failed: {e}"))
}

async fn get(server: &str, path: &str) -> Result<http::HttpResponse> {
    send(server, "GET", path, vec![], vec![]).await
}

async fn post(server: &str, path: &str, body: &Value, mut headers: Vec<(String, String)>) -> Result<http::HttpResponse> {
    headers.push(("content-type".into(), "application/json".into()));
    send(server, "POST", path, serde_json::to_vec(body)?, headers).await
}

async fn do_call(server: &str, op_path: &str, arguments: Value, principal: Option<&str>, is_async: bool) -> Result<http::HttpResponse> {
    let mut req = json!({ "arguments": arguments });
    if let Some(pr) = principal {
        req["provenance"] = json!({ "principals": [{ "id": pr }], "inception": "unknown", "committedAt": "" });
    }
    let path = if is_async { format!("/{}:call?mode=async", enc_op(op_path)) } else { format!("/{}:call", enc_op(op_path)) };
    post(server, &path, &req, vec![]).await
}

fn finish(resp: http::HttpResponse, pretty: bool) -> Result<()> {
    emit(&resp.body, pretty)?;
    if resp.status >= 400 { std::process::exit(exit_for(resp.status)); }
    Ok(())
}

/// Finish a READ (show/list/revisions): apply the client-side projection (§5) + default shaping to
/// the received rep(s), then emit. `--expand` is gated on server-side selector support (not faked).
fn finish_read(resp: http::HttpResponse, packs: &[Pack], leaf: &ArgMatches, selector_cap: bool, pretty: bool, text: bool) -> Result<()> {
    if !collect(leaf, "expand").is_empty() && !selector_cap {
        eprintln!("bdp: --expand requires server-side selector support, which this scope does not advertise");
        std::process::exit(3);
    }
    if resp.status >= 400 {
        emit(&resp.body, pretty)?;
        std::process::exit(exit_for(resp.status));
    }
    let (include, omit) = (collect(leaf, "include"), collect(leaf, "omit"));
    match serde_json::from_slice::<Value>(&resp.body) {
        Ok(v) => {
            let shaped = shape_read(v, packs, &include, &omit);
            if text { render_text(&shaped); Ok(()) } else { emit(&serde_json::to_vec(&shaped)?, pretty) }
        }
        Err(_) => emit(&resp.body, pretty), // non-JSON (JSONL etc.) — pass through
    }
}

/// `--output-mode text` (§5.1): a `Page` → a TABLE (default columns id/title/status/priority), a
/// single rep → a PROPERTY VIEW (id/type first, aligned `key: value`). Already-shaped input, so
/// computed-defaults are omitted. Anything else falls back to pretty JSON.
fn render_text(v: &Value) {
    if let Some(items) = v.get("items").and_then(Value::as_array) {
        render_table(items);
    } else if v.get("id").is_some() && v.get("type").is_some() {
        render_property_view(v);
    } else {
        println!("{}", serde_json::to_string_pretty(v).unwrap_or_default());
    }
}

/// A list → a table. Default columns (id, title/name, status, priority) — the `cli.summary`
/// per-type column hint is a later refinement.
fn render_table(items: &[Value]) {
    const HEAD: [&str; 4] = ["ID", "TITLE", "STATUS", "PRIORITY"];
    let rows: Vec<[String; 4]> = items.iter().map(|it| {
        let id = it.pointer("/id/id").and_then(Value::as_str).unwrap_or("").to_string();
        let title = it.pointer("/body/title").or_else(|| it.pointer("/body/name")).map(scalar_cell).unwrap_or_default();
        let status = it.pointer("/body/status").map(scalar_cell).unwrap_or_default();
        let priority = it.pointer("/body/priority").map(scalar_cell).unwrap_or_default();
        [id, title, status, priority]
    }).collect();
    let mut w = [0usize; 4];
    for (c, h) in HEAD.iter().enumerate() { w[c] = h.len(); }
    for r in &rows { for c in 0..4 { w[c] = w[c].max(r[c].chars().count()); } }
    let line = |cells: &[String; 4]| {
        (0..4).map(|c| format!("{:<width$}", cells[c], width = w[c])).collect::<Vec<_>>().join("  ").trim_end().to_string()
    };
    println!("{}", line(&HEAD.map(String::from)));
    for r in &rows { println!("{}", line(r)); }
}

/// A single resource → a property view: id/type first, then each body member, aligned `key: value`.
fn render_property_view(rep: &Value) {
    let mut rows: Vec<(String, String)> = Vec::new();
    if let Some(id) = rep.pointer("/id/id").and_then(Value::as_str) { rows.push(("id".into(), id.into())); }
    if let Some(t) = rep.get("type").and_then(Value::as_str) { rows.push(("type".into(), t.into())); }
    if let Some(body) = rep.get("body").and_then(Value::as_object) {
        for (k, val) in body { rows.push((k.clone(), scalar_cell(val))); }
    }
    if let Some(ca) = rep.get("createdAt").and_then(Value::as_str) { rows.push(("createdAt".into(), ca.into())); }
    let kw = rows.iter().map(|(k, _)| k.chars().count()).max().unwrap_or(0);
    for (k, val) in rows { println!("{:<kw$}  {}", format!("{k}:"), val, kw = kw + 1); }
}

/// Render a JSON value as a table/view cell — strings unquoted, scalars plain, arrays/objects compact.
fn scalar_cell(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// Client-side read shaping. For a `Page {items,…}`, shape each item; for a single rep, shape it.
fn shape_read(mut v: Value, packs: &[Pack], include: &[String], omit: &[String]) -> Value {
    if v.get("items").map(Value::is_array).unwrap_or(false) {
        if let Some(items) = v.get_mut("items").and_then(Value::as_array_mut) {
            for it in items.iter_mut() {
                *it = shape_one(std::mem::take(it), packs, include, omit);
            }
        }
        return v;
    }
    shape_one(v, packs, include, omit)
}

fn shape_one(rep: Value, packs: &[Pack], include: &[String], omit: &[String]) -> Value {
    if !rep.is_object() { return rep; }
    let mut out = if include.is_empty() {
        let mut r = rep;
        // default shaping: omit EMPTY computed members (by the discovery `computed` marker, 38/N).
        if let Some(t) = r.get("type").and_then(Value::as_str) {
            let computed = computed_props(packs, t);
            if !computed.is_empty() { drop_empty_computed(&mut r, &computed); }
        }
        r
    } else {
        project_include(&rep, include) // keep only id/type + the included pointers
    };
    for p in omit { ptr_remove(&mut out, p); }
    reorder_rep(out)
}

/// The computed (derived, read-only) member names for a type — walking its `extends` chain across
/// the advertised packs. The shaper omits an EMPTY value of one of these by default.
fn computed_props(packs: &[Pack], type_path: &str) -> std::collections::HashSet<String> {
    let all: Vec<&TypeDesc> = packs.iter().flat_map(|p| p.types.iter()).collect();
    let mut out = std::collections::HashSet::new();
    let mut cur = Some(type_path.to_string());
    let mut seen = std::collections::HashSet::new();
    while let Some(tp) = cur {
        if !seen.insert(tp.clone()) { break; }
        match all.iter().find(|t| t.r#type == tp) {
            Some(t) => {
                for p in t.properties.iter().filter(|p| p.computed) { out.insert(p.name.clone()); }
                cur = t.extends.clone();
            }
            None => break,
        }
    }
    out
}

/// Drop `body` members named in `computed` whose value is EMPTY — an empty array/object, 0, false,
/// null, or "". (The `computed` marker makes this safe: a real zero/empty on a non-computed field is
/// never touched.)
fn drop_empty_computed(rep: &mut Value, computed: &std::collections::HashSet<String>) {
    if let Some(Value::Object(body)) = rep.get_mut("body") {
        body.retain(|k, v| !(computed.contains(k) && is_empty_value(v)));
    }
}

fn is_empty_value(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::Bool(b) => !b,
        Value::Number(n) => n.as_f64() == Some(0.0),
        Value::String(s) => s.is_empty(),
        Value::Array(a) => a.is_empty(),
        Value::Object(o) => o.is_empty(),
    }
}

/// Include-projection: id/type are never dropped; each `--include` pointer (top-level `/x` or
/// `/root/sub`) copies that subtree into the result.
fn project_include(rep: &Value, ptrs: &[String]) -> Value {
    let mut out = serde_json::Map::new();
    for k in ["id", "type"] {
        if let Some(val) = rep.get(k) { out.insert(k.to_string(), val.clone()); }
    }
    for p in ptrs {
        let segs: Vec<&str> = p.trim_start_matches('/').split('/').filter(|s| !s.is_empty()).collect();
        match segs.as_slice() {
            [top] => { if let Some(val) = rep.get(*top) { out.insert((*top).to_string(), val.clone()); } }
            [top, sub] => {
                if let Some(val) = rep.get(top).and_then(|t| t.get(sub)) {
                    let entry = out.entry((*top).to_string()).or_insert_with(|| Value::Object(serde_json::Map::new()));
                    if let Value::Object(m) = entry { m.insert((*sub).to_string(), val.clone()); }
                }
            }
            _ => {} // deeper pointers need server-side selectors
        }
    }
    Value::Object(out)
}

/// Remove a JSON-pointer path (`/body/x`, `/metadata`) from an object, for `--omit`.
fn ptr_remove(v: &mut Value, ptr: &str) {
    let parts: Vec<String> = ptr.trim_start_matches('/').split('/').filter(|s| !s.is_empty()).map(String::from).collect();
    remove_rec(v, &parts);
}
fn remove_rec(v: &mut Value, parts: &[String]) {
    match parts {
        [] => {}
        [last] => { if let Value::Object(m) = v { m.remove(last); } }
        [head, rest @ ..] => { if let Value::Object(m) = v { if let Some(c) = m.get_mut(head) { remove_rec(c, rest); } } }
    }
}

/// Reorder a rep's top-level keys id/type/body-first (§5 default shaping). Relies on serde_json's
/// `preserve_order` so the insertion order survives serialization.
fn reorder_rep(v: Value) -> Value {
    let Value::Object(map) = v else { return v };
    const ORDER: &[&str] = &["id", "type", "authority", "body", "metadata", "provenance", "createdAt", "storageClass"];
    let mut out = serde_json::Map::new();
    for k in ORDER {
        if let Some(val) = map.get(*k) { out.insert((*k).to_string(), val.clone()); }
    }
    for (k, val) in &map {
        if !ORDER.contains(&k.as_str()) { out.insert(k.clone(), val.clone()); }
    }
    Value::Object(out)
}

fn emit(body: &[u8], pretty: bool) -> Result<()> {
    let out = std::io::stdout();
    let mut h = out.lock();
    match serde_json::from_slice::<Value>(body) {
        Ok(v) if pretty => writeln!(h, "{}", serde_json::to_string_pretty(&v)?)?,
        Ok(v) => writeln!(h, "{}", serde_json::to_string(&v)?)?,
        Err(_) => writeln!(h, "{}", String::from_utf8_lossy(body))?,
    }
    Ok(())
}

fn exit_for(status: u16) -> i32 {
    match status { 501 => 3, 400..=499 => 4, _ => 5 }
}

fn list_path(sub: &ArgMatches) -> Result<String> {
    let mut q: Vec<String> = Vec::new();
    if let Some(t) = sub.get_one::<String>("type") { q.push(format!("type={}", enc(t))); }
    for w in collect(sub, "where") {
        let (k, v) = w.split_once('=').ok_or_else(|| anyhow!("--where expects key=value, got '{w}'"))?;
        q.push(format!("where.{}={}", enc(k), enc(v)));
    }
    for h in collect(sub, "has") { q.push(format!("has={}", enc(&h))); }
    if let Some(n) = sub.get_one::<String>("limit") { q.push(format!("limit={n}")); }
    if let Some(c) = sub.get_one::<String>("cursor") { q.push(format!("cursor={}", enc(c))); }
    q.extend(selector_qs(sub));
    Ok(if q.is_empty() { "/".into() } else { format!("/?{}", q.join("&")) })
}

fn collect(sub: &ArgMatches, id: &str) -> Vec<String> {
    sub.get_many::<String>(id).map(|v| v.cloned().collect()).unwrap_or_default()
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// Lower `{argName: value}` to the wire Request's `[{name, value}]` list.
fn lower_arguments(obj: &Value) -> Result<Value> {
    let map = obj.as_object().ok_or_else(|| anyhow!("arguments must be a JSON object {{name: value}}"))?;
    Ok(Value::Array(map.iter().map(|(k, v)| json!({ "name": k, "value": v })).collect()))
}

/// update (bdp-cli.md §6, 40/N) — the full 5+5 write surface lowering to ONE root-addressed
/// JSON-Patch (PATCH /{id}). Raw `--patch` is a whole-rep escape hatch exclusive with everything;
/// otherwise /body and /metadata are built independently from their key ops (compose, overlap
/// refused) or a whole-tree op (`--replace-*`/`--patch-*`, each exclusive on its sub-tree).
async fn do_update(server: &str, pretty: bool, base: Option<(&Pack, &TypeDesc)>, leaf: &ArgMatches) -> Result<()> {
    let r = leaf.get_one::<String>("reference").unwrap();
    // typed `--<prop>` values (sugar over --set-property on /body).
    let typed: Vec<(String, Value)> = base.map(|(_, b)| b.properties.iter().filter(|p| !p.computed)
        .filter_map(|p| leaf.get_one::<String>(&p.name).map(|v| (p.name.clone(), coerce(v, &p.r#type))))
        .collect()).unwrap_or_default();

    // CAS guards (41/N): `--expect-*` → `test` ops PREPENDED to the patch — they compose with every
    // modifier (incl. raw --patch / --replace-*) and are NOT counted in the exclusivity checks.
    let guards = expect_guards(leaf)?;

    // raw --patch: a root-addressed escape hatch (reaches /type, /authority) — exclusive with ALL
    // structured MODIFIERS (the guards above are not modifiers).
    let structured = ["properties", "replace-properties", "set-property", "unset-property", "patch-properties",
        "metadata", "replace-metadata", "set-metadata", "unset-metadata", "patch-metadata"];
    let modifiers = if let Some(raw) = leaf.get_one::<String>("patch") {
        let any_structured = !typed.is_empty() || structured.iter().any(|f| leaf.value_source(f).is_some());
        if any_structured { bail!("--patch is a whole-rep escape hatch — exclusive with all structured modifiers"); }
        let v = parse_json(raw, "--patch")?;
        v.as_array().ok_or_else(|| anyhow!("--patch must be a JSON Patch array"))?.clone()
    } else {
        let mut ops = subtree_ops(leaf, "body", "properties", "replace-properties", "set-property", "unset-property", "patch-properties", &typed)?;
        ops.extend(subtree_ops(leaf, "metadata", "metadata", "replace-metadata", "set-metadata", "unset-metadata", "patch-metadata", &[])?);
        ops
    };
    if modifiers.is_empty() {
        bail!("update needs a modifier: a typed --<prop>, --set-property/--properties/--unset-property/--replace-properties/--patch-properties, the /metadata mirror, or raw --patch");
    }
    let mut all = guards;
    all.extend(modifiers);
    let patch_doc = Value::Array(all);

    let mut headers = vec![("content-type".into(), "application/json-patch+json".into())];
    if let Some(rev) = leaf.get_one::<String>("if-revision") { headers.push(("if-match".into(), format!("\"{rev}\""))); }
    finish(send(server, "PATCH", &format!("/{}", enc(r)), serde_json::to_vec(&patch_doc)?, headers).await?, pretty)
}

/// CAS guards (41/N) → JSON-Patch `test` ops, prepended so a value mismatch refuses the whole write
/// (`expectation-mismatch`). `--expect-property f=v` tests `/body/f`; `--expect-metadata k=v` tests
/// `/metadata/k`. Both repeatable; they compose with every modifier (no exclusivity).
fn expect_guards(leaf: &ArgMatches) -> Result<Vec<Value>> {
    let mut g = Vec::new();
    for (flag, root) in [("expect-property", "body"), ("expect-metadata", "metadata")] {
        for s in collect(leaf, flag) {
            let (k, v) = s.split_once('=').ok_or_else(|| anyhow!("--{flag} expects field=value, got '{s}'"))?;
            g.push(json!({ "op": "test", "path": format!("/{root}/{k}"), "value": serde_json::from_str::<Value>(v).unwrap_or_else(|_| json!(v)) }));
        }
    }
    Ok(g)
}

/// Build one sub-tree's patch ops (`/body` or `/metadata`). KEY ops (typed/`--set-*`/`--unset-*`/
/// merge-set `--properties`|`--metadata`) compose with an overlapping-key refusal; the WHOLE-tree
/// ops (`--replace-*` → `replace /root`, `--patch-*` → a JSON-Patch rebased under `/root`) are each
/// exclusive with every other modifier on that sub-tree.
fn subtree_ops(leaf: &ArgMatches, root: &str, props: &str, replace: &str, set_: &str, unset: &str,
    patchf: &str, typed: &[(String, Value)]) -> Result<Vec<Value>> {
    let replace_v = leaf.get_one::<String>(replace);
    let patch_v = leaf.get_one::<String>(patchf);
    let props_v = leaf.get_one::<String>(props);
    let sets = collect(leaf, set_);
    let unsets = collect(leaf, unset);
    let key_ops = !typed.is_empty() || !sets.is_empty() || !unsets.is_empty() || props_v.is_some();

    if replace_v.is_some() && patch_v.is_some() {
        bail!("--{replace} and --{patchf} are exclusive (both rewrite the whole /{root})");
    }
    if (replace_v.is_some() || patch_v.is_some()) && key_ops {
        bail!("a whole-/{root} op (--{replace}/--{patchf}) is exclusive with the per-key /{root} modifiers");
    }
    if let Some(j) = replace_v {
        return Ok(vec![json!({ "op": "replace", "path": format!("/{root}"), "value": parse_json(j, replace)? })]);
    }
    if let Some(a) = patch_v {
        let arr = parse_json(a, patchf)?;
        let arr = arr.as_array().ok_or_else(|| anyhow!("--{patchf} must be a JSON Patch array"))?;
        return Ok(rebase_patch(arr, root));
    }

    // KEY ops — collect, refusing an overlapping key across typed/--set/--properties/--unset.
    let mut ops = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut claim = |seen: &mut std::collections::HashSet<String>, k: &str| -> Result<()> {
        if !seen.insert(k.to_string()) { bail!("/{root}/{k} is set by more than one modifier"); }
        Ok(())
    };
    for (k, v) in typed {
        claim(&mut seen, k)?;
        ops.push(json!({ "op": "add", "path": format!("/{root}/{k}"), "value": v }));
    }
    if let Some(j) = props_v {
        let o = parse_json(j, props)?;
        let o = o.as_object().ok_or_else(|| anyhow!("--{props} must be a JSON object"))?;
        for (k, v) in o {
            claim(&mut seen, k)?;
            ops.push(json!({ "op": "add", "path": format!("/{root}/{k}"), "value": v }));
        }
    }
    for s in sets {
        let (k, v) = s.split_once('=').ok_or_else(|| anyhow!("--{set_} expects key=value, got '{s}'"))?;
        claim(&mut seen, k)?;
        ops.push(json!({ "op": "add", "path": format!("/{root}/{k}"), "value": serde_json::from_str::<Value>(v).unwrap_or_else(|_| json!(v)) }));
    }
    for k in unsets {
        claim(&mut seen, &k)?;
        ops.push(json!({ "op": "remove", "path": format!("/{root}/{k}") }));
    }
    Ok(ops)
}

/// Rebase a JSON-Patch array under `/root` — each op's `path` (and `from`) is prefixed, so a
/// `--patch-properties '[{"op":"add","path":"/status",…}]'` targets `/body/status`.
fn rebase_patch(arr: &[Value], root: &str) -> Vec<Value> {
    arr.iter().map(|op| {
        let mut op = op.clone();
        for key in ["path", "from"] {
            if let Some(p) = op.get(key).and_then(Value::as_str) {
                op[key] = json!(format!("/{root}{p}"));
            }
        }
        op
    }).collect()
}

/// Split a base type's typed `--<prop>` values into (explicitly-provided, defaulted). A defaulted
/// value (the pack's `cli.default`) fills a gap on `create` rather than conflicting with `--properties`.
fn split_typed_by_source(base: Option<(&Pack, &TypeDesc)>, leaf: &ArgMatches) -> (Vec<(String, Value)>, Vec<(String, Value)>) {
    let mut explicit = Vec::new();
    let mut defaulted = Vec::new();
    if let Some((_, b)) = base {
        for p in b.properties.iter().filter(|p| !p.computed) {
            if let Some(v) = leaf.get_one::<String>(&p.name) {
                let pair = (p.name.clone(), coerce(v, &p.r#type));
                if leaf.value_source(&p.name) == Some(clap::parser::ValueSource::DefaultValue) {
                    defaulted.push(pair);
                } else {
                    explicit.push(pair);
                }
            }
        }
    }
    (explicit, defaulted)
}

/// Build a fresh object (for `create`) from `--properties` (merge-set), typed `--<prop>`, and
/// `--set-property` — an overlapping key is refused, never silently merged.
fn build_init(leaf: &ArgMatches, props: &str, set_: &str, typed: &[(String, Value)]) -> Result<serde_json::Map<String, Value>> {
    let mut m = serde_json::Map::new();
    if let Some(j) = leaf.get_one::<String>(props) {
        let o = parse_json(j, props)?;
        let o = o.as_object().ok_or_else(|| anyhow!("--{props} must be a JSON object"))?;
        for (k, v) in o {
            if m.insert(k.clone(), v.clone()).is_some() { bail!("'{k}' set more than once"); }
        }
    }
    for (k, v) in typed {
        if m.insert(k.clone(), v.clone()).is_some() { bail!("'{k}' set by both --{props} and --{k}"); }
    }
    for s in collect(leaf, set_) {
        let (k, v) = s.split_once('=').ok_or_else(|| anyhow!("--{set_} expects key=value, got '{s}'"))?;
        if m.insert(k.to_string(), serde_json::from_str::<Value>(v).unwrap_or_else(|_| json!(v))).is_some() {
            bail!("'{k}' set more than once");
        }
    }
    Ok(m)
}

/// Coerce a CLI string to the JSON type the schema declares (integer/number/bool stay typed; else
/// string). `integer` and `number` are distinct since the type sweep (27/N) — an `integer` field
/// never becomes a float.
fn coerce(v: &str, ty: &str) -> Value {
    match ty {
        "integer" => v.parse::<i64>().map(|n| json!(n)).unwrap_or_else(|_| json!(v)),
        // `number`: prefer an integer literal so `1` isn't rendered `1.0`, else a float.
        "number" => v.parse::<i64>().map(|n| json!(n))
            .or_else(|_| v.parse::<f64>().map(|n| json!(n)))
            .unwrap_or_else(|_| json!(v)),
        "bool" => match v { "true" => json!(true), "false" => json!(false), _ => json!(v) },
        _ => json!(v),
    }
}

/// Read-only body members ignored on write (the backend strips them too; we avoid sending them).
/// The JSONL payload for `push`/`import`: `--file <path>`, else `--data <inline>`, else stdin.
fn read_payload(leaf: &ArgMatches) -> Result<Vec<u8>> {
    if let Some(f) = leaf.get_one::<String>("file") {
        return std::fs::read(f).map_err(|e| anyhow!("reading {f}: {e}"));
    }
    if let Some(d) = leaf.get_one::<String>("data") {
        return Ok(d.clone().into_bytes());
    }
    use std::io::Read;
    let mut buf = Vec::new();
    std::io::stdin().read_to_end(&mut buf).map_err(|e| anyhow!("reading stdin: {e}"))?;
    Ok(buf)
}

fn strip_ro(mut body: Value) -> Value {
    const RO: &[&str] = &["isBlocked", "blockedByCount", "labels", "comments", "dependencies",
        "totalChildren", "closedChildren", "closeable", "createdBy", "closedBySession", "arrivalSeq",
        "leaseExpiresAt", "heartbeatAt", "leaseGrantedNode", "compactionLevel", "compactedAt"];
    if let Some(m) = body.as_object_mut() { for k in RO { m.remove(*k); } }
    body
}

fn parse_json(s: &str, flag: &str) -> Result<Value> {
    serde_json::from_str(s).with_context(|| format!("{flag} must be valid JSON"))
}

fn json_scalar_to_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn enc(s: &str) -> String { http::pct_encode(s) }
fn enc_op(s: &str) -> String { s.split('/').map(http::pct_encode).collect::<Vec<_>>().join("/") }

// =============================================================================
// server resolution + saved default
// =============================================================================

/// Pre-resolve the server from raw argv (before clap), so discovered pack commands are in `--help`.
fn preresolve_server(argv: &[String]) -> String {
    let mut i = 0;
    while i < argv.len() {
        if argv[i] == "--scope" { if let Some(v) = argv.get(i + 1) { return v.clone(); } }
        if let Some(v) = argv[i].strip_prefix("--scope=") { return v.to_string(); }
        i += 1;
    }
    env_scope().or_else(load_default).unwrap_or_else(|| DEFAULT_SERVER.to_string())
}

/// Resolution order (bdp-cli.md §1): `--scope` › `$BDP_SCOPE` › the saved default (`bdp connect`) ›
/// `http://127.0.0.1:8787`. `--scope` is the ONLY scope flag (no deprecated aliases, 33/N).
fn resolve_server(m: &ArgMatches) -> Result<String> {
    if let Some(s) = m.get_one::<String>("scope") { return Ok(s.clone()); }
    Ok(env_scope().or_else(load_default).unwrap_or_else(|| DEFAULT_SERVER.to_string()))
}

fn env_scope() -> Option<String> {
    std::env::var("BDP_SCOPE").ok().filter(|s| !s.is_empty())
}

/// Projection selector flags (bdp-cli.md §5) → query-string params on a read.
fn selector_qs(leaf: &ArgMatches) -> Vec<String> {
    let mut q = Vec::new();
    for v in collect(leaf, "include") { q.push(format!("include={}", enc(&v))); }
    for v in collect(leaf, "omit") { q.push(format!("omit={}", enc(&v))); }
    for v in collect(leaf, "expand") { q.push(format!("expand={}", enc(&v))); }
    if let Some(s) = leaf.get_one::<String>("select") { q.push(format!("select={}", enc(s))); }
    q
}

/// The connected service's packs + scope default-type — live discovery when reachable, else the
/// bundled STATIC catalog (packs only; the scope `defaultType` is a runtime fact, absent offline).
async fn fetch_catalog(server: &str) -> (Vec<Pack>, Option<String>, bool) {
    match get(server, "/sys/capabilities").await {
        Ok(resp) if resp.status == 200 => match serde_json::from_slice::<Discovery>(&resp.body) {
            Ok(d) => {
                let sel = selector_supported(&d.capabilities);
                (d.packs, d.default_type, sel)
            }
            Err(_) => (bootstrap_packs(), None, false),
        },
        _ => (bootstrap_packs(), None, false),
    }
}

/// The checked-in static catalog (same shape as `/sys/capabilities`), bundled at build time.
fn bootstrap_packs() -> Vec<Pack> {
    serde_json::from_str::<Discovery>(include_str!("../../catalog.json")).map(|d| d.packs).unwrap_or_default()
}

fn config_path() -> Option<std::path::PathBuf> {
    let home = std::env::var_os("HOME")?;
    Some(std::path::Path::new(&home).join(".config").join("bdp").join("server"))
}
fn load_default() -> Option<String> {
    std::fs::read_to_string(config_path()?).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}
fn save_default(url: &str) -> Result<()> {
    let p = config_path().ok_or_else(|| anyhow!("no HOME to save the default backend"))?;
    if let Some(dir) = p.parent() { std::fs::create_dir_all(dir)?; }
    std::fs::write(&p, url).with_context(|| format!("writing {}", p.display()))?;
    Ok(())
}
fn clear_default() -> Result<()> {
    if let Some(p) = config_path() { let _ = std::fs::remove_file(p); }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lower_arguments_to_name_value_list() {
        let obj = json!({ "issue": { "id": "i1" }, "closeReason": "done" });
        let arr = lower_arguments(&obj).unwrap();
        let a = arr.as_array().unwrap();
        assert_eq!(a.len(), 2);
        assert_eq!(a.iter().find(|x| x["name"] == "issue").unwrap()["value"]["id"], "i1");
    }


    #[test]
    fn coerce_by_type() {
        assert_eq!(coerce("1", "integer"), json!(1)); // integer stays an int
        assert_eq!(coerce("2.5", "integer"), json!("2.5")); // not an int → string, never a float
        assert_eq!(coerce("3", "number"), json!(3)); // integer literal, not 3.0
        assert_eq!(coerce("2.5", "number"), json!(2.5));
        assert_eq!(coerce("true", "bool"), json!(true));
        assert_eq!(coerce("hi", "string"), json!("hi"));
        assert_eq!(coerce("x", "number"), json!("x")); // non-numeric falls back to string
    }

    #[test]
    fn shape_omits_empty_computed_and_orders() {
        // bootstrap_packs() carries the issue type's `computed` markers (isBlocked/labels/…).
        let packs = bootstrap_packs();
        let rep = json!({ "storageClass": {}, "body": { "title": "t", "labels": [], "blockedByCount": 0, "isBlocked": false }, "type": "issue/bug", "id": { "id": "x" } });
        let shaped = shape_one(rep, &packs, &[], &[]);
        let keys: Vec<&str> = shaped.as_object().unwrap().keys().map(String::as_str).collect();
        assert_eq!(&keys[..3], &["id", "type", "body"], "id/type/body ordered first");
        let body = shaped["body"].as_object().unwrap();
        assert!(!body.contains_key("labels"), "empty computed collection omitted");
        assert!(!body.contains_key("blockedByCount") && !body.contains_key("isBlocked"), "zero/false computed scalars omitted");
        assert_eq!(body["title"], "t", "a real field is kept");
    }

    #[test]
    fn shape_keeps_nonempty_computed() {
        let packs = bootstrap_packs();
        let rep = json!({ "id": { "id": "x" }, "type": "issue/bug", "body": { "title": "t", "blockedByCount": 2, "labels": [{ "id": "l1" }] } });
        let shaped = shape_one(rep, &packs, &[], &[]);
        let body = shaped["body"].as_object().unwrap();
        assert_eq!(body["blockedByCount"], 2, "non-zero computed count kept");
        assert!(body.contains_key("labels"), "non-empty computed collection kept");
    }

    #[test]
    fn rebase_patch_prefixes_paths() {
        let arr = vec![
            json!({ "op": "add", "path": "/status", "value": "x" }),
            json!({ "op": "move", "from": "/a", "path": "/b" }),
        ];
        let out = rebase_patch(&arr, "body");
        assert_eq!(out[0]["path"], "/body/status");
        assert_eq!(out[1]["from"], "/body/a");
        assert_eq!(out[1]["path"], "/body/b");
    }

    #[test]
    fn shape_include_keeps_only_listed() {
        let rep = json!({ "id": { "id": "x" }, "type": "issue/bug", "body": { "title": "t", "status": "open" }, "metadata": { "a": 1 } });
        let shaped = shape_one(rep, &[], &["/body/title".into()], &[]);
        assert_eq!(shaped, json!({ "id": { "id": "x" }, "type": "issue/bug", "body": { "title": "t" } }));
    }

    #[test]
    fn host_and_op_encoding() {
        assert_eq!(host_of("http://127.0.0.1:8787/").unwrap(), "127.0.0.1:8787");
        assert_eq!(enc_op("issue/dep/add"), "issue/dep/add");
    }

    #[test]
    fn strip_readonly_members() {
        let b = strip_ro(json!({ "title": "x", "isBlocked": true, "labels": [] }));
        assert_eq!(b, json!({ "title": "x" }));
    }

    // The renderer contract: the BUILD-TIME generated surface (from catalog.json) must equal what
    // the RUNTIME bootstrap parses from the same file — one catalog, two code paths, no drift.
    #[test]
    fn generated_matches_runtime_catalog() {
        let packs = bootstrap_packs();
        let runtime_ops: Vec<String> =
            packs.iter().flat_map(|p| p.operations.iter().map(|o| o.path.clone())).collect();
        assert_eq!(runtime_ops, generated::GENERATED_OP_PATHS, "op paths drifted");

        let runtime_creatable: Vec<String> = packs.iter()
            .flat_map(|p| p.types.iter().filter(|t| !t.is_abstract).map(|t| t.r#type.clone())).collect();
        assert_eq!(runtime_creatable, generated::GENERATED_CREATE_TYPES, "creatable types drifted");

        let runtime_versions: Vec<(String, String)> = packs.iter()
            .filter_map(|p| p.version.as_ref().map(|v| (p.name.clone(), v.clone()))).collect();
        let gen_versions: Vec<(String, String)> = generated::GENERATED_PACK_VERSIONS.iter()
            .map(|(n, v)| (n.to_string(), v.to_string())).collect();
        assert_eq!(runtime_versions, gen_versions, "pack versions drifted");
    }

    // The generated typed structs are a compile-time-checked library API (path-derived names).
    #[test]
    fn generated_typed_structs() {
        use generated::ops::{IssueClaim, IssueDepAdd};
        assert_eq!(IssueClaim::PATH, "issue/claim");
        assert_eq!(IssueClaim::ERRORS, ["already-claimed", "closed"]);
        assert_eq!(IssueClaim { issue: "i1" }.arguments(), json!({ "issue": { "id": "i1" } }));
        // ref args encode as {id}; an absent optional (type) is omitted.
        let d = IssueDepAdd { source: "a", target: "b", r#type: Some("Blocks"), createdBy: None, threadId: None };
        assert_eq!(d.arguments(), json!({ "source": { "id": "a" }, "target": { "id": "b" }, "type": "Blocks" }));
        // integer field is i64 (priority), create struct is path-derived.
        assert_eq!(generated::create::CreateIssueBug::TYPE, "issue/bug");
    }
}
