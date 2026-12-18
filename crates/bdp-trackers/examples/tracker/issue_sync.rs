//! Experimental issue.sync binding. An invocation owns exactly one replay slot.
use super::*;
use futures_util::{stream, StreamExt, TryStreamExt};
use relationships::{inventory, local, number, targets};
use tokio::sync::Semaphore;

// Each issue joins four read-only relationship requests. Share this
// budget across simultaneous walks and point reads in the provider.
const MAX_PROJECTIONS: usize = 4;
static PROJECTIONS: Semaphore = Semaphore::const_new(MAX_PROJECTIONS);

pub(super) const PREFIX: &str = "sys/packages/issue/sync/";
use bdp_sync::contract::{self, utc_second};
const BLOCKED: &str = "status::blocked";
const FIELDS: [&str; 6] = [
    "title",
    "description",
    "status",
    "blocked",
    "assignee",
    "labels",
];
type Result<T> = std::result::Result<T, BdpError>;

pub(super) fn operations() -> Vec<OperationDecl> {
    contract::operations(PREFIX, |name| {
        let mut limits = json!({"fields":FIELDS,"statuses":["open","closed"],"dependencyKinds":["Blocks","ParentChild"],"maxDependencyEdits":1,"mixedEdits":false,"ifRevision":false});
        if name == "fetchIssues" {
            limits["since"] = json!(true);
        }
        if name == "createIssue" {
            limits["statuses"] = json!(["open"]);
            limits["dependencyKinds"] = json!([]);
            limits["maxDependencyEdits"] = json!(0);
        }
        limits
    })
}
fn target(v: &Value) -> Result<u64> {
    number(local(v)?).map_err(|_| invalid())
}
fn invalid() -> BdpError {
    refuse(400, "invalid-parameter")
}
fn items<'a>(a: &'a Value, key: &str) -> Result<&'a [Value]> {
    match a.get(key) {
        None => Ok(&[]),
        Some(Value::Array(v)) => Ok(v),
        _ => Err(invalid()),
    }
}
fn link(n: u64, d: &Value) -> Result<(u64, u64, &str)> {
    let peer = target(&d["peer"])?;
    if peer == n || d.as_object().is_none_or(|o| o.len() != 3) {
        return Err(invalid());
    }
    let kind = d["kind"]
        .as_str()
        .filter(|k| matches!(*k, "Blocks" | "ParentChild"))
        .ok_or_else(unsupported)?;
    match d["direction"].as_str() {
        Some("outgoing") => Ok((n, peer, kind)),
        Some("incoming") => Ok((peer, n, kind)),
        _ => Err(invalid()),
    }
}
// GitHub lists updates strictly after its bound. Back up by one
// second for ties, falling back to an unbounded walk at year one.
fn github_since(bound: &str) -> Result<Option<String>> {
    use time::{format_description::well_known::Rfc3339, Duration, OffsetDateTime};
    let t = OffsetDateTime::parse(bound, &Rfc3339).map_err(|_| invalid())?;
    if bound == "0001-01-01T00:00:00Z" {
        return Ok(None);
    }
    let prior = t.checked_sub(Duration::SECOND).ok_or_else(invalid)?;
    Ok(Some(prior.format(&Rfc3339).map_err(|_| invalid())?))
}

fn updated_at(row: &Value) -> Result<String> {
    let bad = || fail("missing or invalid GitHub updated_at");
    let raw = row["updated_at"].as_str().ok_or_else(bad)?;
    let stamp =
        if let Some((prefix, fraction)) = raw.strip_suffix('Z').and_then(|s| s.split_once('.')) {
            if fraction.is_empty() || !fraction.bytes().all(|b| b.is_ascii_digit()) {
                return Err(bad());
            }
            format!("{prefix}Z")
        } else {
            raw.to_owned()
        };
    if !utc_second(&stamp) {
        return Err(bad());
    }
    Ok(stamp)
}

