use super::*;
use graph::{constraint, edges, id};

fn pick(v: &Value, keys: &[&str]) -> Value {
    Value::Object(
        keys.iter()
            .filter_map(|&k| v.get(k).map(|x| (k.into(), x.clone())))
            .collect(),
    )
}
fn append(b: &mut Value, field: &str, target: &str) {
    let list = b
        .as_object_mut()
        .unwrap()
        .entry(field)
        .or_insert(json!([]))
        .as_array_mut()
        .unwrap();
    let link = json!({"id":target});
    if !list.contains(&link) {
        list.push(link)
    }
}
fn bound(a: &Value, k: &str, default: usize) -> Result<usize> {
    match a.get(k) {
        Some(n) => n
            .as_u64()
            .and_then(|v| v.try_into().ok())
            .ok_or_else(|| invalid("nonnegative integer required")),
        None => Ok(default),
    }
}
impl Snapshot {
    pub fn plan(&self, op: &ResourceId, request: &Request) -> Result<Plan> {
        let path = op
            .id
            .0
            .trim_start_matches('/')
            .strip_prefix("sys/packages/")
            .ok_or_else(|| invalid("unknown package"))?;
        let (p, _) = path
            .split_once('/')
            .ok_or_else(|| invalid("missing operation"))?;
        let (name, spec) = catalog()[p]["operations"]
            .as_object()
            .and_then(|ops| ops.iter().find(|(_, op)| op["path"] == path))
            .ok_or_else(|| BdpError::NotFound(op.clone()))?;
        let name = name.as_str();
        if spec.is_null() || !self.issues && (p == "issue" || name == "forget") {
            return Err(BdpError::NotFound(op.clone()));
        }
        let req: Value = serde_json::from_slice(&request.0 .0).map_err(invalid)?;
        let a = &req["arguments"];
        let args = a.as_object().ok_or_else(|| invalid("expected arguments"))?;
        let params = spec["args"].as_array().unwrap();
        for k in args.keys() {
            if !params.iter().any(|d| d["name"] == *k) {
                return Err(invalid(format!("unknown argument {k}")));
            }
        }
        for param in params {
            let k = param["name"].as_str().unwrap();
            match args.get(k) {
                None if param["required"] == true => return Err(invalid(format!("missing {k}"))),
                Some(v) => check(param["ty"].as_str().unwrap(), v)?,
                _ => (),
            }
        }
        if p == "memory" {
            self.memory(name, a)
        } else {
            self.issue(
                name,
                a,
                req.pointer("/provenance/principals/0/id")
                    .and_then(Value::as_str),
            )
        }
    }
    fn require(&self, key: &str, pack: &str) -> Result<&Value> {
        self.docs
            .get(key)
            .filter(|d| d["package"] == pack)
            .ok_or_else(|| BdpError::NotFound(local(key)))
    }
    fn guard<'a>(&self, r: &'a Value) -> Result<&'a str> {
        let key = r["id"]
            .as_str()
            .filter(|s| {
                !s.is_empty() && *s != "sys" && !s.starts_with("sys/") && !s.starts_with('/')
            })
            .ok_or_else(|| invalid("invalid target"))?;
        if r.as_object()
            .unwrap()
            .keys()
            .any(|k| k != "id" && k != "rev")
        {
            return Err(invalid("expected local owner"));
        }
        if let Some(pin) = r.get("rev") {
            let current = self
                .rows
                .get(key)
                .and_then(|s| s.id.rev.as_ref())
                .map(|r| r.0.as_ref());
            if current.is_none() || current != pin.as_str() {
                return Err(BdpError::PreconditionFailed {
                    id: local(key),
                    detail: "revision changed".into(),
                });
            }
        }
        Ok(key)
    }
    fn summary(&self, k: &str) -> Value {
        let mut out = pick(&self.docs[k]["body"], &["title", "status"]);
        out["ref"] = json!({"id":k});
        out
    }
    fn memory(&self, name: &str, a: &Value) -> Result<Plan> {
        if name == "memories" {
            let q = a["searchText"].as_str().unwrap_or("").to_lowercase();
            return Ok(Plan::read(Value::Array(
                self.docs
                    .iter()
                    .filter(|(k, d)| {
                        d["package"] == "memory"
                            && [
                                k.as_str(),
                                d["body"]["title"].as_str().unwrap_or(""),
                                d["body"]["body"].as_str().unwrap_or(""),
                            ]
                            .iter()
                            .any(|s| s.to_lowercase().contains(&q))
                    })
                    .map(|(k, _)| self.summary(k))
                    .collect(),
            )));
        }
        if name == "remember" {
            let generated = uuid::Uuid::new_v4().to_string();
            let k = if a.get("key").is_some() {
                self.guard(&a["key"])?
            } else {
                &generated
            };
            if a["title"] == "" {
                return Err(invalid("empty title"));
            }
            let existing = self.rows.contains_key(k);
            let mut b = if existing {
                self.require(k, "memory")?["body"].clone()
            } else {
                json!({"body":""})
            };
            b["title"] = a["title"].clone();
            if let Some(v) = a.get("body") {
                b["body"] = v.clone()
            }
            let result = Answer::Data(pick(&b, &["title", "body", "status"]));
            let writes = if existing {
                self.put(k, b, None)?.into_iter().collect()
            } else {
                vec![Write::Create {
                    requested: Some(RequestedId::Exact(Id(k.into()))),
                    body: CreateBody {
                        r#type: Kind("memory/memory".into()),
                        authority: Some(authority("memory")),
                        body: raw(&b),
                        metadata: None,
                    },
                }]
            };
            return Ok(Plan { writes, result });
        }
        if name == "createReference" {
            let from = a["source"]["id"].as_str().unwrap();
            let (owner, link, field) = if self.require(from, "memory").is_ok() {
                ("source", "referent", "references")
            } else {
                ("referent", "source", "externalSources")
            };
            let k = self.guard(&a[owner])?;
            let mut b = self.require(k, "memory")?["body"].clone();
            append(&mut b, field, id(&a[link])?);
            return self.owner(k, b);
        }
        let (owner, link, field) = match name {
            "supersedeMemory" => ("old", "new", "supersededBy"),
            "createRequires" => ("dependent", "dependency", "requirements"),
            "createSubrequirement" => ("child", "parent", "subrequirementOf"),
            "createSubjectTo" => ("subject", "constraint", "subjectTo"),
            "recall" | "forget" => ("key", "", ""),
            "listSubjects" => ("constraint", "", ""),
            "listConstraints" => ("subject", "", ""),
            _ => ("root", "", ""),
        };
        let k = self.guard(&a[owner])?;
        if !self.rows.contains_key(k) {
            return Err(BdpError::NotFound(local(k)));
        }
        if !matches!(name, "listReferences" | "listReferencedBy") {
            let doc = self.require(k, "memory")?;
            if matches!(
                name,
                "createRequires"
                    | "createSubrequirement"
                    | "listRequirements"
                    | "listRequiredBy"
                    | "getSubrequirements"
                    | "getParent"
                    | "listSubjects"
            ) && !constraint(doc)
            {
                return Err(invalid("expected Constraint"));
            }
            let mut b = doc["body"].clone();
            if !field.is_empty() {
                let target = id(&a[link])?;
                if matches!(field, "requirements" | "subjectTo") {
                    append(&mut b, field, target)
                } else if b.get(field).is_some() {
                    return Err(invalid("owner already linked"));
                } else {
                    b[field] = json!({"id":target});
                }
                return self.owner(k, b);
            }
            if name == "recall" {
                return Ok(Plan::read(pick(&b, &["title", "body", "status"])));
            }
            if name == "forget" {
                return Ok(Plan {
                    writes: vec![Write::Delete {
                        target: local(k),
                        guards: Guards::default(),
                    }],
                    result: Answer::Forgotten,
                });
            }
        }
        let mut links: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (key, d) in self.docs.iter().filter(|(_, d)| d["package"] == "memory") {
            for f in [
                "references",
                "externalSources",
                "requirements",
                "subrequirementOf",
                "subjectTo",
                "supersededBy",
            ] {
                if name == "listConstraints" && ((key == k) != (f == "subjectTo")) {
                    continue;
                }
                let reverse = match (name, f) {
                    ("listReferences", "references")
                    | ("listReferencedBy", "externalSources")
                    | ("getSuccessorChain", "supersededBy")
                    | ("listRequirements" | "listConstraints", "requirements")
                    | ("listRequiredBy", "subrequirementOf")
                    | ("getParent", "subrequirementOf")
                    | ("listConstraints", "subjectTo") => false,
                    ("listReferencedBy", "references")
                    | ("listReferences", "externalSources")
                    | ("listSupersedes", "supersededBy")
                    | ("listRequiredBy", "requirements")
                    | (
                        "listRequirements" | "listConstraints" | "getSubrequirements",
                        "subrequirementOf",
                    )
                    | ("listSubjects", "subjectTo") => true,
                    _ => continue,
                };
                if let Some(v) = d["body"].get(f) {
                    for r in v
                        .as_array()
                        .map(Vec::as_slice)
                        .unwrap_or(std::slice::from_ref(v))
                    {
                        let (from, to) = if reverse {
                            (id(r)?, key.as_str())
                        } else {
                            (key.as_str(), id(r)?)
                        };
                        links.entry(from.into()).or_default().push(to.into());
                    }
                }
            }
        }
        let depth = bound(
            a,
            "depth",
            if matches!(
                name,
                "listReferences"
                    | "getSuccessorChain"
                    | "getSubrequirements"
                    | "listRequirements"
                    | "listConstraints"
            ) {
                1000
            } else {
                1
            },
        )?;
        let mut seen = BTreeSet::from([k.to_string()]);
        let mut queue = VecDeque::from([(k.to_string(), 0)]);
        let mut result = vec![];
        while let Some((current, n)) = queue.pop_front() {
            if n >= depth {
                continue;
            }
            for next in links.get(&current).into_iter().flatten() {
                if seen.insert(next.clone()) {
                    result.push(
                        if matches!(name, "listReferences" | "listReferencedBy" | "listSubjects") {
                            self.wire(next)?
                        } else {
                            self.summary(next)
                        },
                    );
                    queue.push_back((next.clone(), n + 1))
                }
            }
        }
        Ok(Plan::read(Value::Array(result)))
    }
}

