//! Validate local floating links and compute inverses on one locked snapshot.
use super::*;
pub(super) fn id(link: &Value) -> Result<&str> {
    if link.as_object().map(|v| v.len()) != Some(1) {
        return Err(invalid("local unpinned reference required"));
    }
    link["id"]
        .as_str()
        .ok_or_else(|| invalid("missing reference id"))
}
pub(super) fn constraint(doc: &Value) -> bool {
    doc["package"] == "memory" && doc["name"] != "Memory"
}
fn terminal(start: &str, field: &str, docs: &Docs) -> Result<String> {
    let mut seen = BTreeSet::new();
    let mut current = start;
    while let Some(link) = docs[current]["body"].get(field) {
        if !seen.insert(current) {
            return Err(invalid(format!("cycle in {field}")));
        }
        current = id(link)?;
        if !docs.get(current).is_some_and(|d| {
            d["package"] == "memory" && (field != "subrequirementOf" || constraint(d))
        }) {
            return Err(invalid("missing or wrong Memory target"));
        }
    }
    Ok(current.to_string())
}
pub(super) fn edges(body: &Value) -> Vec<Value> {
    let mut deps = body["dependencies"].as_array().cloned().unwrap_or_default();
    if let Some(parent) = body.get("parent") {
        deps.push(json!({"kind":"parent-child","target":parent}));
    }
    deps
}
fn inverse(c: &mut Docs, to: &str, field: &str, from: &str) {
    c.get_mut(to).unwrap()[field]
        .as_array_mut()
        .unwrap()
        .push(json!({"id":from}));
}
pub(super) fn compute(docs: &Docs, all: &BTreeMap<String, Resource>) -> Result<Docs> {
    let mut c = Docs::new();
    for (key, d) in docs {
        let mut v = if d["package"] == "memory" {
            json!({"supersedes":[],"isSuperseded":d["body"].get("supersededBy").is_some(),
                "current":{"id":terminal(key,"supersededBy",docs)?}})
        } else {
            json!({"children":[],"dependents":[],"blockedBy":[],"blocks":[],"isBlocked":false})
        };
        if constraint(d) {
            terminal(key, "subrequirementOf", docs)?;
            v["subrequirements"] = json!([]);
            v["requiredBy"] = json!([]);
        }
        c.insert(key.clone(), v);
    }
    let mut incoming: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    let mut degree = BTreeMap::new();
    for (key, d) in docs {
        let b = &d["body"];
        if d["package"] == "memory" {
            for (field, back) in [
                ("supersededBy", "supersedes"),
                ("subrequirementOf", "subrequirements"),
            ] {
                if let Some(to) = b.get(field) {
                    inverse(&mut c, id(to)?, back, key)
                }
            }
            for field in ["references", "externalSources", "requirements", "subjectTo"] {
                for link in b[field].as_array().into_iter().flatten() {
                    let to = id(link)?;
                    if !all.contains_key(to) {
                        return Err(invalid("unresolved link"));
                    }
                    if matches!(field, "requirements" | "subjectTo")
                        && !docs.get(to).is_some_and(constraint)
                    {
                        return Err(invalid("Constraint required"));
                    }
                    if field == "requirements" {
                        inverse(&mut c, to, "requiredBy", key)
                    }
                    if to == key {
                        return Err(invalid("self link"));
                    }
                    if field == "externalSources"
                        && docs.get(to).is_some_and(|v| v["package"] == "memory")
                    {
                        return Err(invalid("reference belongs to source Memory"));
                    }
                }
            }
            continue;
        }
        let mut targets = BTreeSet::new();
        let mut count = 0usize;
        for dep in edges(b) {
            let to = id(&dep["target"])?;
            if key == to
                || !targets.insert(to.to_string())
                || !docs.get(to).is_some_and(|v| v["package"] == "issue")
            {
                return Err(invalid("invalid or duplicate dependency target"));
            }
            inverse(&mut c, to, "dependents", key);
            if dep["kind"] == "parent-child" {
                inverse(&mut c, to, "children", key)
            }
            if matches!(
                dep["kind"].as_str(),
                Some("blocks" | "conditional-blocks" | "parent-child")
            ) {
                count += 1;
                incoming
                    .entry(docs.get_key_value(to).unwrap().0)
                    .or_default()
                    .push(key);
            }
        }
        degree.insert(key.as_str(), count);
    }
    let mut queue: VecDeque<_> = degree
        .iter()
        .filter_map(|(&k, &n)| (n == 0).then_some(k))
        .collect();
    let mut visited = 0;
    let clock = time::OffsetDateTime::now_utc();
    let deferred = |b: &Value| {
        b["status"] == "deferred"
            || b["deferUntil"]
                .as_str()
                .and_then(|s| {
                    time::OffsetDateTime::parse(s, &time::format_description::well_known::Rfc3339)
                        .ok()
                })
                .is_some_and(|t| t > clock)
    };
    while let Some(key) = queue.pop_front() {
        visited += 1;
        let b = &docs[key]["body"];
        let open = |k: &str| docs[k]["body"]["status"] != "closed";
        for dep in edges(b) {
            let to = id(&dep["target"])?;
            let blocks = match dep["kind"].as_str() {
                Some("blocks" | "conditional-blocks") => open(to),
                Some("waits-for") => {
                    let kids = c[to]["children"].as_array().unwrap();
                    let n = kids
                        .iter()
                        .filter(|v| open(v["id"].as_str().unwrap()))
                        .count();
                    let gate = &dep["metadata"]["gate"];
                    if !gate.is_null() && gate != "any-children" && gate != "all-children" {
                        return Err(invalid("unknown waits-for gate"));
                    }
                    (dep["metadata"]["also_blocks"] == true && open(to))
                        || (n > 0 && (gate != "any-children" || n == kids.len()))
                }
                _ => false,
            };
            if blocks {
                inverse(&mut c, key, "blockedBy", to);
                inverse(&mut c, to, "blocks", key);
            }
        }
        let p = b["parent"]["id"].as_str();
        let n = c[key]["blockedBy"].as_array().unwrap().len();
        let blocked = open(key) && (n > 0 || p.is_some_and(|k| c[k]["isBlocked"] == true));
        let row = c.get_mut(key).unwrap();
        row["blockedByCount"] = json!(n);
        row["isBlocked"] = json!(blocked);
        row["ready"] = json!(
            b["status"] == "open"
                && b["closedAt"].is_null()
                && !blocked
                && !deferred(b)
                && !p.is_some_and(|k| deferred(&docs[k]["body"]))
        );
        if matches!(docs[key]["name"].as_str(), Some("Epic" | "Milestone")) {
            let kids = row["children"].as_array().unwrap();
            let total = kids.len();
            let closed = kids
                .iter()
                .filter(|v| !open(v["id"].as_str().unwrap()))
                .count();
            if docs[key]["name"] == "Epic" {
                row["totalChildren"] = json!(total);
                row["closedChildren"] = json!(closed);
            }
            row["closeable"] = json!(total == closed);
        }
        for child in incoming.get(key).into_iter().flatten() {
            let n = degree.get_mut(child).unwrap();
            *n -= 1;
            if *n == 0 {
                queue.push_back(*child);
            }
        }
    }
    if visited != degree.len() {
        return Err(invalid("scheduling cycle"));
    }
    Ok(c)
}
