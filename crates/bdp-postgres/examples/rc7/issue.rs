//! Issue-only PostgreSQL experiment. All operations use a locked scope snapshot.
use super::*;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
type Docs = BTreeMap<String, Value>;
const URI: &str = "urn:fixture:issue:v1";

fn local(v: &Value) -> Result<&str> {
    if !v.as_object().is_some_and(|o| o.len() == 1) {
        return Err("local floating target required".into());
    }
    string(v, "id")
}
fn open(d: &Value) -> bool {
    d["body"]["status"] != "closed"
}
fn parent(d: &Value) -> Option<&str> {
    d["body"]["parent"]["id"].as_str()
}
fn refs(ids: &[String]) -> Value {
    Value::Array(ids.iter().map(|id| json!({"id":id})).collect())
}
fn edges(d: &Value) -> Vec<Value> {
    let mut out: Vec<_> = d["body"]["_deps"]
        .as_object()
        .unwrap()
        .values()
        .cloned()
        .collect();
    if let Some(p) = parent(d) {
        out.push(json!({"target":{"id":p},"kind":"parent-child"}));
    }
    out
}
fn project(docs: &Docs, now: &str) -> Result<Docs> {
    let mut children: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (id, d) in docs {
        if let Some(p) = parent(d) {
            if !docs.contains_key(p) {
                return Err("unknown parent".into());
            }
            children.entry(p.into()).or_default().push(id.clone());
        }
    }
    let mut result = Docs::new();
    let mut degree = BTreeMap::new();
    let mut followers: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (id, d) in docs {
        let mut direct = vec![];
        let mut count = 0;
        let deps = edges(d);
        for dep in &deps {
            let target = local(&dep["target"])?;
            let other = docs.get(target).ok_or("unknown target")?;
            let kind = string(dep, "kind")?;
            if matches!(kind, "blocks" | "conditional-blocks" | "parent-child") {
                count += 1;
                followers.entry(target.into()).or_default().push(id.clone());
            }
            let blocks = match kind {
                "blocks" | "conditional-blocks" => open(other),
                "waits-for" => {
                    let kids = children.get(target).map(Vec::as_slice).unwrap_or_default();
                    let gate = &dep["metadata"]["gate"];
                    let any = gate == "any-children";
                    if !gate.is_null() && gate != "all-children" && !any {
                        return Err("unknown waits-for gate".into());
                    }
                    (dep["metadata"]["also_blocks"] == true && open(other))
                        || (kids.iter().any(|k| open(&docs[k]))
                            && !(any && kids.iter().any(|k| !open(&docs[k]))))
                }
                "parent-child" | "relates-to" | "related" | "discovered-from" | "replies-to"
                | "duplicates" | "supersedes" => false,
                _ => return Err("unsupported dependency kind".into()),
            };
            if blocks {
                direct.push(target.to_owned())
            }
        }
        degree.insert(id.clone(), count);
        let mut row = d.clone();
        row["body"].as_object_mut().unwrap().remove("_deps");
        row["computed"] = json!({"dependsOn":deps,"children":refs(children.get(id).map(Vec::as_slice).unwrap_or_default()),
            "blockers":refs(&direct),"blocked":open(d)&&!direct.is_empty()});
        result.insert(id.clone(), row);
    }
    // Visit parents before children. Wait gates never add scheduling arcs.
    let mut queue: VecDeque<_> = degree
        .iter()
        .filter(|(_, n)| **n == 0)
        .map(|(k, _)| k.clone())
        .collect();
    let mut visited = 0;
    while let Some(id) = queue.pop_front() {
        visited += 1;
        let inherited =
            parent(&docs[&id]).is_some_and(|p| result[p]["computed"]["blocked"] == true);
        let deferred = |d: &Value| {
            d["body"]["status"] == "deferred"
                || d["body"]["deferUntil"].as_str().is_some_and(|t| t > now)
        };
        let row = result.get_mut(&id).unwrap();
        if inherited && open(row) {
            row["computed"]["blocked"] = json!(true)
        }
        row["computed"]["ready"] = json!(
            row["body"]["status"] == "open"
                && row["computed"]["blocked"] == false
                && !deferred(row)
                && !parent(row).is_some_and(|p| deferred(&docs[p]))
        );
        for child in followers.get(&id).into_iter().flatten() {
            let n = degree.get_mut(child).unwrap();
            *n -= 1;
            if *n == 0 {
                queue.push_back(child.clone())
            }
        }
    }
    if visited != docs.len() {
        return Err("scheduling cycle".into());
    }
    Ok(result)
}

