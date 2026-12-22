//! Anonymous service metadata. Never activate a child to enumerate registrations.
use super::*;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Pins {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
}
pub struct Discovery {
    pub pins: Pins,
    pub issuers: Option<Vec<String>>,
}
pub async fn public(base: &str) -> Result<Discovery> {
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(5))
        .build()?;
    let mut reply = client
        .get(format!("{}/", base.trim_end_matches('/')))
        .header("Accept", "application/json")
        .send()
        .await
        .map_err(|_| anyhow!("public discovery unavailable"))?;
    // A challenge is sufficient for an explicitly approved opaque token.
    if reply.status() == 401 {
        return Ok(Discovery {
            pins: Default::default(),
            issuers: None,
        });
    }
    anyhow::ensure!(reply.status() == 200, "public discovery unavailable");
    let mut bytes = vec![];
    while let Some(chunk) = reply.chunk().await? {
        anyhow::ensure!(
            bytes.len() + chunk.len() <= 1024 * 1024,
            "invalid descriptor"
        );
        bytes.extend_from_slice(&chunk);
    }
    let doc: Value =
        serde_json::from_slice(&bytes).map_err(|_| anyhow!("invalid service descriptor"))?;
    anyhow::ensure!(doc.is_object(), "invalid service descriptor");
    let field = |name: &str| {
        doc[name]
            .as_str()
            .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
            .map(str::to_owned)
    };
    let pins = Pins {
        scope: field("scopeId").or_else(|| field("scope")),
        project_id: field("projectId"),
    };
    let issuers = doc
        .get("authorization_servers")
        .map(|v| serde_json::from_value(v.clone()))
        .transpose()
        .map_err(|_| anyhow!("invalid issuer metadata"))?;
    Ok(Discovery { pins, issuers })
}
impl Pins {
    pub fn check(&self, current: &Self) -> Result<()> {
        anyhow::ensure!(
            (self.scope.is_none() || self.scope == current.scope)
                && (self.project_id.is_none() || self.project_id == current.project_id),
            "remote identity changed, remove and re-add explicitly"
        );
        Ok(())
    }
    pub async fn verify(&self, resource: &str) -> Result<()> {
        if self != &Self::default() {
            self.check(&public(resource).await?.pins)?;
        }
        Ok(())
    }
}
