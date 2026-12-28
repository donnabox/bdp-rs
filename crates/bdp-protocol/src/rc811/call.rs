//! Ordinary JSON Calls for the fixed, independently supplied installation.
//! Never infer authority from a path or fall back to a different operation.
use super::operator::Operator;
use super::{
    Answer, JSON, VERSION, binding::Member, catalog::leaf::Installation, id_path, proof_get,
    request, settlement::Expected,
};
use crate::server::operation::unique_names;
use reqwest::Client;
use serde_json::Value;
use std::collections::BTreeSet;
use url::Url;

pub enum Catalog {
    Fixed(Box<Installation>),
    Operator(Box<Operator>),
}

pub struct Plan {
    catalog: Catalog,
    address: String,
    member: Member,
    arguments: Value,
    query: Option<String>,
    raw: String,
    output: Delivery,
    require_complete_inventory: bool,
    post: super::metadata::Post,
}

mod delivery;
mod items;
use delivery::Delivery;

impl Plan {
    pub(super) fn context(mut self, post: super::metadata::Post) -> Self {
        self.post = post;
        self
    }

    pub fn output(mut self, format: &str) -> Result<Self, String> {
        self.output = match (format, self.member) {
            ("json", _) => Delivery::Json,
            ("markdown", _) => Delivery::Markdown,
            ("page", Member::List) => Delivery::Page,
            ("jsonl", Member::List) => Delivery::Lines,
            ("sse", Member::List) => Delivery::Events,
            _ => return Err("unsupported Call format for this target".into()),
        };
        Ok(self)
    }

    pub fn new(
        catalog: Installation,
        name: &str,
        raw: &str,
        safe_get: bool,
    ) -> Result<Self, String> {
        let reference = &catalog.points()["sys/packages/core"]["body"]["members"][name];
        let address = reference["id"]
            .as_str()
            .ok_or("unknown Core member")?
            .to_owned();
        Self::addressed(catalog, address, raw, safe_get)
    }

    /// The operand is literal. Do not resolve aliases or decode percent escapes.
    pub fn addressed(
        catalog: Installation,
        address: String,
        raw: &str,
        safe_get: bool,
    ) -> Result<Self, String> {
        id_path(&address)?;
        let member = catalog
            .callable(&address)
            .ok_or("not an ordinary Core operation")?;
        Self::build(
            Catalog::Fixed(Box::new(catalog)),
            address,
            member,
            raw,
            safe_get,
        )
    }

    pub fn scoped(
        map: Operator,
        operand: &str,
        literal: bool,
        raw: &str,
        safe_get: bool,
    ) -> Result<Self, String> {
        let address = if literal {
            operand.to_owned()
        } else {
            map.address(operand)?
        };
        let member = map.ordinary(&address)?;
        Self::build(
            Catalog::Operator(Box::new(map)),
            address,
            member,
            raw,
            safe_get,
        )
    }

