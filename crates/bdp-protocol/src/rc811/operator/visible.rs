//! CLI §3. A missing sibling or hidden Package cannot establish absence.
use super::{Operator, inline::anchored::CORE, unique_names};
use crate::rc811::{
    Answer, Discovery, PAGE, VERSION, checked, continuation, create, discover, endpoint, metadata,
    transfer, whole,
};
use serde_json::Value;
use std::{collections::HashSet, sync::OnceLock};
use url::Url;

/// Selection never dispatches. The caller must still check the requested
/// options, offers and authority, including when using an intrinsic.
pub enum Selection {
    Legacy,
    Refused(Answer),
    Absent,
    Installed(Box<Operator>),
}

#[derive(Default)]
struct Inventory {
    ids: HashSet<String>,
    next: HashSet<Url>,
    candidate: Option<Value>,
    rows: Vec<Value>,
}

impl Inventory {
    fn page(
        &mut self,
        base: &Url,
        caps: &Value,
        name: &str,
        data: &[u8],
    ) -> Result<Option<Url>, String> {
        static SCHEMA: OnceLock<jsonschema::Validator> = OnceLock::new();
        if !unique_names(data) {
            return Err("ambiguous Operations page".into());
        }
        let page: Value = serde_json::from_slice(data).map_err(|e| e.to_string())?;
        let items = page["items"].as_array().ok_or("missing Operations items")?;
        if page
            .as_object()
            .is_none_or(|v| v.keys().any(|k| k != "items" && k != "next"))
            || caps["pages"]["maxPageSize"]
                .as_u64()
                .is_some_and(|max| items.len() as u64 > max)
        {
            return Err("invalid Operations page".into());
        }
        for row in items {
            if !whole(base, caps, row)
                || row["type"] != "Operation"
                || row["retired"] == true
                || !SCHEMA
                    .get_or_init(|| create::compile("rep__model.Operation"))
                    .is_valid(row)
                || !self.ids.insert(
                    row["id"]["id"]
                        .as_str()
                        .ok_or("missing operation ID")?
                        .to_owned(),
                )
            {
                return Err("invalid or duplicate Operation".into());
            }
            let body = &row["body"];
            if body["packageAuthority"] == CORE && body["memberName"] == name {
                if self.candidate.is_some() {
                    return Err("ambiguous Core member".into());
                }
                self.candidate = Some(row.clone());
            }
            self.rows.push(row.clone());
        }
        let Some(next) = page.get("next") else {
            return Ok(None);
        };
        let url = continuation(base, next.as_str().ok_or("invalid Operations successor")?)?;
        if !self.next.insert(url.clone()) {
            return Err("repeated Operations successor".into());
        }
        Ok(Some(url))
    }
}

impl Operator {
    /// Count one exact Core member in the caller-visible Operations index
    /// before using the stricter complete-installation verifier. Never probe
    /// a guessed point or route a verification error to an intrinsic.
    pub async fn select(scope: &str, name: &str) -> Result<Selection, String> {
        let pair = match discover(scope).await? {
            Discovery::Legacy => return Ok(Selection::Legacy),
            Discovery::InvalidMetadata(e) => return Err(e),
            Discovery::Answer(a) if a.status != 200 => return Ok(Selection::Refused(a)),
            Discovery::Answer(a) => a.json()?,
        };
        let caps = &pair["capabilities"];
        let (base, http) = endpoint(scope)?;
        let mut url = base.join("-/operations").map_err(|e| e.to_string())?;
        let mut inventory = Inventory::default();
        loop {
            let response = http
                .get(url)
                .header("BDP-Version", VERSION)
                .header("Accept", PAGE)
                .send()
                .await
                .map_err(|e| e.to_string())?;
            if response.status() == 200 {
                metadata::reply(caps, response.headers())?
            }
            let answer = checked(response, true).await?;
            if answer.status != 200 {
                return Ok(Selection::Refused(answer));
            }
            if !answer.links.iter().all(|v| transfer::final_links(v)) {
                return Err("conflicting Operations link".into());
            }
            let Some(next) = inventory.page(&base, caps, name, &answer.bytes)? else {
                break;
            };
            url = next;
        }
        let Some(row) = inventory.candidate else {
            return Ok(Selection::Absent);
        };
        use crate::rc811::{Index, IndexMedia};
        let reply = Index::Types
            .read(&http, &base, IndexMedia::Json, caps)
            .await?;
        if reply.status != 200 {
            return Ok(Selection::Refused(reply));
        }
        let types = super::resolve::rows(reply)?;
        let result = Self::complete(&http, &base, caps, types, inventory.rows).await?;
        match &result {
            Selection::Refused(_) => (),
            Selection::Installed(bound)
                if bound.points.get(&bound.address(name)?) == Some(&row) =>
            {
                ()
            }
            _ => return Err("Core binding changed during discovery".into()),
        }
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn visible_member_pages() {
        for mount in ["/", "/v-bdp/"] {
            let base = Url::parse(&format!("http://localhost{mount}")).unwrap();
            let link = base.join("-/pages/token").unwrap();
            let caps = json!({"pages":{"maxPageSize":2}});
            let row = |id: &str, name: &str| json!({"id":{"id":id},"type":"Operation","body":{"packageAuthority":CORE,"memberName":name,"signature":{}}});
            let mut i = Inventory::default();
            let page = |i: &mut Inventory, p: Value| {
                i.page(&base, &caps, "show", p.to_string().as_bytes())
            };
            assert_eq!(
                page(&mut i, json!({"items":[],"next":link.as_str()})).unwrap(),
                Some(link.clone())
            );
            let mut foreign = row("alias", "show");
            foreign["body"]["packageAuthority"] = json!("urn:example:other");
            page(&mut i, json!({"items":[row("sibling","list"),foreign]})).unwrap();
            assert!(i.candidate.is_none());
            let hit = row("moved/show", "show");
            page(&mut i, json!({"items":[hit]})).unwrap();
            assert_eq!(i.candidate, Some(hit));
            for p in [
                json!({"items":[row("second","show")]}),
                json!({"items":[row("sibling","create")]}),
                json!({"items":[],"next":link.as_str()}),
                json!({"items":[],"next":null}),
                json!({"items":[],"next":"http://other/-/pages/token"}),
                json!({"items":[],"next":"http://localhost/else/-/pages/token"}),
                json!({"items":[{}]}),
                json!({"items":[row("x","list"),row("y","list"),row("z","list")]}),
                json!({"items":[],"extra":true}),
                json!([]),
            ] {
                assert!(page(&mut i, p).is_err());
            }
        }
    }
}

#[cfg(test)]
#[tokio::test]
#[ignore = "requires a dedicated provisioned service"]
async fn select_installed() {
    let scope = std::env::var("BDP_TEST_SERVICE").unwrap();
    for name in [
        "show", "list", "create", "update", "delete", "export", "import",
    ] {
        let Selection::Installed(map) = Operator::select(&scope, name).await.unwrap() else {
            panic!("missing {name}")
        };
        assert_eq!(
            map.points[&map.address(name).unwrap()]["body"]["memberName"],
            name
        );
    }
}
