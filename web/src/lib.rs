#![allow(dead_code, unused_imports)]
use bdp_primitives::*;
use serde_json::{Value, json};
use std::{cell::RefCell, collections::BTreeMap};
include!("shared.rs");
mod binding;
mod create;
mod local;
mod predicates;
mod rc8;
mod request;
mod selector;
mod store;
mod transfer;
mod view;
mod workspace;
mod write;
const VERSION: &str = "0.2.3-rc.8.1.3";
const BASE: &str = "https://playground.invalid";
#[derive(serde::Serialize)]
struct WireProblem {
    r#type: String,
    title: String,
    status: u16,
    code: String,
    retry: String,
}
impl WireProblem {
    fn of(status: u16, code: &str, title: &str, _: Option<String>) -> Self {
        Self {
            r#type: format!("tag:bdp.dev,2026:problem/{code}"),
            title: title.into(),
            status,
            code: code.into(),
            retry: String::new(),
        }
    }
}
struct Installation {
    member: &'static str,
    points: std::sync::Arc<BTreeMap<String, Value>>,
}
impl Installation {
    fn new() -> Self {
        let mut points: BTreeMap<String, Value> =
            serde_json::from_str(include_str!("catalog.json")).unwrap();
        points.extend(
            serde_json::from_str::<BTreeMap<String, Value>>(include_str!("demo.json")).unwrap(),
        );
        Self {
            member: "Policy",
            points: std::sync::Arc::new(points),
        }
    }
    fn points(&self) -> &BTreeMap<String, Value> {
        &self.points
    }
    fn member(&self) -> &str {
        self.member
    }
    fn for_demo(&self, member: &'static str) -> Self {
        Self {
            member,
            points: self.points.clone(),
        }
    }
    fn authority(&self) -> &str {
        self.points[if self.member == "Policy" {
            "sys/packages/policies"
        } else {
            "sys/packages/demo"
        }]["body"]["packageAuthority"]
            .as_str()
            .unwrap()
    }
    fn graph_only(&self) -> bool {
        false
    }
    fn accepts(&self, v: &Value) -> bool {
        // These three writable records have only string and bool fields.
        let Some(body) = v.as_object() else {
            return false;
        };
        let package = if self.member == "Policy" {
            "policies"
        } else {
            "demo"
        };
        let schema =
            &self.points[&format!("sys/packages/{package}/{}", self.member)]["body"]["bodySchema"];
        let Some(fields) = schema["properties"].as_array() else {
            return false;
        };
        schema["kind"] == "record"
            && schema.get("additionalProperties").is_none()
            && body
                .keys()
                .all(|key| fields.iter().any(|p| p["name"] == *key))
            && fields.iter().all(|p| {
                let Some(name) = p["name"].as_str() else {
                    return false;
                };
                let Some(value) = body.get(name) else {
                    return p["required"] == false;
                };
                p["type"]["kind"] == "scalar"
                    && match p["type"]["of"].as_str() {
                        Some("string") => value.is_string(),
                        Some("bool") => value.is_boolean(),
                        _ => false,
                    }
            })
    }
}
fn protected(row: &Value) -> bool {
    matches!(row["type"].as_str(), Some("PackageDefinition" | "Package"))
        && row.get("storageClass").is_none()
}
enum Decision<T> {
    Preview(T),
    Apply(Write),
}
#[derive(Clone)]
struct Revision {
    id: String,
    rev: String,
    operation: String,
    representation: String,
}
#[derive(Default, Clone)]
struct Journal {
    revisions: Vec<Revision>,
}
enum At {
    Current,
}
struct Memory {
    db: store::InMemScope,
    system: Vec<Revision>,
}
impl Memory {
    async fn journal(&self) -> Result<Journal, ()> {
        let mut revisions = self.system.clone();
        revisions.extend(self.db.rows());
        Ok(Journal { revisions })
    }
}
async fn projected_cut(
    s: &Memory,
    _: Option<&Installation>,
    _: At,
) -> Result<Journal, http::Response<bytes::Bytes>> {
    Ok(s.journal().await.unwrap())
}
#[derive(Clone, Copy, PartialEq)]
enum PageKind {
    Resources,
    Operations,
    Types,
}
#[derive(Clone)]
struct Window {
    kind: PageKind,
    rows: Vec<String>,
    start: usize,
    size: usize,
    markdown: bool,
}
#[derive(Default)]
struct Positions(RefCell<BTreeMap<String, Window>>);
impl Positions {
    fn issued(&self, s: &str) -> bool {
        self.0.borrow().contains_key(s)
    }
    async fn load(&self, _: &Memory, k: &str) -> Result<Option<Window>, ()> {
        Ok(self.0.borrow().get(k).cloned())
    }
    async fn retain_cut(
        &self,
        _: &Memory,
        _: Option<&str>,
        (kind, v): (PageKind, &[String]),
        start: usize,
        size: usize,
        markdown: bool,
    ) -> Result<String, ()> {
        let mut m = self.0.borrow_mut();
        if m.len() >= 128 {
            return Err(());
        }
        let k = store::token();
        m.insert(
            k.clone(),
            Window {
                kind,
                rows: v.to_vec(),
                start,
                size,
                markdown,
            },
        );
        Ok(k)
    }
}
#[link(wasm_import_module = "env")]
unsafe extern "C" {
    fn random(p: *mut u8, n: usize);
}
#[unsafe(no_mangle)]
unsafe fn __getrandom_v03_custom(p: *mut u8, n: usize) -> Result<(), getrandom::Error> {
    unsafe { random(p, n) };
    Ok(())
}
include!("bridge.rs");
mod current;
mod project;
mod reflection;
include!("extras.rs");