fn read(op: &str, r: &Value, docs: Docs) -> Result<Value> {
    if matches!(op, "list" | "ready" | "blocked") {
        let mut rows: Vec<_> = docs
            .into_values()
            .filter(|d| op == "list" || d["computed"][op] == true)
            .collect();
        if op == "ready" {
            rows.sort_by_key(|d| d["body"]["priority"].as_u64())
        }
        return Ok(Value::Array(rows));
    }

    let id = string(r, "id")?;
    let doc = docs.get(id).ok_or("unknown issue")?;
    match op {
        "show" => Ok(doc.clone()),
        "tree" => {
            let mut next: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
            for (source, row) in &docs {
                for dep in row["computed"]["dependsOn"].as_array().unwrap() {
                    let target = local(&dep["target"])?;
                    if r["direction"] == "up" {
                        next.entry(target).or_default().push(source)
                    } else {
                        next.entry(source).or_default().push(target)
                    }
                }
            }
            let mut queue = VecDeque::from([(id, 0)]);
            let mut seen = BTreeSet::new();
            let mut out = vec![];
            while let Some((at, depth)) = queue.pop_front() {
                if seen.insert(at) {
                    out.push(json!({"id":at,"depth":depth}));
                    for &neighbor in next.get(at).into_iter().flatten() {
                        queue.push_back((neighbor, depth + 1))
                    }
                }
            }
            Ok(Value::Array(out))
        }
        "depList" => {
            let up = match r.get("direction").and_then(Value::as_str).unwrap_or("down") {
                "up" => true,
                "down" => false,
                _ => return Err("unknown direction".into()),
            };
            let mut out = vec![];
            for (source, row) in docs.iter() {
                for dep in row["computed"]["dependsOn"].as_array().unwrap() {
                    if if up {
                        dep["target"]["id"] == id
                    } else {
                        source == id
                    } {
                        let mut edge = dep.clone();
                        edge["source"] = json!({"id":source});
                        out.push(edge)
                    }
                }
            }
            Ok(Value::Array(out))
        }
        _ => Err("unsupported issue operation".into()),
    }
}

fn edit(b: &mut Value, patch: &Value) -> Result<()> {
    for (k, v) in patch.as_object().ok_or("issue body required")? {
        let valid = match k.as_str() {
            "title" => v.as_str().is_some_and(|t| !t.trim().is_empty()),
            "description" => v.is_string(),
            "status" => matches!(
                v.as_str(),
                Some("open" | "in_progress" | "blocked" | "deferred")
            ),
            "priority" => v.as_u64().is_some_and(|n| n <= 4),
            "issueType" => matches!(
                v.as_str(),
                Some(
                    "bug"
                        | "feature"
                        | "task"
                        | "epic"
                        | "chore"
                        | "decision"
                        | "story"
                        | "spike"
                        | "milestone"
                )
            ),
            "parent" | "assignee" if v.is_null() => {
                b.as_object_mut().unwrap().remove(k);
                continue;
            }
            "parent" => local(v).is_ok(),
            "assignee" => v.as_str().is_some_and(|s| !s.is_empty()),
            "labels" => v.as_array().is_some_and(|a| a.iter().all(Value::is_string)),
            _ => return Err(format!("readonly or unsupported field {k}").into()),
        };
        if !valid {
            return Err(format!("invalid {k}").into());
        }
        b[k] = v.clone()
    }
    string(b, "title")?;
    if b["parent"]["id"]
        .as_str()
        .is_some_and(|p| b["_deps"].get(p).is_some())
    {
        return Err("target already used".into());
    }
    Ok(())
}

