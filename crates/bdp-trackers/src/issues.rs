use super::*;
use serde_json::Map;
use std::collections::{BTreeMap, HashSet};
use time::{format_description::well_known::Rfc3339, OffsetDateTime};

type Args = Map<String, Value>;
pub(super) fn bad(param: &str, detail: &str) -> BdpError {
    BdpError::InvalidParameter { param: param.into(), detail: detail.into() }
}

// Validate the wire call against the very same declaration used for reflection.
pub(super) fn bind(op: &OperationDecl, request: &Request) -> Result<Args, BdpError> {
    let req: Value = serde_json::from_slice(&request.0 .0).map_err(|_| bad("arguments", "invalid JSON"))?;
    let mut args = Args::new();
    for arg in req["arguments"].as_array().ok_or_else(|| bad("arguments", "expected an array"))? {
        let name = arg["name"].as_str().ok_or_else(|| bad("arguments", "missing name"))?;
        let p = op.parameters.iter().find(|p| p.name == name).ok_or_else(|| bad(name, "unknown argument"))?;
        let ty: Value = serde_json::from_slice(&p.ty.0).expect("generated type");
        let value = &arg["value"];
        match ty["of"].as_str() {
            Some("integer") if value.as_u64().is_some_and(|n| n > 0 || matches!(name, "days" | "limit")) => {}
            Some("string") if value.as_str().is_some_and(|s| !s.trim().is_empty()) => {}
            _ => return Err(bad(name, "invalid argument value or type")),
        }
        if args.insert(name.into(), value.clone()).is_some() {
            return Err(bad(name, "repeated argument"));
        }
    }
    for p in &op.parameters {
        if p.required == Some(true) && !args.contains_key(&p.name) {
            return Err(bad(&p.name, "missing argument"));
        }
    }
    Ok(args)
}

fn description(op: &str) -> &'static str {
    match op {
        "getIssue" => "Read an issue or pull request by repository number.",
        "issue" => "Read a team issue by UUID or identifier.",
        "status" => "Count issues by state, including ready and blocked totals.",
        "state" => "Read an issue's state or another dimension.",
        "ready" => "List open, unblocked work eligible to start.",
        "readyCount" => "Count issues eligible to start.",
        "blocked" => "List active issues with unresolved blockers.",
        "search" => "Find issues by title or ID prefix.",
        "stale" => "List active issues untouched for more than the given days.",
        "findDuplicates" => "Group issues with matching titles, ignoring case and whitespace.",
        "labelList" => "List an issue's labels.",
        "labelListAll" => "Count issues per label.",
        "comments" => "Read issue comments.",
        "children" => "Read direct sub-issues in this scope.",
        "depList" => "List dependency edges in this scope.",
        "depCount" => "Count direct dependency edges in this scope.",
        "depTree" => "Walk dependency edges, visiting each issue once.",
        _ => unreachable!("unknown generated operation"),
    }
}

fn command(op: &str) -> Option<&'static str> {
    match op {
        "depList" => Some("dep list"),
        "depTree" => Some("dep tree"),
        "depCount" => Some("dep count"),
        "labelList" => Some("label list"),
        "labelListAll" => Some("label list-all"),
        _ => None,
    }
}

impl<S: BdpScope> Tracker<S> {
    pub(super) fn declarations(&self) -> Vec<OperationDecl> {
        let list = self.inner.capabilities().iter().any(|c| matches!(c, PrimitiveCapabilities::List(_)));
        let mut ops = Vec::new();
        for (op, params) in self.catalog["operations"].as_object().unwrap() {
            let needs_list = !matches!(
                op.as_str(),
                "getIssue"
                    | "issue"
                    | "state"
                    | "labelList"
                    | "comments"
                    | "children"
                    | "depList"
                    | "depTree"
                    | "depCount"
            );
            let needs_details =
                matches!(op.as_str(), "comments" | "children" | "depList" | "depTree" | "depCount")
                    || (self.package == "linear"
                        && matches!(
                            op.as_str(),
                            "ready" | "readyCount" | "blocked" | "status" | "labelList" | "labelListAll"
                        ));
            if (needs_list && !list) || (needs_details && self.details.is_none()) {
                continue;
            }
            let member_name = format!("{}/{op}", self.package);
            let parameters = params
                .as_array()
                .unwrap()
                .iter()
                .map(|p| {
                    let name = p["name"].as_str().unwrap();
                    let about = match name {
                        "direction" => "down for blockers, up for dependents, both for either.",
                        "depth" => "Maximum levels (1 to 10).",
                        "limit" => "Maximum number of issues.",
                        "days" => "Age in 24-hour days.",
                        "text" => "Title substring or ID prefix.",
                        "assignee" => "GitHub login or Linear display name.",
                        "label" => "Match a label by name.",
                        "dimension" if self.package == "linear" => "state, assignee, title or priority.",
                        "dimension" => "state, assignee, title or stateReason.",
                        _ if self.package == "linear" => "Team issue UUID or identifier.",
                        _ => "Issue number in this repository.",
                    };
                    ParameterDecl {
                        name: name.into(),
                        ty: raw(&p["type"]),
                        required: p["required"].as_bool(),
                        about: Some(about.into()),
                        metadata: Some(raw(&p["metadata"])),
                    }
                })
                .collect();
            ops.push(OperationDecl {
                address: Some(format!("sys/packages/{member_name}")),
                member_name,
                parameters,
                package_authority: Some(self.authority.clone()),
                about: Some(description(op).into()),
                metadata: command(op).map(|name| raw(&json!({"extern":{"cli":{"name":name}}}))),
                safe: Some(true),
                idempotent: Some(true),
                ..Default::default()
            });
        }
        ops
    }