    fn build(
        catalog: Catalog,
        address: String,
        member: Member,
        raw: &str,
        safe_get: bool,
    ) -> Result<Self, String> {
        if !unique_names(raw.as_bytes())
            || !serde_json::from_str::<Value>(raw).is_ok_and(|v| v.is_object())
        {
            return Err("expected a single arguments object with unique names".into());
        }
        let body = format!(r#"{{"arguments":{raw},"outputFormat":"json"}}"#);
        let arguments =
            request::decode(body.as_bytes()).map_err(|_| "invalid Core request")?["arguments"]
                .take();
        let query = if safe_get {
            let mut form = url::form_urlencoded::Serializer::new(String::new());
            match member {
                Member::Show => {
                    let target = &arguments["target"];
                    let mut spelling = target["id"].as_str().ok_or("missing id")?.to_owned();
                    if let Some(rev) = target["rev"].as_str() {
                        spelling.push('@');
                        spelling.push_str(rev);
                    }
                    form.append_pair("target", &spelling);
                }
                Member::List => {
                    for key in ["limit", "includeSystem"] {
                        if let Some(value) = arguments.get(key) {
                            form.append_pair(key, &value.to_string());
                        }
                    }
                }
                _ => return Err("GET requires a safe operation".into()),
            }
            let encoded = form.finish();
            if !member.get(&encoded).is_ok_and(|q| q.arguments == arguments) {
                return Err("arguments cannot round-trip through GET".into());
            }
            Some(encoded)
        } else {
            None
        };
        Ok(Self {
            catalog,
            address,
            member,
            arguments,
            query,
            raw: raw.to_owned(),
            output: Delivery::Json,
            require_complete_inventory: false,
            post: Default::default(),
        })
    }

    /// The selected binding is anchored but its individual points have
    /// not yet been read. Require even Invoke in this complete profile.
    pub(super) async fn send_selected(
        mut self,
        http: &Client,
        base: &Url,
        caps: &Value,
    ) -> Result<Answer, String> {
        if !matches!(
            self.member,
            Member::List | Member::Show | Member::Create | Member::Update | Member::Delete
        ) || !matches!(self.catalog, Catalog::Operator(_))
        {
            return Err("expected selected Core Call".into());
        }
        self.require_complete_inventory = true;
        self.send(http, base, caps).await
    }

    async fn verify(
        &self,
        http: &Client,
        base: &Url,
        caps: &Value,
    ) -> Result<Option<Answer>, String> {
        match &self.catalog {
            Catalog::Fixed(_) => self.catalog.inventory(http, base, caps, true).await,
            Catalog::Operator(c) => {
                c.admit(base, caps, self.member, &self.address, &self.arguments)?;
                c.inventory(http, base, caps, !self.require_complete_inventory)
                    .await
            }
        }
    }
}

impl Catalog {
    pub(super) async fn inventory(
        &self,
        http: &Client,
        base: &Url,
        caps: &Value,
        calling: bool,
    ) -> Result<Option<Answer>, String> {
        let points = match self {
            Self::Fixed(c) => c.points(),
            Self::Operator(c) => return c.inventory(http, base, caps, calling).await,
        };
        // Core Invoke describes a binding. Calling a target never requires
        // separate visibility of Invoke, even at a relocated address.
        let invoke = points["sys/packages/core"]["body"]["members"]["invoke"]["id"].as_str();
        for index in ["types", "operations"] {
            let answer = proof_get(http, base.join(&format!("-/{index}")).unwrap(), caps).await?;
            if answer.status != 200 {
                return Ok(Some(answer));
            }
            let mut expected = points
                .iter()
                .filter(|(_, row)| match index {
                    "types" => {
                        matches!(row["type"].as_str(), Some("BeadType" | "RelationshipType"))
                    }
                    _ => row["type"] == "Operation",
                })
                .map(|(id, _)| id.as_str())
                .collect::<BTreeSet<_>>();
            if !unique_names(&answer.bytes) {
                return Err("ambiguous inventory".into());
            }
            for row in answer.json()?.as_array().ok_or("invalid inventory")? {
                let id = row["id"]["id"].as_str().ok_or("missing inventory ID")?;
                if !expected.remove(id) || points.get(id) != Some(row) {
                    return Err(format!("unexpected {index} binding"));
                }
            }
            if calling && index == "operations" {
                if let Some(id) = invoke {
                    expected.remove(id);
                }
            }
            if !expected.is_empty() {
                return Err(format!("incomplete {index}"));
            }
        }
        use super::catalog::protected::{Context, matches_record, protected};
        let mut installed_at = None;
        for (id, row) in points {
            if calling && Some(id.as_str()) == invoke {
                continue;
            }
            let mut url = base.join(&id_path(id)?).map_err(|e| e.to_string())?;
            for pinned in [false, true] {
                if pinned {
                    url.query_pairs_mut().append_pair(
                        "revision",
                        row["id"]["rev"]
                            .as_str()
                            .ok_or("missing installation pin")?,
                    );
                }
                let answer = proof_get(http, url.clone(), caps).await?;
                if answer.status != 200 {
                    return Ok(Some(answer));
                }
                if !unique_names(&answer.bytes) {
                    return Err("ambiguous point".into());
                }
                let value = answer.json()?;
                let matches = if protected(row) {
                    matches_record(row, &value, Context::Point)
                        && installed_at.get_or_insert_with(|| value["createdAt"].clone())
                            == &value["createdAt"]
                } else {
                    &value == row
                };
                if !unique_names(&answer.bytes) || !matches {
                    return Err(format!("installation mismatch at {id}"));
                }
            }
        }
        Ok(None)
    }
}

impl Plan {
    pub(super) async fn send(
        &self,
        http: &Client,
        base: &Url,
        caps: &Value,
    ) -> Result<Answer, String> {
        if !caps["intrinsics"]["call"].is_object() {
            return Err("Call unavailable".into());
        }
        match &self.catalog {
            Catalog::Fixed(_) => self
                .member
                .validate(base.as_str(), &self.arguments)
                .map_err(|_| "invalid or unsupported arguments")?,
            Catalog::Operator(map) => {
                self.member
                    .arguments(base.as_str(), &self.arguments)
                    .map_err(|_| "invalid mapped arguments")?;
                if matches!(self.member, Member::Update | Member::Delete) {
                    map.check_guards(&self.address, &self.arguments)?;
                }
            }
        }
        if let Some(stop) = self.verify(http, base, caps).await? {
            return Ok(stop);
        }
        let mut url = base
            .join(&format!("{}/-/call", id_path(&self.address)?))
            .map_err(|e| e.to_string())?;
        let builder = if let Some(query) = &self.query {
            if !query.is_empty() {
                url.set_query(Some(query));
            }
            http.get(url)
        } else {
            http.post(url)
                .headers(self.post.headers.clone())
                .header("Content-Type", JSON)
                .body(format!(
                    r#"{{"arguments":{},"outputFormat":"{}"{}}}"#,
                    self.raw,
                    self.output.name(),
                    self.post.suffix
                ))
        };
        let unknown = "Call outcome unknown";
        let response = builder
            .header("BDP-Version", VERSION)
            .header("Accept", self.output.mime())
            .send()
            .await
            .map_err(|_| unknown)?;
        let status = response.status().as_u16();
        let headers = response.headers().clone();
        let bytes = response.bytes().await.map_err(|_| unknown)?.to_vec();
        let expected = Expected {
            base,
            member: self.member,
            arguments: &self.arguments,
            get: self.query.is_some(),
            versioned: caps["scope"]["revisionModel"] == "versioned",
        };
        let stream = status == 200 && self.output.is_stream(&headers);
        if headers.get_all("BDP-Version").iter().count() != 1
            || headers["BDP-Version"] != VERSION
            || (stream && expected.get && super::metadata::reply(caps, &headers).is_err())
            || !stream
                && !self
                    .output
                    .accepts(&expected, status, &headers, &bytes, caps)
            || (status == 200
                && self.member == Member::Delete
                && self.arguments["dryRun"] == true
                && matches!(&self.catalog,Catalog::Operator(map) if !self.output.preview_matches(map,&self.address,&bytes)))
        {
            return Err(unknown.into());
        }
        let terminal_fault = if stream {
            items::check(caps, &expected, &bytes, self.output == Delivery::Events)
                .map_err(|_| unknown)?
        } else {
            None
        };
        Ok(Answer {
            status,
            bytes,
            terminal_fault,
            links: vec![],
        })
    }
}