fn change(op: &str, r: &Value, docs: &Docs, views: &Docs, now: &str) -> Result<Value> {
    let id = string(r, "id")?;
    let old = docs.get(id);
    if op == "create" {
        if old.is_some() || r["type"] != "Issue" || r.get("ifRev").is_some() {
            return Err("invalid create".into());
        }
        let mut body = json!({"description":"","priority":2,"status":"open","issueType":"task","labels":[],"_deps":{}});
        edit(&mut body, &r["body"])?;
        return Ok(body);
    }
    let d = old.ok_or("unknown issue")?;
    if r.get("ifRev").is_some_and(|rev| *rev != d["rev"]) {
        return Err("revision conflict".into());
    }
    let mut b = d["body"].clone();
    match op {
        "update" => {
            if !open(d) && r["body"].get("status").is_some() {
                return Err("use reopen".into());
            }
            if r["body"].get("status").is_some() {
                b.as_object_mut().unwrap().remove("deferUntil");
            }
            edit(&mut b, &r["body"])?
        }
        "depAdd" | "relate" => {
            let mut dep = if op == "relate" {
                json!({"kind":"relates-to","target":r["target"]})
            } else {
                r["dependency"].clone()
            };
            let to = local(&dep["target"])?.to_owned();
            if dep["kind"] == "parent-child" {
                if dep.as_object().unwrap().len() != 2 {
                    return Err("parent metadata unsupported".into());
                }
                if parent(d).is_some_and(|p| p != to) {
                    return Err("already has parent".into());
                }
                edit(&mut b, &json!({"parent":dep["target"]}))?;
                return Ok(b);
            }
            if to == id || parent(d) == Some(&to) {
                return Err("invalid dependency target".into());
            }
            if dep
                .as_object()
                .unwrap()
                .keys()
                .any(|k| !matches!(k.as_str(), "kind" | "target" | "threadId" | "metadata"))
                || dep.get("metadata").is_some_and(|v| !v.is_object())
                || dep.get("threadId").is_some_and(|v| !v.is_string())
            {
                return Err("invalid dependency".into());
            }
            if let Some(prev) = b["_deps"].get(&to) {
                if prev["kind"] != dep["kind"] {
                    return Err("target already used".into());
                }
                for k in ["metadata", "threadId"] {
                    if dep.get(k).is_none() && prev.get(k).is_some() {
                        dep[k] = prev[k].clone()
                    }
                }
            }
            b["_deps"][to] = dep;
        }
        "depRemove" | "unrelate" => {
            let to = local(&r["target"])?;
            if op == "depRemove" && parent(d) == Some(to) {
                b.as_object_mut().unwrap().remove("parent");
                return Ok(b);
            }
            if op == "unrelate" && b["_deps"][to]["kind"] != "relates-to" {
                return Err("not related".into());
            }
            if b["_deps"].as_object_mut().unwrap().remove(to).is_none() {
                return Err("missing dependency".into());
            }
        }
        "claim" | "release" | "defer" if !open(d) => return Err("issue closed".into()),
        "claim" => {
            let assignee = string(r, "assignee")?;
            if b.get("assignee").is_some_and(|a| a != assignee) {
                return Err("already claimed".into());
            }
            b["assignee"] = json!(assignee);
            b["status"] = json!("in_progress");
            b.as_object_mut().unwrap().remove("deferUntil");
        }
        "release" => {
            if b["assignee"] != r["viewer"] {
                return Err("not assignee".into());
            }
            b.as_object_mut().unwrap().remove("assignee");
            b["status"] = json!("open");
        }
        "defer" => {
            b["status"] = json!("deferred");
            if let Some(until) = r.get("until") {
                b["deferUntil"] = until.clone()
            } else {
                b.as_object_mut().unwrap().remove("deferUntil");
            }
        }
        "close" => {
            if r["force"] != true {
                if open(d)
                    && b["status"] == "in_progress"
                    && b.get("assignee").is_some()
                    && b["assignee"] != r["viewer"]
                {
                    return Err("not assignee".into());
                }
                if docs.values().any(|c| parent(c) == Some(id) && open(c)) {
                    return Err("open children".into());
                }
                if open(d)
                    && !views[id]["computed"]["blockers"]
                        .as_array()
                        .unwrap()
                        .is_empty()
                {
                    return Err("direct blockers".into());
                }
            }
            if !open(d) {
                return Ok(b);
            }
            b["status"] = json!("closed");
            b["closedAt"] = json!(now);
            b["closeReason"] = json!(r["reason"].as_str().unwrap_or(""));
        }
        "reopen" if !open(d) => {
            b["status"] = json!("open");
            for k in ["closedAt", "closeReason", "deferUntil"] {
                b.as_object_mut().unwrap().remove(k);
            }
        }
        "reopen" => (),
        _ => return Err("unsupported mutation".into()),
    }
    Ok(b)
}

