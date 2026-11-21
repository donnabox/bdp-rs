//! The Issue PACK catalog — the discovery metadata a generic CLI renders typed commands from
//! (Lydia-pinned discovery-signatures contract, spec commit 14/N). Served under `packs` in the
//! discovery document (`GET /sys/capabilities`): per-type property declarations with CLI hints
//! (`cli.alias`/`cli.positional`/`cli.default`/`cli.edge`) and per-operation signatures (parameters
//! + each op's domain-error set). The CLI needs NO out-of-band pack knowledge — this is the whole
//! contract it generates `bdp issue create "<title>" --priority 1 -a alice` / `bdp issue claim <ref>`
//! from.
//!
//! This is a hand-authored projection of issue.lumen §1/§2 (the reference backend has no Lumen
//! parser). The create-settable work fields carry CLI hints; computed/serviceManaged and op-set
//! lifecycle fields are omitted from the create surface (they are read-only on write per F5).

use serde::Serialize;
use serde_json::{json, Value};

#[derive(Serialize)]
pub struct Catalog {
    pub packs: Vec<Pack>,
}

#[derive(Serialize)]
pub struct Pack {
    pub name: String,
    /// Optional SemVer — a checked-in static catalog pins exact pack versions for reproducible codegen.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// Pack-level CLI placement (`cli.mount`): where the pack's commands attach to the aggregate
    /// tree. "/" = top-level (flat `bdp ready`), a prefix like "issue" → `bdp issue …`.
    pub cli: PackCli,
    pub types: Vec<TypeDesc>,
    pub operations: Vec<OpDesc>,
}

#[derive(Serialize)]
pub struct PackCli {
    pub mount: String,
}

#[derive(Serialize)]
pub struct TypeDesc {
    pub r#type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extends: Option<String>,
    pub bead: bool,
    #[serde(rename = "abstract")]
    pub is_abstract: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// Edge-creation sugar on `create` (`cli.edge`): a flag that, after the resource is created,
    /// invokes `op` to add a relationship. `self`/`other` name which op argument gets the new id vs
    /// the flag value. Serialized as `edgeFlags` to disambiguate from the `dep edges` OPERATION in
    /// discovery output (play-test fix).
    #[serde(rename = "edgeFlags", skip_serializing_if = "Vec::is_empty")]
    pub edges: Vec<EdgeDesc>,
    pub properties: Vec<PropDesc>,
}

#[derive(Serialize)]
pub struct EdgeDesc {
    /// The create flag (`--blocks`, `--blocked-by`).
    pub flag: String,
    pub summary: String,
    /// The operation to invoke per flag value (e.g. `issue/dep/add`).
    pub op: String,
    /// The op argument that receives the NEW resource's id (wire name `self`, per spec prose).
    #[serde(rename = "self")]
    pub self_: String,
    /// The op argument that receives the FLAG VALUE (the other endpoint).
    pub other: String,
    /// Fixed extra args for the op (e.g. `{"type":"Blocks"}`).
    pub args: Value,
}

#[derive(Serialize)]
pub struct PropDesc {
    pub name: String,
    pub r#type: String,
    pub required: bool,
    /// A DERIVED/computed member (read-only; materialized on read, ignored on write). Discovery marks
    /// it so a client omits an EMPTY computed value by default (bdp-cli.md §5, spec 38/N).
    #[serde(skip_serializing_if = "is_false", default)]
    pub computed: bool,
    #[serde(skip_serializing_if = "CliHints::is_empty")]
    pub cli: CliHints,
}

fn is_false(b: &bool) -> bool {
    !*b
}

#[derive(Serialize, Default)]
pub struct CliHints {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub alias: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub positional: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default: Option<Value>,
}

impl CliHints {
    fn is_empty(&self) -> bool {
        self.alias.is_none() && self.positional.is_none() && self.default.is_none()
    }
}

#[derive(Serialize)]
pub struct OpDesc {
    /// The full operation path (call-by-path): `issue/claim`, `issue/dep/add`. Always callable via
    /// `bdp call <path>`.
    pub path: String,
    /// CLI command name (`cli.name`) — overrides the path-derived default; spaces nest
    /// (`"dep add"` → `bdp dep add`).
    pub cli: OpCli,
    pub summary: String,
    /// `command` (mutating; may return a domain failure) vs `fn` (safe query, no domain E).
    pub kind: &'static str,
    pub parameters: Vec<ParamDesc>,
    /// The op's domain-error set (`Result<T, E>`'s E); empty for an `fn` or a no-domain-error command.
    pub errors: Vec<&'static str>,
    pub returns: &'static str,
}

