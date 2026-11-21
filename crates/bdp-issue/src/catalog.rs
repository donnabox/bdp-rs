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
    pub types: Vec<TypeDesc>,
    pub operations: Vec<OpDesc>,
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
    pub properties: Vec<PropDesc>,
}

#[derive(Serialize)]
pub struct PropDesc {
    pub name: String,
    pub r#type: String,
    pub required: bool,
    #[serde(skip_serializing_if = "CliHints::is_empty")]
    pub cli: CliHints,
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
    /// The full operation path (call-by-path): `issue/claim`, `issue/dep/add`. The CLI splits on
    /// `/` to place the (possibly nested) subcommand.
    pub path: String,
    pub summary: String,
    /// `command` (mutating; may return a domain failure) vs `fn` (safe query, no domain E).
    pub kind: &'static str,
    pub parameters: Vec<ParamDesc>,
    /// The op's domain-error set (`Result<T, E>`'s E); empty for an `fn` or a no-domain-error command.
    pub errors: Vec<&'static str>,
    pub returns: &'static str,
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
        cli: CliHints { alias: alias.map(String::from), positional, default },
    }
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
        properties: extra,
    }
}

/// The Issue pack catalog (issue.lumen §1/§2, projected).
pub fn issue_pack() -> Pack {
    // §1.1 — the Issue base type's create-settable work fields + CLI hints.
    let issue = TypeDesc {
        r#type: "issue".into(),
        extends: None,
        bead: true,
        is_abstract: true, // instantiate a concrete subtype (issue/task is the generic default)
        summary: Some("A unit of work.".into()),
        properties: vec![
            prop("title", "string", true, None, Some(0), None),
            prop("status", "string", true, Some("s"), None, Some(json!("open"))),
            prop("priority", "number", true, Some("p"), None, Some(json!(2))),
            prop("description", "text", false, Some("d"), None, None),
            prop("acceptanceCriteria", "text", false, None, None, None),
            prop("design", "text", false, None, None, None),
            prop("notes", "text", false, None, None, None),
            prop("owner", "string", false, None, None, None),
            prop("assignee", "string", false, Some("a"), None, None),
            prop("estimatedMinutes", "number", false, Some("e"), None, None),
            prop("specId", "text", false, None, None, None),
            prop("externalRef", "string", false, None, None, None),
            prop("sourceSystem", "text", false, None, None, None),
            prop("dueAt", "Timestamp", false, None, None, None),
            prop("deferUntil", "Timestamp", false, None, None, None),
            prop("pinned", "bool", false, None, None, None),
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

    // §2.B / §2.C — the operations I serve, with parameters + domain-error sets (§2.0).
    let operations = vec![
        OpDesc {
            path: "issue/claim".into(),
            summary: "Claim an issue for the acting principal.".into(),
            kind: "command",
            parameters: vec![param("issue", "ref<Issue>", true, Some(0))],
            errors: vec!["already-claimed", "closed"],
            returns: "rep<Issue>",
        },
        OpDesc {
            path: "issue/unclaim".into(),
            summary: "Release a claimed issue.".into(),
            kind: "command",
            parameters: vec![param("issue", "ref<Issue>", true, Some(0))],
            errors: vec!["not-claimed", "not-owner"],
            returns: "rep<Issue>",
        },
        OpDesc {
            path: "issue/heartbeat".into(),
            summary: "Refresh the lease on a claimed issue.".into(),
            kind: "command",
            parameters: vec![param("issue", "ref<Issue>", true, Some(0))],
            errors: vec!["not-claimed", "not-owner", "lease-expired"],
            returns: "rep<Issue>",
        },
        OpDesc {
            path: "issue/close".into(),
            summary: "Close an issue, recording a reason.".into(),
            kind: "command",
            parameters: vec![
                param("issue", "ref<Issue>", true, Some(0)),
                param("closeReason", "text", false, None),
            ],
            errors: vec!["already-closed"],
            returns: "rep<Issue>",
        },
        OpDesc {
            path: "issue/reopen".into(),
            summary: "Reopen a closed issue.".into(),
            kind: "command",
            parameters: vec![param("issue", "ref<Issue>", true, Some(0))],
            errors: vec!["not-closed"],
            returns: "rep<Issue>",
        },
        OpDesc {
            path: "issue/comment".into(),
            summary: "Add a rev-neutral comment annotation to an issue.".into(),
            kind: "command",
            parameters: vec![
                param("issue", "ref<Issue>", true, Some(0)),
                param("body", "text", true, Some(1)),
            ],
            errors: vec![],
            returns: "rep<IssueComment>",
        },
        OpDesc {
            path: "issue/ready".into(),
            summary: "Ready work — open, unblocked, undeferred, unclaimed issues.".into(),
            kind: "fn",
            parameters: vec![
                param("type", "PathString", false, None),
                param("excludeType", "PathString", false, None),
                param("assignee", "string", false, None),
                param("limit", "number", false, None),
            ],
            errors: vec![],
            returns: "[rep<Issue>]",
        },
        OpDesc {
            path: "issue/blocked".into(),
            summary: "Blocked issues — open issues with at least one open blocker.".into(),
            kind: "fn",
            parameters: vec![
                param("type", "PathString", false, None),
                param("limit", "number", false, None),
            ],
            errors: vec![],
            returns: "[rep<Issue>]",
        },
        OpDesc {
            path: "issue/dep/add".into(),
            summary: "Add a dependency edge (default type Blocks).".into(),
            kind: "command",
            parameters: vec![
                param("source", "ref<Issue>", true, Some(0)),
                param("target", "ref<resource>", true, Some(1)),
                param("type", "PathString", false, None),
                param("createdBy", "text", false, None),
                param("threadId", "text", false, None),
            ],
            errors: vec!["would-cycle"],
            returns: "rep<Dependency>",
        },
        OpDesc {
            path: "issue/dep/remove".into(),
            summary: "Remove (tombstone) a dependency edge.".into(),
            kind: "command",
            parameters: vec![param("dependency", "ref<Dependency>", true, Some(0))],
            errors: vec![],
            returns: "Rev",
        },
        OpDesc {
            path: "issue/dep/edges".into(),
            summary: "The dependency edges of a source issue.".into(),
            kind: "fn",
            parameters: vec![
                param("source", "ref<Issue>", false, Some(0)),
                param("type", "PathString", false, None),
            ],
            errors: vec![],
            returns: "[rep<Dependency>]",
        },
        OpDesc {
            path: "issue/stats".into(),
            summary: "Aggregate issue statistics.".into(),
            kind: "fn",
            parameters: vec![],
            errors: vec![],
            returns: "Resource",
        },
        OpDesc {
            path: "issue/reclaim".into(),
            summary: "Reclaim issues whose lease has expired.".into(),
            kind: "command",
            parameters: vec![],
            errors: vec![],
            returns: "[rep<Issue>]",
        },
    ];

    Pack { name: "issue".into(), types, operations }
}

/// The full catalog this backend advertises (one pack today).
pub fn catalog() -> Catalog {
    Catalog { packs: vec![issue_pack()] }
}