async fn snapshot(tx: &Transaction<'_>) -> Result<Docs> {
    let mut docs = Docs::new();
    for row in tx
        .query(
            "SELECT id,doc::text FROM rc7.heads WHERE scope='issue' AND NOT retired",
            &[],
        )
        .await?
    {
        docs.insert(row.get(0), serde_json::from_str(row.get(1))?);
    }
    Ok(docs)
}

pub async fn run(tx: &Transaction<'_>, r: &Value) -> Result<Value> {
    let op = string(r, "op")?;
    tx.query_one(
        "SELECT pg_advisory_xact_lock(hashtextextended('issue',991))",
        &[],
    )
    .await?;
    let installed = tx
        .query_opt(
            "SELECT generation FROM rc7.catalog WHERE scope='issue'",
            &[],
        )
        .await?;
    if op == "install" {
        let mut fixture: Value = serde_json::from_str(include_str!("issue.json"))?;
        fixture["viewer"] = r["viewer"].clone();
        if installed.is_some() || fixture != *r {
            return Err("expected fresh Issue fixture".into());
        }
        return install(tx, "issue", r).await;
    }
    let generation: i64 = installed.ok_or("install issue.json first")?.get(0);
    let viewer = string(r, "viewer")?;
    let write = validate(r, false)?;
    if write {
        let key = string(r, "key")?;
        if let Some(row) = tx
            .query_opt(
                "SELECT request=$3::text::jsonb,reply::text FROM rc7.replays
             WHERE scope='issue' AND viewer=$1 AND key=$2",
                &[&viewer, &key, &r.to_string()],
            )
            .await?
        {
            if !row.get::<_, bool>(0) {
                return Err("key conflict".into());
            }
            return Ok(serde_json::from_str(row.get(1))?);
        }
        if r["generation"].as_i64() != Some(generation) {
            return Err("stale catalog".into());
        }
    }
    let now: String = tx
        .query_one(
            "SELECT to_char(clock_timestamp() AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"')",
            &[],
        )
        .await?
        .get(0);
    if !write {
        let docs = snapshot(tx).await?;
        if op == "cycles" {
            return cycles(&docs);
        }
        return read(op, r, project(&docs, &now)?);
    }
    let reply = if op == "bulk" {
        let commands = r["commands"]
            .as_array()
            .filter(|a| !a.is_empty())
            .ok_or("commands required")?;
        let mut replies = Vec::new();
        for item in commands {
            if !validate(item, true)? {
                return Err("bulk requires writes".into());
            }
            let mut step = item.clone();
            step["viewer"] = json!(viewer);
            replies.push(mutate(tx, &step, &now).await?);
        }
        Value::Array(replies)
    } else {
        mutate(tx, r, &now).await?
    };
    record(tx, r, reply).await
}