fn expired(b: &Value, clock: time::OffsetDateTime) -> Result<bool> {
    let Some(s) = b.get("leaseExpiresAt") else {
        return Ok(false);
    };
    Ok(time::OffsetDateTime::parse(
        s.as_str()
            .ok_or_else(|| invalid("expected lease timestamp"))?,
        &time::format_description::well_known::Rfc3339,
    )
    .map_err(invalid)?
        <= clock)
}
fn renew(b: &mut Value, clock: time::OffsetDateTime) {
    b["leaseExpiresAt"] = json!((clock + time::Duration::hours(1))
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap());
}
fn clear_lease(b: &mut Value) {
    for field in ["heartbeatAt", "leaseExpiresAt", "leaseGrantedNode"] {
        b.as_object_mut().unwrap().remove(field);
    }
}
fn release(b: &mut Value) {
    clear_lease(b);
    b.as_object_mut().unwrap().remove("assignee");
    b["status"] = json!("open");
}
impl Snapshot {
    fn issue(&self, name: &str, a: &Value, actor: Option<&str>) -> Result<Plan> {
        let mut ids: Vec<_> = self
            .docs
            .iter()
            .filter(|(_, d)| d["package"] == "issue")
            .map(|(k, _)| k.as_str())
            .collect();
        let clock = time::OffsetDateTime::now_utc();
        if name == "reclaimIssues" {
            let filter = a
                .get("where")
                .map(|v| bdp_protocol::wire::filter_from_json(&v.to_string()))
                .transpose()
                .map_err(invalid)?
                .unwrap_or_default();
            let hierarchy = bdp_protocol::stdlib::cond::Hierarchy::of(&types(true));
            let mut owners = vec![];
            let mut writes = vec![];
            for key in ids {
                let mut body = self.docs[key]["body"].clone();
                if body["status"] == "in_progress"
                    && expired(&body, clock)?
                    && bdp_protocol::stdlib::cond::matches(&self.wire(key)?, &filter, &hierarchy)
                        .map_err(invalid)?
                {
                    release(&mut body);
                    if let Some(write) = self.put(key, body, None)? {
                        owners.push(key.to_string());
                        writes.push(write);
                    }
                }
            }
            return Ok(Plan {
                writes,
                result: Answer::Owners(owners),
            });
        }
        let matches = |k: &str, t: &str| t == "issue/issue" || self.rows[k].r#type.0.as_ref() == t;
        if matches!(
            name,
            "listReadyWork"
                | "listBlockedIssues"
                | "countReadyWork"
                | "claimNextIssue"
                | "getStats"
                | "getContext"
        ) {
            ids.retain(|k| {
                a["type"].as_str().is_none_or(|t| matches(k, t))
                    && a["excludeType"].as_str().is_none_or(|t| !matches(k, t))
                    && a.get("assignee")
                        .is_none_or(|s| self.docs[*k]["body"]["assignee"] == *s)
            });
            ids.sort_by_key(|k| self.docs[*k]["body"]["priority"].as_u64());
            if matches!(name, "getContext" | "getStats") {
                let mut b = json!({"total":ids.len(),"ready":ids.iter().filter(|&&k|self.computed[k]["ready"]==true).count(),
                    "blocked":ids.iter().filter(|&&k|self.computed[k]["isBlocked"]==true).count()});
                if name == "getContext" {
                    b["issues"] = json!(ids
                        .iter()
                        .map(|k| self.wire(k))
                        .collect::<Result<Vec<_>>>()?)
                }
                return Ok(Plan::read(
                    json!({"id":{"id":format!("sys/issue/{name}")},"type":"issue/summary","body":b,"storageClass":"ephemeral"}),
                ));
            }
            let flag = if name == "listBlockedIssues" {
                "isBlocked"
            } else {
                "ready"
            };
            ids.retain(|k| self.computed[*k][flag] == true);
            if name == "countReadyWork" {
                return Ok(Plan::read(json!(ids.len())));
            }
            if name != "claimNextIssue" {
                let limit = bound(a, "limit", 0)?;
                if limit > 0 {
                    ids.truncate(limit)
                }
                return Ok(Plan::read(Value::Array(
                    ids.iter().map(|k| self.wire(k)).collect::<Result<_>>()?,
                )));
            }
        }
        if matches!(
            name,
            "listDependencies"
                | "countDependencyEdges"
                | "listRelatedIssues"
                | "getDependencyTree"
                | "listDependencyCycles"
                | "listBlockingAnnotations"
        ) {
            if name == "listDependencyCycles" {
                return Ok(Plan::read(json!([])));
            } // snapshot validated the complete scheduling graph
            if name == "getDependencyTree" {
                let root = id(&a["root"])?;
                self.require(root, "issue")?;
                let depth = bound(a, "maxDepth", usize::MAX)?;
                let mut seen = BTreeSet::from([root.to_string()]);
                let mut queue = VecDeque::from([(root.to_string(), 0)]);
                let mut rows = vec![];
                while let Some((k, n)) = queue.pop_front() {
                    rows.push(self.wire(&k)?);
                    if n < depth {
                        for edge in edges(&self.docs[&k]["body"]) {
                            let key = id(&edge["target"])?.to_string();
                            if seen.insert(key.clone()) {
                                queue.push_back((key, n + 1))
                            }
                        }
                    }
                }
                return Ok(Plan::read(Value::Array(rows)));
            }
            if let Some(r) = a.get("source").or_else(|| a.get("issue")) {
                let k = id(r)?;
                self.require(k, "issue")?;
                ids = vec![k];
            }
            let mut rows = vec![];
            for k in ids {
                for edge in edges(&self.docs[k]["body"]) {
                    if name == "listBlockingAnnotations"
                        && !self.computed[k]["blockedBy"]
                            .as_array()
                            .unwrap()
                            .contains(&edge["target"])
                    {
                        continue;
                    }
                    if a.get("type").is_some_and(|t| t != &edge["kind"]) {
                        continue;
                    }
                    rows.push(if name == "listRelatedIssues" {
                        self.wire(id(&edge["target"])?)?
                    } else {
                        json!({"source":self.wire(k)?["id"],"dependency":edge})
                    });
                }
            }
            return Ok(Plan::read(if name == "countDependencyEdges" {
                json!(rows.len())
            } else {
                Value::Array(rows)
            }));
        }
        let k = match name {
            "addDependency" | "removeDependency" => self.guard(&a["source"])?,
            "claimNextIssue" => ids
                .into_iter()
                .find(|&k| self.docs[k]["body"]["assignee"].is_null())
                .ok_or_else(|| invalid("no available work"))?,
            _ => self.guard(&a["issue"])?,
        };
        let mut b = self.require(k, "issue")?["body"].clone();
        let c = &self.computed[k];
        match name {
            "addDependency" | "removeDependency" => {
                let target = id(&a["target"])?;
                self.require(target, "issue")?;
                if k == target {
                    return Err(invalid("self dependency"));
                }
                let removing = name == "removeDependency";
                let mut changes = vec![];
                let mut endpoints = vec![(k, target)];
                while let Some((source, to)) = endpoints.pop() {
                    let mut data = self.docs[source]["body"].clone();
                    let old = edges(&data).into_iter().find(|e| e["target"]["id"] == to);
                    let kind = if removing {
                        old.as_ref()
                            .and_then(|v| v["kind"].as_str())
                            .ok_or_else(|| BdpError::NotFound(local(to)))?
                    } else {
                        a["type"].as_str().unwrap_or("blocks")
                    };
                    if old.as_ref().is_some_and(|e| e["kind"] != kind) {
                        return Err(invalid("alreadyExists"));
                    }
                    if kind == "parent-child" {
                        if a.get("threadId").is_some() || a.get("metadata").is_some() {
                            return Err(invalid("no parent payload"));
                        }
                        if removing {
                            data.as_object_mut().unwrap().remove("parent");
                        } else if old.is_some() || data.get("parent").is_some() {
                            return Err(invalid("existingParent"));
                        } else {
                            data["parent"] = json!({"id":to})
                        }
                    } else {
                        if !matches!(
                            kind,
                            "blocks"
                                | "conditional-blocks"
                                | "waits-for"
                                | "related"
                                | "relates-to"
                                | "duplicates"
                                | "supersedes"
                                | "replies-to"
                                | "discovered-from"
                                | "authored-by"
                                | "assigned-to"
                                | "approved-by"
                                | "attests"
                                | "tracks"
                                | "until"
                                | "caused-by"
                                | "validates"
                                | "delegated-from"
                        ) {
                            return Err(invalid("unsupported dependency kind"));
                        }
                        if kind == "relates-to" && source == k {
                            endpoints.push((to, k))
                        }
                        let deps = data["dependencies"]
                            .as_array_mut()
                            .ok_or_else(|| invalid("missing dependency set"))?;
                        if removing {
                            deps.retain(|e| e["target"]["id"] != to)
                        } else {
                            let mut entry = old.clone().unwrap_or_else(
                                || json!({"kind":kind,"target":{"id":to},"createdAt":now()}),
                            );
                            if old.is_none() {
                                if let Some(who) = actor {
                                    entry["createdBy"] = json!(who)
                                }
                            }
                            for field in ["metadata", "threadId"] {
                                if let Some(v) = a.get(field) {
                                    entry[field] = v.clone()
                                }
                            }
                            if let Some(prev) = deps.iter_mut().find(|e| e["target"]["id"] == to) {
                                *prev = entry
                            } else {
                                deps.push(entry)
                            }
                        }
                    }
                    if let Some(w) = self.put(source, data, None)? {
                        changes.push(w)
                    }
                }
                return Ok(Plan {
                    writes: changes,
                    result: Answer::Owner(k.into()),
                });
            }
            "closeIssue" => {
                if a["force"] == true {
                    return Err(invalid("force requires authorization"));
                }
                if b["status"] == "closed"
                    || c["blockedByCount"] != 0
                    || c["children"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|r| self.docs[r["id"].as_str().unwrap()]["body"]["status"] != "closed")
                    || (b["status"] == "in_progress"
                        && !expired(&b, clock)?
                        && b["assignee"].as_str().is_some_and(|who| Some(who) != actor))
                {
                    return Err(invalid("issue not closable"));
                }
                clear_lease(&mut b);
                b["status"] = json!("closed");
                b["closedAt"] = json!(now());
                if let Some(reason) = a.get("closeReason") {
                    b["closeReason"] = reason.clone()
                }
            }
            "reopenIssue" => {
                if b["status"] != "closed" {
                    return Err(invalid("not closed"));
                }
                b["status"] = json!("open");
                for f in ["closedAt", "closeReason"] {
                    b.as_object_mut().unwrap().remove(f);
                }
            }
            "claimIssue" | "claimNextIssue" => {
                let who = actor.ok_or_else(|| invalid("principal required"))?;
                if c["ready"] != true || !b["assignee"].is_null() {
                    return Err(invalid("not available"));
                }
                b["assignee"] = json!(who);
                b["status"] = json!("in_progress");
                renew(&mut b, clock);
                b["startedAt"] = json!(now())
            }
            "releaseIssue" | "heartbeatIssue" => {
                let who = actor.ok_or_else(|| invalid("principal required"))?;
                if b["status"] != "in_progress"
                    || b["assignee"] != who
                    || a.get("ifAssignee").is_some_and(|v| *v != who)
                {
                    return Err(invalid("not the assignee"));
                }
                if name == "heartbeatIssue" {
                    if expired(&b, clock)? {
                        return Err(invalid("leaseExpired"));
                    }
                    renew(&mut b, clock);
                    b["heartbeatAt"] = json!(now())
                } else {
                    release(&mut b)
                }
            }
            "deferIssue" => {
                if b["status"] == "closed" {
                    return Err(invalid("already closed"));
                }
                if let Some(v) = a.get("until") {
                    b["deferUntil"] = v.clone();
                    b["status"] = json!("open")
                } else {
                    b.as_object_mut().unwrap().remove("deferUntil");
                    b["status"] = json!("deferred")
                }
            }
            "compareAndSetMetadata" => {
                let mut meta = self.rows[k]
                    .metadata
                    .as_ref()
                    .map(|m| serde_json::from_slice(&m.0))
                    .transpose()
                    .map_err(invalid)?
                    .unwrap_or(json!({}));
                let field = a["key"].as_str().unwrap();
                if meta.get(field) != a.get("expected") {
                    return Err(invalid("metadata conflict"));
                }
                if meta.get(field) == a.get("value") {
                    return self.owner(k, b);
                }
                meta[field] = a["value"].clone();
                return Ok(Plan {
                    writes: self.put(k, b, Some(meta))?.into_iter().collect(),
                    result: Answer::Owner(k.into()),
                });
            }
            _ => return Err(invalid("unsupported operation")),
        }
        self.owner(k, b)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renewal_and_expiry_share_the_same_boundary() {
        let start = time::OffsetDateTime::UNIX_EPOCH;
        let mut body = json!({"status":"in_progress","assignee":"urn:test:owner"});
        renew(&mut body, start);
        assert!(!expired(&body, start + time::Duration::minutes(59)).unwrap());
        assert!(expired(&body, start + time::Duration::hours(1)).unwrap());
        release(&mut body);
        assert_eq!(body, json!({"status":"open"}));
    }

    #[test]
    fn installed_addresses_are_unique_and_match_dispatch() {
        for issues in [true, false] {
            let mut seen = BTreeSet::new();
            for op in operations(issues) {
                let address = op.call_address();
                assert!(seen.insert(address.clone()));
                let (package, name) = op.member_name.split_once('/').unwrap();
                assert_eq!(
                    address.strip_prefix("sys/packages/").unwrap(),
                    catalog()[package]["operations"][name]["path"]
                );
            }
            assert_eq!(seen.len(), if issues { 41 } else { 18 });
        }
    }
}