    pub(super) async fn invoke(&self, id: &ResourceId, request: Request) -> Result<Value, BdpError> {
        let decl = self
            .declarations()
            .into_iter()
            .find(|d| d.call_address() == id.id.0.trim_start_matches('/'))
            .ok_or_else(|| BdpError::NotFound(id.clone()))?;
        let args = bind(&decl, &request)?;
        let op = decl.member_name.split_once('/').unwrap().1;
        if op == self.lookup() {
            let value = &args[&decl.parameters[0].name];
            return self.issue_body(&value.as_str().map(str::to_owned).unwrap_or_else(|| value.to_string())).await;
        }
        if let Some(key) = args.get("id").or_else(|| args.get("parent")).and_then(Value::as_str) {
            let row = self.issue_body(key).await?;
            return match op {
                "state" => self.dimension(&row, args.get("dimension").and_then(Value::as_str).unwrap_or("state")),
                "labelList" => Ok(json!(labels(&row)?)),
                _ => self.related(op, &row, &args).await,
            };
        }
        self.scan(op, &args).await
    }

    async fn issue_body(&self, key: &str) -> Result<Value, BdpError> {
        if key.contains('/')
            || key == "sys"
            || (self.package == "github" && !key.parse::<u64>().is_ok_and(|n| n > 0))
        {
            return Err(bad("id", "expected a local tracker issue id"));
        }
        let id = ResourceId::head(Scope::This, Id(key.into()));
        let resource = self.get(&id, None).await?.value.ok_or(BdpError::NotFound(id))?;
        body(&resource)
    }

    fn dimension(&self, row: &Value, field: &str) -> Result<Value, BdpError> {
        let gh = self.package == "github";
        Ok(match field {
            "state" | "status" => {
                if gh {
                    &row["state"]
                } else {
                    &row["state"]["name"]
                }
            }
            "assignee" => &row["assignee"][if gh { "login" } else { "name" }],
            "title" => &row["title"],
            "priority" if !gh => &row["priority"],
            "stateReason" if gh => &row["state_reason"],
            _ => return Err(bad("dimension", "unknown dimension for this tracker")),
        }
        .clone())
    }