async fn mutate(tx: &Transaction<'_>, r: &Value, now: &str) -> Result<Value> {
    let op = string(r, "op")?;
    if op == "defer" && r.get("until").is_some() {
        let until = string(r, "until")?;
        if until.len()!=20 || !until.ends_with('Z') || until<=now ||
          !tx.query_one("SELECT to_char($1::text::timestamptz AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"')=$1",&[&until]).await?.get::<_,bool>(0){
            return Err("expected future UTC timestamp".into())
        }
    }
    let docs = snapshot(tx).await?;
    let views = project(&docs, now)?;
    let id = string(r, "id")?;
    let body = change(op, r, &docs, &views, now)?;
    let mut changes = vec![(id, body)];
    if matches!(op, "relate" | "unrelate")
        || (op == "depAdd" && r["dependency"]["kind"] == "relates-to")
        || (op == "depRemove"
            && docs[id]["body"]["_deps"][local(&r["target"])?]["kind"] == "relates-to")
    {
        let target = if op == "depAdd" {
            local(&r["dependency"]["target"])?
        } else {
            local(&r["target"])?
        };
        let mut reverse = r.clone();
        reverse["id"] = json!(target);
        reverse.as_object_mut().unwrap().remove("ifRev");
        if op == "depAdd" {
            reverse["dependency"]["target"] = json!({"id":id})
        } else {
            reverse["target"] = json!({"id":id})
        }
        let reverse_op = if op == "depRemove" { "unrelate" } else { op };
        changes.push((target, change(reverse_op, &reverse, &docs, &views, now)?));
    }
    for (id, body) in changes {
        let old = docs.get(id);
        if old.is_none_or(|d| d["body"] != body) {
            let rev = old.map_or(1, |d| d["rev"].as_i64().unwrap() + 1);
            tx.execute(
                "INSERT INTO rc7.history VALUES('issue',$1,$2,$3,'Issue',$4::text::jsonb,false)",
                &[&id, &rev, &URI, &body.to_string()],
            )
            .await?;
        }
    }
    let mut after = project(&snapshot(tx).await?, now)?;
    Ok(after.remove(id).ok_or("unknown issue")?)
}

fn validate(r: &Value, nested: bool) -> Result<bool> {
    let op = string(r, "op")?;
    let write = matches!(
        op,
        "bulk"
            | "create"
            | "update"
            | "close"
            | "reopen"
            | "depAdd"
            | "depRemove"
            | "relate"
            | "unrelate"
            | "claim"
            | "release"
            | "defer"
    );
    if nested && op == "bulk" {
        return Err("nested bulk unsupported".into());
    }
    for (key, v) in r.as_object().unwrap() {
        let ok = match key.as_str() {
            "op" => true,
            "viewer" | "scope" => !nested,
            "generation" | "key" => write && !nested,
            "ifRev" => write && !matches!(op, "bulk" | "create") && v.is_u64(),
            "id" => !matches!(op, "bulk" | "ready" | "blocked" | "list" | "cycles"),
            "commands" => op == "bulk",
            "body" => matches!(op, "create" | "update"),
            "type" => op == "create",
            "direction" => matches!(op, "depList" | "tree") && (v == "up" || v == "down"),
            "reason" => matches!(op, "close" | "reopen") && v.is_string(),
            "force" => op == "close" && v.is_boolean(),
            "assignee" => op == "claim",
            "until" => op == "defer",
            "dependency" => op == "depAdd",
            "target" => matches!(op, "depRemove" | "relate" | "unrelate"),
            _ => false,
        };
        if !ok {
            return Err(format!("unsupported or invalid {key}").into());
        }
    }
    Ok(write)
}

// Return a witness per DFS back edge, including on externally damaged input.
fn cycles(docs: &Docs) -> Result<Value> {
    let mut out = vec![];
    let mut done = BTreeSet::new();
    let mut active = BTreeMap::new();
    let mut path = Vec::new();
    for root in docs.keys() {
        let mut stack = vec![(root.clone(), false)];
        while let Some((id, exit)) = stack.pop() {
            if exit {
                active.remove(&id);
                path.pop();
                done.insert(id);
            } else if let Some(&start) = active.get(&id) {
                let mut witness: Vec<String> = path[start..].to_vec();
                witness.push(id);
                out.push(witness);
            } else if !done.contains(&id) {
                active.insert(id.clone(), path.len());
                path.push(id.clone());
                stack.push((id.clone(), true));
                for dep in edges(docs.get(&id).ok_or("unknown target")?) {
                    if matches!(
                        string(&dep, "kind")?,
                        "parent-child" | "conditional-blocks" | "blocks"
                    ) {
                        stack.push((local(&dep["target"])?.to_owned(), false));
                    }
                }
            }
        }
    }
    Ok(json!(out))
}
