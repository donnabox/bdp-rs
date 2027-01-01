use crate::{project::Refusal, rc8::name_segment};
use anyhow::Result;
use clap::Parser;
use std::num::NonZeroU64;
mod edits;
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, clap::ValueEnum)]
enum OutputMode {
    #[default]
    #[value(alias = "text")]
    Markdown,
    Json,
    Jsonl,
    Page,
    Sse,
    #[value(hide = true)]
    Raw,
}
#[derive(Parser)]
#[command(name = "bdp")]
enum Command {
    Scope,
    Service,
    Capabilities,
    Operations,
    Types,
    /// Read all remaining revisions, following the service's snapshot links.
    Revisions {
        id: String,
        /// Window size for each request.
        #[arg(long, short = 'n')]
        limit: Option<NonZeroU64>,
        /// Opaque position from the same resource and scope.
        #[arg(long, alias = "cursor")]
        after: Option<String>,
    },

    /// Read one or more local IDs, optionally pinned as id@revision.
    Show {
        #[arg(required_unless_present = "target", conflicts_with = "target")]
        ids: Vec<String>,
        #[arg(long)]
        target: Option<String>,
        #[command(flatten)]
        projection: Projection,
    },
    /// Create through the verified installed Core operation.
    Create(edits::Create),
    /// Apply independent body and metadata edits in one installed Call.
    Update(edits::Update),
    /// Preview retirement through installed Core. Only --dry-run=false commits.
    Delete {
        #[command(flatten)]
        guard: Guard,
        #[arg(long)]
        /// Commit with the actual preview token unchanged on the same scope and target.
        /// It guards affected incarnations. Keep --if-revision and cascade consent separate.
        /// After a 412, preview and review the deletion again.
        if_affected: Option<String>,
        #[arg(long, num_args=0..=1, require_equals=true, default_missing_value="true")]
        cascade: Option<bool>,
        #[arg(long, num_args=0..=1, require_equals=true, default_missing_value="true")]
        dry_run: Option<bool>,
    },
    /// Read the ordinary population, using installed Core List when visible.
    List {
        #[command(flatten)]
        projection: Projection,
        #[arg(long)]
        include_system: bool,
        /// Request ascending local IDs. Requires installed sort support.
        #[arg(long, conflicts_with = "sort")]
        scan: bool,
        /// Exclusive local ID boundary for --scan.
        #[arg(long, requires = "scan")]
        after_id: Option<String>,
        /// Match this type and its refinements.
        #[arg(long = "type")]
        type_name: Option<String>,
        /// Restrict the match to the exact type.
        #[arg(long)]
        exact_type: Option<String>,
        /// Qualify the type with its package authority.
        #[arg(long)]
        authority: Option<String>,
        /// Match rows with PATH OP JSON. Repeat to require every condition.
        #[arg(long = "where", value_name = "TEST")]
        predicates: Vec<String>,
        /// Ordered CSV keys, each a body-relative field[:desc] or a JSON SortKey.
        #[arg(long)]
        sort: Vec<String>,
        #[arg(long)]
        limit: Option<u64>,
    },
}

#[derive(clap::Args)]
struct Guard {
    #[arg(required_unless_present = "target", conflicts_with = "target")]
    id: Option<String>,
    #[arg(long)]
    target: Option<String>,
    #[arg(long)]
    if_revision: Option<String>,
    /// Supply the complete Core Filter as JSON.
    #[arg(long)]
    precondition: Option<String>,
}

impl Guard {
    fn fields(self) -> Result<Vec<String>> {
        let (id, pin) = reference(
            self.id
                .or(self.target)
                .ok_or_else(|| Refusal("missing target".into()))?,
        )?;
        if pin.is_some() || self.if_revision.as_deref() == Some("") {
            return Err(
                Refusal("use an unpinned target and a nonempty --if-revision".into()).into(),
            );
        }
        let mut fields = vec![format!(r#""target":{}"#, serde_json::json!({"id":id}))];
        if let Some(rev) = self.if_revision {
            fields.push(format!(r#""ifRevision":{}"#, serde_json::to_string(&rev)?));
        }
        if let Some(raw) = self.precondition {
            serde_json::from_str::<&serde_json::value::RawValue>(&raw)
                .map_err(|_| Refusal("invalid precondition".into()))?;
            fields.push(format!(r#""precondition":{raw}"#));
        }
        Ok(fields)
    }
}

#[derive(clap::Args)]
struct Projection {
    /// Include this JSON Pointer from the envelope (repeatable).
    #[arg(long)]
    include: Vec<String>,
    /// Omit this JSON Pointer after inclusion (repeatable).
    #[arg(long)]
    omit: Vec<String>,
    /// Expand one direct reference property (repeatable).
    #[arg(long)]
    expand: Vec<String>,
}

impl Projection {
    fn parse(self) -> Result<Option<serde_json::Value>> {
        use crate::{binding::Failure, selector::Selector};
        let raw = {
            let mut fields = serde_json::Map::new();
            for (key, values) in [
                ("include", self.include),
                ("omit", self.omit),
                ("expand", self.expand),
            ] {
                if !values.is_empty() {
                    fields.insert(key.into(), values.into());
                }
            }
            if fields.is_empty() {
                return Ok(None);
            }
            serde_json::Value::Object(fields).to_string()
        };
        // Unsupported is the local provider's expansion restriction. The
        // selected remote binding has its own independent expansion offer.
        match Selector::parse(&raw) {
            Ok(_) | Err(Failure::Unsupported) => Ok(Some(serde_json::from_str(&raw)?)),
            _ => Err(Refusal("invalid read selector".into()).into()),
        }
    }
}

fn reference(s: String) -> Result<(String, Option<String>)> {
    let (id, rev) = s
        .split_once('@')
        .map_or((s.as_str(), None), |(id, rev)| (id, Some(rev)));
    if !id.split('/').all(name_segment) || rev == Some("") {
        return Err(Refusal("expected a local ID or ID@revision".into()).into());
    }
    Ok((id.into(), rev.map(str::to_owned)))
}

include!("parse.rs");