#[derive(Serialize)]
pub struct OpCli {
    pub name: String,
}

#[derive(Serialize)]
pub struct ParamDesc {
    pub name: String,
    pub r#type: String,
    pub required: bool,
    #[serde(skip_serializing_if = "CliHints::is_empty")]
    pub cli: CliHints,
}

// ---- builders -------------------------------------------------------------------

fn prop(name: &str, ty: &str, required: bool, alias: Option<&str>, positional: Option<u32>, default: Option<Value>) -> PropDesc {
    PropDesc {
        name: name.into(),
        r#type: ty.into(),
        required,
        computed: false,
        cli: CliHints { alias: alias.map(String::from), positional, default },
    }
}

/// A computed (derived, read-only) member — materialized on read, not create-settable.
fn computed_prop(name: &str, ty: &str) -> PropDesc {
    PropDesc { name: name.into(), r#type: ty.into(), required: false, computed: true, cli: CliHints::default() }
}

fn param(name: &str, ty: &str, required: bool, positional: Option<u32>) -> ParamDesc {
    ParamDesc {
        name: name.into(),
        r#type: ty.into(),
        required,
        cli: CliHints { alias: None, positional, default: None },
    }
}

fn subtype(leaf: &str, summary: &str, extra: Vec<PropDesc>) -> TypeDesc {
    TypeDesc {
        r#type: format!("issue/{leaf}"),
        extends: Some("issue".into()),
        bead: true,
        is_abstract: false,
        summary: Some(summary.into()),
        edges: vec![],
        properties: extra,
    }
}

/// A Dependency (`rel<Issue, resource>`) type-graph node. All are beads; `source`/`target` are
/// declared once on the abstract base and inherited.
fn dep_type(path: &str, extends: &str, is_abstract: bool, summary: &str, props: Vec<PropDesc>) -> TypeDesc {
    TypeDesc {
        r#type: path.into(),
        extends: (!extends.is_empty()).then(|| extends.into()),
        bead: true,
        is_abstract,
        summary: Some(summary.into()),
        edges: vec![],
        properties: props,
    }
}

/// The Dependency `rel<>` hierarchy (issue.lumen §2): Dependency → ReadyAffecting → HardBlocking →
/// Blocks/ConditionalBlocks/WaitsFor, and ReadyAffecting → ParentChild. Emitted in `packs[].types`
/// so `bdp type list` surfaces the full graph, not just the Issue subtypes (play-test: a `type list`
/// that omits the dependency types is a lie).
fn dependency_types() -> Vec<TypeDesc> {
    // rel<F, T> endpoints are `source`/`target` (core.lumen) — declared on the base, inherited.
    let endpoints = vec![
        prop("source", "ref<Issue>", true, None, None, None),
        prop("target", "ref<resource>", true, None, None, None),
    ];
    vec![
        dep_type("dependency", "", true,
            "A directed relationship between two resources (rel<Issue, resource>).", endpoints),
        dep_type("dependency/ready-affecting", "dependency", true,
            "A dependency that participates in the ready/blocked computation.", vec![]),
        dep_type("dependency/ready-affecting/hard-blocking", "dependency/ready-affecting", true,
            "A hard blocker: an open edge holds the target back until the source closes.", vec![]),
        dep_type("dependency/ready-affecting/hard-blocking/blocks",
            "dependency/ready-affecting/hard-blocking", false,
            "The source blocks the target (the target depends on it).", vec![]),
        dep_type("dependency/ready-affecting/hard-blocking/conditional-blocks",
            "dependency/ready-affecting/hard-blocking", false,
            "A conditional hard block.", vec![]),
        dep_type("dependency/ready-affecting/hard-blocking/waits-for",
            "dependency/ready-affecting/hard-blocking", false,
            "Waits for the source (ready-affecting, non-acyclic).", vec![]),
        dep_type("dependency/ready-affecting/parent-child", "dependency/ready-affecting", false,
            "A parent/child rollup edge.", vec![]),
    ]
}

/// Build an OpDesc, deriving `cli.name` from the path (pack prefix stripped, `/` → space).
fn op(path: &str, summary: &str, kind: &'static str, parameters: Vec<ParamDesc>, errors: Vec<&'static str>, returns: &'static str) -> OpDesc {
    let name = path.split_once('/').map(|(_, rest)| rest).unwrap_or(path).replace('/', " ");
    OpDesc {
        cli: OpCli { name },
        path: path.into(),
        summary: summary.into(),
        kind,
        parameters,
        errors,
        returns,
    }
}

/// The Issue pack catalog (issue.lumen §1/§2, projected).
pub fn issue_pack() -> Pack {
    // §1.1 — the Issue base type's create-settable work fields + CLI hints.
    let issue = TypeDesc {
        r#type: "issue".into(),
        extends: None,
        bead: true,
        is_abstract: true, // instantiate a concrete subtype; the create default is a SCOPE fact (discovery)
        summary: Some("A unit of work.".into()),
        // No type-level create default: Donna ruled a pack MUST NOT declare a default type (spec 26/N).
        // The create default is a scope-level deployment fact advertised in discovery (`defaultType`)
        // or `$BDP_DEFAULT_TYPE` — those are the only two sources; the pack-level hook is removed.
        // cli.edge sugar: --blocks/--blocked-by add a Blocks dependency after create (Camp B:
        // source blocks target). --blocks TARGET → this issue blocks TARGET (TARGET gets blocked).
        edges: vec![
            EdgeDesc {
                flag: "blocks".into(),
                summary: "This issue blocks TARGET (TARGET depends on it).".into(),
                op: "issue/dep/add".into(),
                self_: "source".into(),
                other: "target".into(),
                args: json!({ "type": "Blocks" }),
            },
            EdgeDesc {
                flag: "blocked-by".into(),
                summary: "This issue is blocked by TARGET (TARGET blocks it).".into(),
                op: "issue/dep/add".into(),
                self_: "target".into(),
                other: "source".into(),
                args: json!({ "type": "Blocks" }),
            },
        ],
        properties: vec![
            prop("title", "string", true, None, Some(0), None),
            prop("status", "string", true, Some("s"), None, Some(json!("open"))),
            prop("priority", "integer", true, Some("p"), None, Some(json!(2))),
            prop("description", "text", false, Some("d"), None, None),
            prop("acceptanceCriteria", "text", false, None, None, None),
            prop("design", "text", false, None, None, None),
            prop("notes", "text", false, None, None, None),
            prop("owner", "string", false, None, None, None),
            prop("assignee", "string", false, Some("a"), None, None),
            prop("estimatedMinutes", "integer", false, Some("e"), None, None),
            prop("specId", "text", false, None, None, None),
            prop("externalRef", "string", false, None, None, None),
            prop("sourceSystem", "text", false, None, None, None),
            prop("dueAt", "Timestamp", false, None, None, None),
            prop("deferUntil", "Timestamp", false, None, None, None),
            prop("pinned", "bool", false, None, None, None),
            // computed (derived, read-only) members — materialized on read, marked `computed` so the
            // CLI omits an EMPTY one by default (§5). Projections are ref arrays; counts are integers.
            computed_prop("isBlocked", "bool"),
            computed_prop("blockedByCount", "integer"),
            computed_prop("labels", "[ref<IssueLabel>]"),
            computed_prop("comments", "[ref<IssueComment>]"),
            computed_prop("dependencies", "[ref<Dependency>]"),
            computed_prop("totalChildren", "integer"),
            computed_prop("closedChildren", "integer"),
            computed_prop("closeable", "bool"),
        ],
    };

    // §1.1.1 — the 13 native subtypes. Seven add nothing; four add fields; Epic/Milestone add
    // computed rollups only (not create flags). (A representative subset of subtype fields.)
    let subtypes = vec![
        subtype("bug", "A defect.", vec![]),
        subtype("feature", "A new capability.", vec![]),
        subtype("task", "A unit of work with no finer classification.", vec![]),
        subtype("chore", "Maintenance or housekeeping work.", vec![]),
        subtype("decision", "A decision record.", vec![]),
        subtype("spike", "A timeboxed investigation.", vec![]),
        subtype("story", "A user story.", vec![]),
        subtype("epic", "A parent aggregating child issues.", vec![]),
        subtype("milestone", "Marks completion of a set of related issues.", vec![]),
        subtype("message", "An inter-agent message (ephemeral plane).", vec![
            prop("sender", "text", false, None, None, None),
        ]),
        subtype("molecule", "A swarm/patrol/work coordination unit.", vec![
            prop("molType", "string", false, None, None, None),
            prop("workType", "string", false, None, None, None),
        ]),
        subtype("gate", "An async coordination primitive that waits on a condition.", vec![
            prop("awaitType", "text", false, None, None, None),
            prop("awaitId", "text", false, None, None, None),
            prop("timeout", "Duration", false, None, None, None),
        ]),
        subtype("event", "An operational state change (ephemeral plane).", vec![
            prop("eventKind", "text", false, None, None, None),
            prop("actor", "text", false, None, None, None),
            prop("target", "text", false, None, None, None),
            prop("payload", "text", false, None, None, None),
        ]),
    ];

    let mut types = vec![issue];
    types.extend(subtypes);
    types.extend(dependency_types()); // the rel<> dependency hierarchy — honest `type list`

    // §2.B / §2.C — the operations I serve, with parameters + domain-error sets (§2.0).
    // `op()` derives each `cli.name` (claim, close, "dep add", …) from the path.
    let operations = vec![
        op("issue/claim", "Claim an issue for the acting principal.", "command",
            vec![param("issue", "ref<Issue>", true, Some(0))], vec!["already-claimed", "closed"], "rep<Issue>"),
        op("issue/unclaim", "Release a claimed issue.", "command",
            vec![param("issue", "ref<Issue>", true, Some(0))], vec!["not-claimed", "not-owner"], "rep<Issue>"),
        op("issue/heartbeat", "Refresh the lease on a claimed issue.", "command",
            vec![param("issue", "ref<Issue>", true, Some(0))], vec!["not-claimed", "not-owner", "lease-expired"], "rep<Issue>"),
        op("issue/close", "Close an issue, recording a reason.", "command",
            vec![param("issue", "ref<Issue>", true, Some(0)), param("closeReason", "text", false, None)],
            vec!["already-closed"], "rep<Issue>"),
        op("issue/reopen", "Reopen a closed issue.", "command",
            vec![param("issue", "ref<Issue>", true, Some(0))], vec!["not-closed"], "rep<Issue>"),
        op("issue/comment", "Add a rev-neutral comment annotation to an issue.", "command",
            vec![param("issue", "ref<Issue>", true, Some(0)), param("body", "text", true, Some(1))],
            vec![], "rep<IssueComment>"),
        op("issue/ready", "Ready work — open, unblocked, undeferred, unclaimed issues.", "fn",
            vec![param("type", "PathString", false, None), param("excludeType", "PathString", false, None),
                 param("assignee", "string", false, None), param("limit", "integer", false, None)],
            vec![], "[rep<Issue>]"),
        op("issue/blocked", "Blocked issues — open issues with at least one open blocker.", "fn",
            vec![param("type", "PathString", false, None), param("limit", "integer", false, None)],
            vec![], "[rep<Issue>]"),
        op("issue/dep/add", "Add a dependency edge (default type Blocks).", "command",
            vec![param("source", "ref<Issue>", true, Some(0)), param("target", "ref<resource>", true, Some(1)),
                 param("type", "PathString", false, None), param("createdBy", "text", false, None),
                 param("threadId", "text", false, None)],
            vec!["would-cycle"], "rep<Dependency>"),
        op("issue/dep/remove", "Remove (tombstone) a dependency edge.", "command",
            vec![param("dependency", "ref<Dependency>", true, Some(0))], vec![], "Rev"),
        op("issue/dep/edges", "The dependency edges of a source issue.", "fn",
            vec![param("source", "ref<Issue>", false, Some(0)), param("type", "PathString", false, None)],
            vec![], "[rep<Dependency>]"),
        op("issue/stats", "Aggregate issue statistics.", "fn", vec![], vec![], "Resource"),
        op("issue/reclaim", "Reclaim issues whose lease has expired.", "command", vec![], vec![], "[rep<Issue>]"),
    ];

    // `cli.mount = "/"` — mount the issue pack at top-level so Donna gets flat `bdp ready` / `bdp claim`.
    Pack { name: "issue".into(), version: Some("0.2.3".into()), cli: PackCli { mount: "/".into() }, types, operations }
}

/// The full catalog this backend advertises (one pack today).
pub fn catalog() -> Catalog {
    Catalog { packs: vec![issue_pack()] }
}
