//! BDP 8868e438, single-writer GitHub endpoint. Never infer unlinks.
use super::*;
pub(super) const PREFIX: &str = "sys/packages/stdlib/relationship/";
fn kinds(live: bool) -> &'static [&'static str] {
    if live {
        &["Blocks", "ParentChild"]
    } else {
        &["Blocks", "ParentChild", "Related", "Duplicates"]
    }
}
pub(super) fn schema(v: Value) -> RawJson {
    RawJson(
        json!({"kind":"json-type","jsonSchema":{"kind":"inline","text":v.to_string()}})
            .to_string()
            .into(),
    )
}
pub(super) fn operations(live: bool) -> Vec<OperationDecl> {
    let reference = json!({"type":"object","properties":{"id":{"type":"string","minLength":1}},"required":["id"],"additionalProperties":false});
    let types: Vec<_> = kinds(live).iter().map(|k| format!("issue/{k}")).collect();
    let mut ops = vec![];
    for (name, args) in [
        (
            "create",
            vec![
                ("source", reference.clone(), true),
                ("target", reference.clone(), true),
                ("type", json!({"enum":types}), true),
                ("body", json!({"type":"object","maxProperties":0}), false),
            ],
        ),
        (
            "list",
            vec![("limit", json!({"type":"integer","minimum":0}), false)],
        ),
        ("show", vec![("target", reference.clone(), true)]),
        (
            "delete",
            vec![
                ("target", reference.clone(), true),
                ("dryRun", json!({"type":"boolean","default":true}), false),
                ("cascade", json!({"const":false}), false),
            ],
        ),
    ] {
        ops.push(OperationDecl {
            package_authority: Some(bdp_protocol::reflect::stdlib_authority()),
            member_name: format!("relationship/{name}"),
            address: Some(format!("{PREFIX}{name}")),
            parameters: args
                .into_iter()
                .map(|(key, ty, req)| ParameterDecl {
                    name: key.into(),
                    ty: schema(ty),
                    required: Some(req),
                    metadata: None,
                    about: None,
                })
                .collect(),
            success: Some(schema(if name == "list" {
                json!({"type":"array"})
            } else {
                json!({"type":"object"})
            })),
            response_format: Some(vec!["json".into()]),
            safe: Some(matches!(name, "list" | "show")),
            pure: Some(false),
            ..Default::default()
        });
    }
    ops
}
pub(super) fn local(v: &Value) -> Result<&str, BdpError> {
    let id = v["id"].as_str().ok_or_else(unsupported)?;
    if v != &json!({"id":id}) {
        return Err(unsupported());
    }
    Ok(id)
}
pub(super) fn number(s: &str) -> Result<u64, BdpError> {
    s.parse::<u64>()
        .ok()
        .filter(|n| *n > 0 && n.to_string() == s)
        .ok_or_else(unsupported)
}
struct Edge<'a> {
    kind: &'a str,
    src: u64,
    dst: u64,
}
impl<'a> Edge<'a> {
    fn parse(name: &str, a: &'a Value, live: bool) -> Result<Self, BdpError> {
        let (kind, x, y) = if name == "create" {
            (
                a["type"]
                    .as_str()
                    .and_then(|s| s.strip_prefix("issue/"))
                    .ok_or_else(unsupported)?,
                local(&a["source"])?,
                local(&a["target"])?,
            )
        } else {
            let mut split = local(&a["target"])?.split('-');
            if split.next() != Some("edge") {
                return Err(unsupported());
            }
            (
                split.next().ok_or_else(unsupported)?,
                split.next().ok_or_else(unsupported)?,
                split.next().ok_or_else(unsupported)?,
            )
        };
        if !kinds(live).contains(&kind) || x == y {
            return Err(unsupported());
        }
        let edge = Self {
            kind,
            src: number(x)?,
            dst: number(y)?,
        };
        if name != "create" && local(&a["target"])? != edge.id() {
            return Err(unsupported());
        }
        Ok(edge)
    }
    fn id(&self) -> String {
        format!("edge-{}-{}-{}", self.kind, self.src, self.dst)
    }
    fn rep(&self) -> Value {
        json!({"id":{"id":self.id()},"type":format!("issue/{}",self.kind),"storageClass":"durable",
 "body":{"source":{"id":self.src.to_string()},"target":{"id":self.dst.to_string()}}})
    }
}
pub(super) fn validate(name: &str, a: &Value, live: bool) -> Result<(), BdpError> {
    let allowed: &[&str] = match name {
        "create" if a.get("body").is_none_or(|v| v == &json!({})) => {
            &["source", "target", "type", "body"]
        }
        "show" => &["target"],
        "list" if a.get("limit").is_none_or(Value::is_u64) => &["limit"],
        "delete"
            if a.get("dryRun").is_none_or(Value::is_boolean)
                && a.get("cascade").is_none_or(|x| x == false) =>
        {
            &["target", "dryRun", "cascade"]
        }
        _ => return Err(unsupported()),
    };
    if a.as_object()
        .ok_or_else(unsupported)?
        .keys()
        .any(|k| !allowed.contains(&k.as_str()))
    {
        return Err(unsupported());
    }
    if name != "list" {
        Edge::parse(name, a, live)?;
    }
    Ok(())
}
fn route(kind: &str) -> &str {
    match kind {
        "Blocks" => "dependencies/blocked_by",
        "ParentChild" => "sub_issues",
        other => other,
    }
}
pub(super) async fn inventory(g: &Github, since: Option<&str>) -> Result<Vec<Value>, BdpError> {
    let query = match since {
        Some(t) => format!("state=all&since={t}&"),
        None => "state=all&".to_owned(),
    };
    pages(g, "", &query).await
}
async fn pages(g: &Github, path: &str, query: &str) -> Result<Vec<Value>, BdpError> {
    let mut rows = vec![];
    for n in 1..=100 {
        let (v, more) = g
            .read(&format!("{path}?{query}per_page=100&page={n}"))
            .await?;
        rows.extend(
            v.as_array()
                .ok_or_else(|| fail("expected issue array"))?
                .iter()
                .cloned(),
        );
        if !more {
            return Ok(rows);
        }
    }
    Err(fail("incomplete inventory"))
}
pub(super) async fn targets(g: &Github, src: u64, kind: &str) -> Result<Vec<u64>, BdpError> {
    let rows = pages(g, &format!("/{src}/{}", route(kind)), "").await?;
    rows.iter()
        .map(|r| {
            g.resource(r)?;
            r["number"].as_u64().ok_or_else(unsupported)
        })
        .collect()
}
impl IssueSync {
    pub(super) async fn checked_issue(&self, g: &Github, n: u64) -> Result<u64, BdpError> {
        let (row, _) = g.read(&format!("/{n}")).await?;
        g.resource(&row)?;
        let uid = row["id"].as_u64().ok_or_else(unsupported)?;
        if row["number"] != n || !row["pull_request"].is_null() {
            return Err(unsupported());
        }
        if self.live_mode()
            && (row["user"]["id"] != owner_id()
                || !row["title"].as_str().is_some_and(|s| s.starts_with(MARKER))
                || fs::read_to_string(self.journal.join(format!("synthetic-{n}"))).ok()
                    != Some(uid.to_string()))
        {
            return Err(refuse(403, "forbidden"));
        }
        Ok(uid)
    }
    pub(super) async fn relationship(&self, name: &str, a: &Value) -> Result<Value, BdpError> {
        let live = self.live_mode();
        validate(name, a, live)?;
        let g = self.source(false).await?;
        if name == "list" {
            let mut out = vec![];
            let max = a["limit"].as_u64().unwrap_or(u64::MAX);
            for row in inventory(&g, None).await? {
                if !row["pull_request"].is_null() {
                    continue;
                }
                g.resource(&row)?;
                let src = row["number"].as_u64().ok_or_else(unsupported)?;
                for kind in kinds(live) {
                    for dst in targets(&g, src, kind).await? {
                        if out.len() as u64 >= max {
                            return Ok(Value::Array(out));
                        }
                        out.push(Edge { kind, src, dst }.rep());
                    }
                }
            }
            return Ok(Value::Array(out));
        }
        let edge = Edge::parse(name, a, live)?;
        let present = targets(&g, edge.src, edge.kind).await?.contains(&edge.dst);
        let create = name == "create";
        if !create && !present {
            return Err(refuse(404, "not-found"));
        }
        if create && present {
            return Err(refuse(409, "already-exists"));
        }
        if name == "show" {
            return Ok(edge.rep());
        }
        self.checked_issue(&g, edge.src).await?;
        let uid = self.checked_issue(&g, edge.dst).await?;
        let owned = self.journal.join(edge.id());
        if !create && fs::read_to_string(&owned).ok() != Some(uid.to_string()) {
            return Err(refuse(403, "forbidden"));
        }
        let preview = !create && a["dryRun"] != false;
        if !preview {
            self.source(true).await?;
            let base = if live {
                format!("https://api.github.com/repositories/{}", self.repo_id)
            } else {
                g.repo.clone()
            };
            let start = format!("{base}/issues/{}", edge.src);
            let url = format!("{start}/{}", route(edge.kind));
            let parent = edge.kind == "ParentChild";
            let payload = if parent {
                json!({"sub_issue_id":uid})
            } else {
                json!({"issue_id":uid})
            };
            let req = if create {
                self.http.post(url).body(payload.to_string())
            } else if parent {
                self.http
                    .delete(format!("{start}/sub_issue"))
                    .body(payload.to_string())
            } else {
                self.http.delete(format!("{url}/{uid}"))
            };
            let res = req
                .header("content-type", "application/json")
                .send()
                .await
                .map_err(|_| fail("edge reply lost"))?;
            if !res.status().is_success() {
                return Err(fail(&format!("GitHub edge HTTP {}", res.status())));
            }
            if create {
                fs::write(owned, uid.to_string()).map_err(io_error)?
            } else {
                fs::remove_file(owned).map_err(io_error)?
            }
        }
        if create {
            Ok(edge.rep())
        } else {
            Ok(json!({"affected":[a["target"]],"dryRun":preview,"cascadeRequired":false}))
        }
    }
}