pub(super) fn validate(name: &str, a: &Value, live: bool) -> Result<()> {
    if !contract::valid(name, a) {
        return Err(invalid());
    }
    if a.get("ifRevision").is_some() {
        return Err(unsupported());
    }
    if name == "fetchIssues" {
        if a.get("since")
            .is_some_and(|s| !s.as_str().is_some_and(utc_second))
        {
            return Err(invalid());
        }
        return Ok(());
    }
    let create = name == "createIssue";
    if create {
        if !items(a, "dependencies")?.is_empty() {
            return Err(unsupported());
        }
    } else {
        let n = target(&a["target"])?;
        if name == "fetchIssue" {
            return Ok(());
        }
        let add = items(a, "addDependencies")?;
        let remove = items(a, "removeDependencies")?;
        if add.len() + remove.len() > 0 {
            if add.len() + remove.len() != 1 || a.get("fields").is_some() {
                return Err(unsupported());
            }
            link(n, add.iter().chain(remove).next().unwrap())?;
            return Ok(());
        }
    }
    let mut f = a["fields"].as_object().ok_or_else(invalid)?.clone();
    if f.is_empty() || create && !f.contains_key("title") {
        return Err(invalid());
    }
    if f.keys().any(|k| !FIELDS.contains(&k.as_str())) {
        return Err(unsupported());
    }
    if f.remove("blocked").is_some_and(|v| !v.is_boolean()) {
        return Err(invalid());
    }
    let v = Value::Object(f);
    native_fields(&v, create)?;
    if v["labels"].as_array().is_some_and(|ls| {
        ls.iter()
            .any(|s| s.as_str().unwrap().eq_ignore_ascii_case(BLOCKED))
    }) {
        return Err(unsupported());
    }
    if live
        && (v
            .get("title")
            .is_some_and(|s| !s.as_str().unwrap().starts_with(MARKER))
            || v.as_object()
                .unwrap()
                .values()
                .filter_map(Value::as_str)
                .any(|s| s.contains('@')))
    {
        return Err(invalid());
    }
    Ok(())
}
fn observed(row: &Value) -> Result<Value> {
    // Indexing a missing key yields JSON null, which would authorize a clear.
    let description = row
        .get("body")
        .ok_or_else(|| fail("missing GitHub issue body"))?;
    if !row["title"].is_string()
        || !(description.is_null() || description.is_string())
        || !matches!(row["state"].as_str(), Some("open" | "closed"))
    {
        return Err(fail("unsupported native issue"));
    }
    let mut fields = json!({"title":row["title"],"description":description,"status":row["state"]});
    let mut labels = vec![];
    let mut blocked = false;
    for l in row["labels"]
        .as_array()
        .ok_or_else(|| fail("missing labels"))?
    {
        let s = l["name"].as_str().ok_or_else(|| fail("invalid label"))?;
        if s.eq_ignore_ascii_case(BLOCKED) {
            blocked = true
        } else {
            labels.push(s)
        }
    }
    labels.sort();
    fields["labels"] = json!(labels);
    fields["blocked"] = blocked.into();
    if let Some(users) = row["assignees"].as_array() {
        match users.as_slice() {
            [] => fields["assignee"] = Value::Null,
            [u] if u["login"].is_string() => fields["assignee"] = u["login"].clone(),
            _ => {}
        }
    }
    Ok(fields)
}
async fn projected(g: &Github, row: &Value) -> Result<Value> {
    g.resource(row)?;
    if !row["pull_request"].is_null() {
        return Err(refuse(404, "not-found"));
    }
    let n = row["number"].as_u64().ok_or_else(invalid)?;
    let id = row["id"].as_u64().ok_or_else(invalid)?;
    let fields = observed(row)?;
    let _slot = PROJECTIONS
        .acquire()
        .await
        .map_err(|_| fail("projection budget closed"))?;
    let mut deps = vec![];
    let parent_path = format!("/{n}/parent");
    let (blocks, blocking, children, parent) = tokio::join!(
        targets(g, n, "Blocks"),
        targets(g, n, "dependencies/blocking"),
        targets(g, n, "ParentChild"),
        g.read(&parent_path)
    );
    let parents = match parent {
        Ok((p, _)) => {
            g.resource(&p)?;
            vec![p["number"].as_u64().ok_or_else(invalid)?]
        }
        Err(BdpError::NotFound(_)) => vec![],
        Err(e) => return Err(e),
    };
    for (kind, direction, peers) in [
        ("Blocks", "outgoing", blocks?),
        ("Blocks", "incoming", blocking?),
        ("ParentChild", "outgoing", children?),
        ("ParentChild", "incoming", parents),
    ] {
        for peer in peers {
            deps.push(json!({"kind":kind,"direction":direction,"peer":{"id":peer.to_string()}}))
        }
    }
    Ok(
        json!({"ref":{"id":n.to_string()},"fields":fields,"identifier":id.to_string(),"updatedAt":updated_at(row)?,"url":row["html_url"],"dependencies":deps}),
    )
}
impl IssueSync {
    pub(super) async fn issue_sync(&self, name: &str, a: &Value) -> Result<Value> {
        validate(name, a, self.live_mode())?;
        let g = self.source(false).await?;
        if name == "fetchIssues" {
            let since = a["since"].as_str();
            // A changing upstream can repeat a row across pages. Keep one
            // observation per issue, taking the later page on timestamp ties.
            let mut visible = std::collections::BTreeMap::<u64, (String, Value)>::new();
            let upstream = since.map(github_since).transpose()?.flatten();
            for row in inventory(&g, upstream.as_deref()).await? {
                if !row["pull_request"].is_null() {
                    continue;
                }
                g.resource(&row)?;
                let n = row["number"]
                    .as_u64()
                    .ok_or_else(|| fail("missing issue number"))?;
                let stamp = updated_at(&row)?;
                if let Some((prev, old)) = visible.get(&n) {
                    if old["id"] != row["id"] {
                        return Err(fail("issue identity changed during walk"));
                    }
                    if prev > &stamp {
                        continue;
                    }
                }
                visible.insert(n, (stamp, row));
            }
            // Borrow the client and buffer in issue order. On failure the
            // stream drops its pending futures and the entire partial result.
            let rows = visible
                .into_values()
                .filter(move |(stamp, _)| since.is_none_or(|t| stamp.as_str() >= t));
            let client = &g;
            let out = stream::iter(rows)
                .map(|(_, row)| async move { projected(client, &row).await })
                .buffered(MAX_PROJECTIONS)
                .try_collect::<Vec<_>>()
                .await?;
            return Ok(Value::Array(out));
        }
        let create = name == "createIssue";
        let mut n = if create { 0 } else { target(&a["target"])? };
        let mut expect = None;
        let mut expected_id = None;
        if let Some(fields) = a.get("fields") {
            let mut edit = fields.clone();
            let mut old = json!({"labels":[],"blocked":false});
            if !create {
                let (row, _) = g.read(&format!("/{n}")).await?;
                g.resource(&row)?;
                expected_id = row["id"].as_u64();
                old = observed(&row)?;
            }
            let block = edit.as_object_mut().unwrap().remove("blocked");
            if block.is_some() || edit.get("labels").is_some() {
                let mut ls = edit
                    .get("labels")
                    .unwrap_or(&old["labels"])
                    .as_array()
                    .unwrap()
                    .clone();
                if block.as_ref().unwrap_or(&old["blocked"]) == true {
                    ls.push(json!(BLOCKED))
                }
                edit["labels"] = Value::Array(ls);
            }
            let req = if create {
                json!({"body":edit})
            } else {
                json!({"target":a["target"],"body":{"kind":"merge","value":edit}})
            };
            let rep = self.write_issue(&req, create).await?;
            let returned = target(&rep["id"]).map_err(|_| fail("invalid write response"))?;
            if !create && returned != n {
                return Err(fail("unexpected issue in write response"));
            }
            n = returned;
            if create {
                expected_id = rep["body"]["id"].as_u64()
            }
        } else if name == "updateIssue" {
            let add = items(a, "addDependencies")?;
            let remove = items(a, "removeDependencies")?;
            let dep = add.first().or(remove.first()).ok_or_else(invalid)?;
            let (x, y, k) = link(n, dep)?;
            // Ensure semantics under the explicitly selected single writer.
            let src = self.checked_issue(&g, x).await?;
            let dst = self.checked_issue(&g, y).await?;
            expected_id = Some(if n == x { src } else { dst });
            let present = targets(&g, x, k).await?.contains(&y);
            if !add.is_empty() && !present {
                if k == "ParentChild" {
                    match g.read(&format!("/{y}/parent")).await {
                        Err(BdpError::NotFound(_)) => {}
                        Ok(_) => return Err(refuse(409, "already-exists")),
                        Err(e) => return Err(e),
                    }
                }
                self.relationship("create",&json!({"source":{"id":x.to_string()},"target":{"id":y.to_string()},"type":format!("issue/{k}")})).await?;
            } else if add.is_empty() && present {
                self.relationship(
                    "delete",
                    &json!({"target":{"id":format!("edge-{k}-{x}-{y}")},"dryRun":false}),
                )
                .await?;
            }
            expect = Some((dep, !add.is_empty()));
        }
        let (row, _) = g.read(&format!("/{n}")).await.map_err(|e| {
            if name == "fetchIssue" {
                e
            } else {
                fail("write readback unavailable")
            }
        })?;
        if row["number"] != n || expected_id.is_some_and(|id| row["id"] != id) {
            return Err(fail("identity changed"));
        }
        let result = projected(&g, &row).await.map_err(|e| {
            if name == "fetchIssue" {
                e
            } else {
                fail("write projection unavailable")
            }
        })?;
        if let Some((dep, present)) = expect {
            if result["dependencies"].as_array().unwrap().contains(dep) != present {
                return Err(fail("link readback uncertain"));
            }
        }
        if let Some(fields) = a["fields"].as_object() {
            for (key, val) in fields {
                let mut desired = val.clone();
                if key == "labels" {
                    desired
                        .as_array_mut()
                        .unwrap()
                        .sort_by(|a, b| a.as_str().cmp(&b.as_str()))
                }
                if result["fields"].get(key) != Some(&desired) {
                    return Err(fail("write readback differs"));
                }
            }
        }
        Ok(result)
    }
}
