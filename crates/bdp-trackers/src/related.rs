use super::*;
use crate::issues::bad;
use std::collections::{HashSet, VecDeque};
use std::future::Future;
use std::pin::Pin;

/// A detail reader is bound to the same source as get/list. It follows every
/// page and excludes related issues outside its repository or team.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Detail {
    PullRequest,
    Comments,
    Children,
    Blockers,
    Dependents,
}

pub trait Details {
    fn details(&self, id: String, detail: Detail) -> impl Future<Output = Result<Vec<Value>, BdpError>> + Send;
}

type Rows<'a> = Pin<Box<dyn Future<Output = Result<Vec<Value>, BdpError>> + Send + 'a>>;
pub(super) type Fetch<S> = fn(&S, String, Detail) -> Rows<'_>;

impl<S: BdpScope> Tracker<S> {
    fn local_key(&self, row: &Value) -> Result<String, BdpError> {
        let key = if self.package == "github" {
            row["number"].as_u64().filter(|v| *v > 0).map(|v| v.to_string())
        } else {
            row["id"].as_str().filter(|v| !v.is_empty() && !v.contains('/')).map(str::to_owned)
        };
        key.ok_or_else(|| BdpError::Backend("missing related issue id".into()))
    }

    pub(super) async fn related(
        &self,
        op: &str,
        row: &Value,
        args: &serde_json::Map<String, Value>,
    ) -> Result<Value, BdpError> {
        let fetch = self.details.ok_or_else(|| bad("operation", "detail reads unavailable"))?;
        let id = self.local_key(row)?;
        match op {
            "comments" => return fetch(&self.inner, id, Detail::Comments).await.map(Value::Array),
            "children" => return fetch(&self.inner, id, Detail::Children).await.map(Value::Array),
            _ => {}
        }
        let directions: &[Detail] = match args.get("direction").and_then(Value::as_str).unwrap_or("down") {
            "down" => &[Detail::Blockers],
            "up" => &[Detail::Dependents],
            "both" => &[Detail::Blockers, Detail::Dependents],
            _ => return Err(bad("direction", "expected down, up or both")),
        };
        let depth = if op == "depTree" { args.get("depth").and_then(Value::as_u64).unwrap_or(3) } else { 1 };
        if depth > 10 {
            return Err(bad("depth", "maximum depth is 10"));
        }
        let mut seen = HashSet::from([id.clone()]);
        let mut edges = HashSet::new();
        let mut pending = VecDeque::from([(id, !row["pull_request"].is_null(), 1)]);
        let mut result = vec![];
        while let Some((current, current_pr, level)) = pending.pop_front() {
            for &direction in directions {
                for target in fetch(&self.inner, current.clone(), direction).await? {
                    let key = self.local_key(&target)?;
                    let target_pr = !target["pull_request"].is_null();
                    let here = self.public_id(&current, current_pr);
                    let there = self.public_id(&key, target_pr);
                    let (from, to) = if direction == Detail::Blockers { (here, there) } else { (there, here) };
                    if edges.insert((from.clone(), to.clone())) {
                        result.push(json!({"from":from,"to":to,"title":target["title"],"depth":level}));
                    }
                    if level < depth && seen.insert(key.clone()) {
                        if seen.len() > 50 {
                            return Err(bad("depth", "tree exceeds 50 issues, reduce depth"));
                        }
                        pending.push_back((key, target_pr, level + 1));
                    }
                }
            }
        }
        Ok(if op == "depCount" { json!(result.len()) } else { Value::Array(result) })
    }
}
