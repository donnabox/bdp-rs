//! Read-only resolution for complete JSON inventories. The caller still
//! needs the addressed capability and must recheck the binding at use.
use super::*;
use crate::rc811::{
    Answer, Discovery, Index, IndexMedia, discover, endpoint, proof_get, transfer, whole,
};

/// Only an installed Call plan can own a deferred point check.
/// No candidate with pending checks leaves that route.
pub(super) enum Points {
    Now,
    AtDispatch,
}

pub(super) fn rows(answer: Answer) -> Result<Vec<Value>, String> {
    if answer.status != 200 {
        return Err(format!("inventory refused: HTTP {}", answer.status));
    }
    if !answer.links.iter().all(|v| transfer::final_links(v)) || !unique_names(&answer.bytes) {
        return Err("partial or ambiguous inventory".into());
    }
    serde_json::from_slice(&answer.bytes).map_err(|e| e.to_string())
}

impl Operator {
    /// None means all four inventories were empty. It grants no permission
    /// to dispatch. Partial or unknown installations cannot prove absence.
    pub async fn resolve(scope: &str) -> Result<Option<Self>, String> {
        let Discovery::Answer(pair) = discover(scope).await? else {
            return Err("expected current scope".into());
        };
        if pair.status != 200 {
            return Err(format!("discovery refused: HTTP {}", pair.status));
        }
        let (base, http) = endpoint(scope)?;
        let docs = pair.json()?;
        let caps = &docs["capabilities"];
        let types = rows(
            Index::Types
                .read(&http, &base, IndexMedia::Json, caps)
                .await?,
        )?;
        let operations = rows(
            Index::Operations
                .read(&http, &base, IndexMedia::Json, caps)
                .await?,
        )?;
        match Self::complete(&http, &base, caps, types, operations, Points::Now, None).await? {
            Selection::Absent => Ok(None),
            Selection::Installed(bound) => Ok(Some(*bound)),
            Selection::Refused(a) => Err(format!("installation refused: HTTP {}", a.status)),
            Selection::Legacy => Err("expected current scope".into()),
        }
    }

    pub(super) async fn complete(
        http: &reqwest::Client,
        base: &url::Url,
        caps: &Value,
        types: Vec<Value>,
        operations: Vec<Value>,
        points: Points,
        durable_path: Option<&str>,
    ) -> Result<Selection, String> {
        let mut packages = vec![];
        for kind in ["Package", "PackageDefinition"] {
            let mut url = base.join("-/list").map_err(|e| e.to_string())?;
            url.set_query(Some(&format!("includeSystem=true&type={kind}")));
            let reply = proof_get(http, url, caps).await?;
            if reply.status != 200 {
                return Ok(Selection::Refused(reply));
            }
            for row in rows(reply)? {
                if !whole(base, caps, &row)
                    || row["type"] != kind
                    || !row["body"].is_object()
                    || row["retired"] == true
                {
                    return Err("invalid package inventory".into());
                }
                packages.push(row);
            }
        }
        if types.is_empty() && operations.is_empty() && packages.is_empty() {
            return Ok(Selection::Absent);
        }
        let versioned = match caps["scope"]["revisionModel"].as_str() {
            Some("versioned") => true,
            Some("unversioned") if caps["scope"]["provenance"] == false => false,
            _ => return Err("unsupported installation profile".into()),
        };
        if let Some(name) = durable_path {
            super::placement::disjoint(base, caps, &packages, &operations, name)?;
        }
        let resolved_read = durable_path.is_some_and(|name| {
            matches!(name, "show" | "list")
                && operations.iter().any(|r| {
                    r["body"]["packageAuthority"] == super::inline::anchored::CORE
                        && r["body"]["memberName"] == name
                        && r["metadata"].get("bdp.cli.paths").is_some()
                })
        });
        let bound = Self::anchored_for(
            base.as_str(),
            &packages,
            &types,
            &operations,
            versioned,
            resolved_read,
        )?;
        let descriptors = bound
            .inline_types
            .as_ref()
            .ok_or("missing type templates")?;
        if matches!(points, Points::Now) {
            if let Some(refusal) = bound
                .verify_points(http, base, caps, descriptors, None)
                .await?
            {
                return Ok(Selection::Refused(refusal));
            }
        }
        Ok(Selection::Installed(Box::new(bound)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn complete_inventory_only() {
        let response = |status, body: &str, links| Answer {
            status,
            bytes: body.as_bytes().to_vec(),
            links,
            terminal_fault: None,
        };
        assert_eq!(rows(response(200, "[]", vec![])).unwrap().len(), 0);
        for partial in [
            response(403, "[]", vec![]),
            response(200, r#"{"items":[]}"#, vec![]),
            response(200, r#"[{"id":1,"\u0069d":2}]"#, vec![]),
            response(200, "[]", vec![r#"<x>; rel="first next""#.into()]),
            response(
                200,
                "[]",
                vec!["<x>; rel=self".into(), "<y>; rel=NEXT".into()],
            ),
        ] {
            assert!(rows(partial).is_err());
        }
    }

    #[tokio::test]
    #[ignore = "requires a dedicated provisioned service"]
    async fn resolve_installed() {
        let scope = std::env::var("BDP_TEST_SERVICE").unwrap();
        let bound = Operator::resolve(&scope).await.unwrap().unwrap();
        for name in ["show", "list", "create", "update", "delete"] {
            bound.ordinary(&bound.address(name).unwrap()).unwrap();
        }
        for name in ["export", "import"] {
            bound.check_backup(name).unwrap();
        }
    }
}