    async fn scan(&self, op: &str, args: &Args) -> Result<Value, BdpError> {
        let gh = self.package == "github";
        let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(if op == "ready" { 100 } else { 50 });
        let days = args.get("days").and_then(Value::as_u64).unwrap_or(30);
        let needle = args.get("text").and_then(Value::as_str).unwrap_or("").to_lowercase();
        let now = OffsetDateTime::now_utc();
        let mut counts = BTreeMap::<String, u64>::new();
        let mut groups = BTreeMap::<String, Vec<String>>::new();
        let (mut total, mut ready, mut blocked) = (0u64, 0u64, 0u64);
        let mut rows = vec![];
        let mut after = None;
        let mut seen = HashSet::new();
        loop {
            let page = self
                .inner
                .list(&Filter::default(), None, Page { limit: Some(if gh { 100 } else { 25 }), after, from: None })
                .await?;
            for item in page.value.ok_or_else(|| BdpError::Backend("missing issue page".into()))? {
                let row = body(&item)?;
                if gh && !row["pull_request"].is_null() {
                    continue;
                }
                if let Some(name) = args.get("label").and_then(Value::as_str) {
                    if !labels(&row)?.iter().any(|v| v.eq_ignore_ascii_case(name)) {
                        continue;
                    }
                }
                if let Some(name) = args.get("assignee").and_then(Value::as_str) {
                    let assigned = if gh {
                        row["assignees"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .any(|a| a["login"].as_str().is_some_and(|v| v.eq_ignore_ascii_case(name)))
                    } else {
                        row["assignee"]["name"].as_str().is_some_and(|v| v.eq_ignore_ascii_case(name))
                    };
                    if !assigned {
                        continue;
                    }
                }
                let title = row["title"].as_str().unwrap_or("");
                let id = item.id.id.0.to_string();
                let matches = match op {
                    "search" => {
                        title.to_lowercase().contains(&needle)
                            || id.to_lowercase().starts_with(&needle)
                            || row["identifier"].as_str().is_some_and(|v| v.to_lowercase().starts_with(&needle))
                    }
                    "stale" => {
                        let stamp = row[if gh { "updated_at" } else { "updatedAt" }].as_str().unwrap_or("");
                        let date = OffsetDateTime::parse(stamp, &Rfc3339)
                            .map_err(|_| BdpError::Backend("invalid last update".into()))?;
                        active(&row, gh)
                            && (now - date).whole_nanoseconds() > i128::from(days) * 86_400_000_000_000
                    }
                    "labelListAll" => {
                        for label in labels(&row)? {
                            *counts.entry(label).or_default() += 1;
                        }
                        false
                    }
                    "findDuplicates" => {
                        let normalized = title.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase();
                        if !normalized.is_empty() {
                            groups.entry(normalized).or_default().push(id.clone());
                        }
                        false
                    }
                    "status" | "ready" | "blocked" | "readyCount" => {
                        let state = self.dimension(&row, "state")?;
                        let name =
                            state.as_str().ok_or_else(|| BdpError::Backend("missing issue state".into()))?;
                        *counts.entry(name.to_owned()).or_default() += 1;
                        total += 1;
                        let is_blocked = active(&row, gh)
                            && if gh {
                                row["issue_dependencies_summary"]["blocked_by"]
                                    .as_u64()
                                    .ok_or_else(|| BdpError::Backend("missing GitHub blocker count".into()))?
                                    > 0
                            } else {
                                row["hasActiveBlocker"]
                                    .as_bool()
                                    .ok_or_else(|| BdpError::Backend("missing Linear blocker status".into()))?
                            };
                        let is_ready = !is_blocked
                            && if gh {
                                active(&row, true)
                            } else {
                                row["state"]["type"] == "unstarted" && row["snoozedUntilAt"].is_null()
                            };
                        ready += u64::from(is_ready);
                        blocked += u64::from(is_blocked);
                        (op == "ready" && is_ready) || (op == "blocked" && is_blocked)
                    }
                    _ => return Err(bad("operation", "unrecognized collection command")),
                };
                if matches {
                    rows.push(json!({"id":{"id":id},"type":format!("{}/issue",self.package),
                        "authority":{"scope":"uri","id":self.authority.id.0.as_ref()},"body":row}));
                    if limit > 0 && rows.len() as u64 >= limit {
                        return Ok(json!({"items":rows}));
                    }
                }
            }
            after = page.protocol.cursor;
            match &after {
                None => break,
                Some(c) if !seen.insert(c.clone()) => {
                    return Err(BdpError::Backend("repeated tracker cursor".into()))
                }
                _ => {}
            }
        }
        Ok(match op {
            "readyCount" => json!(ready),
            "status" => json!({"total":total,"byStatus":counts,"ready":ready,"blocked":blocked}),
            "labelListAll" => Value::Array(
                counts.into_iter().map(|(label, count)| json!({ "label":label,"count":count })).collect(),
            ),
            "findDuplicates" => Value::Array(
                groups
                    .into_iter()
                    .filter(|(_, ids)| ids.len() > 1)
                    .map(|(title, ids)| json!({"title":title,"ids":ids}))
                    .collect(),
            ),
            _ => json!({"items":rows}),
        })
    }
}

fn active(row: &Value, github: bool) -> bool {
    if github {
        row["state"] == "open"
    } else {
        !matches!(row["state"]["type"].as_str(), Some("completed" | "canceled" | "duplicate"))
    }
}

fn body(resource: &Resource) -> Result<Value, BdpError> {
    serde_json::from_slice(&resource.body.0).map_err(|_| BdpError::Backend("invalid tracker issue".into()))
}

fn labels(row: &Value) -> Result<Vec<String>, BdpError> {
    row["labels"]
        .as_array()
        .ok_or_else(|| BdpError::Backend("missing labels".into()))?
        .iter()
        .map(|l| {
            l.as_str()
                .or_else(|| l["name"].as_str())
                .map(str::to_owned)
                .ok_or_else(|| BdpError::Backend("invalid label".into()))
        })
        .collect()
}
