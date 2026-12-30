//! Caller assertions belong to the final POST, never to discovery or credentials.
use bdp_cli::project::Refusal;
use serde_json::{Value, json};

#[derive(Default, clap::Args)]
pub(crate) struct Attribution {
    /// Caller display name for a POST Call. May accompany --actor-id.
    #[arg(long, global = true)]
    pub actor: Option<String>,
    /// Absolute caller identity URI for a POST Call.
    #[arg(long, global = true)]
    pub actor_id: Option<String>,
    /// Complete caller evidence instead of either actor shortcut.
    #[arg(long, global = true, value_name = "JSON")]
    pub provenance: Option<String>,
}
impl Attribution {
    pub fn explicit(&self) -> bool {
        self.actor.is_some() || self.actor_id.is_some() || self.provenance.is_some()
    }
    pub fn evidence(&self, write: bool) -> Result<Option<String>, Refusal> {
        let raw = if let Some(raw) = &self.provenance {
            if self.actor.is_some() || self.actor_id.is_some() {
                return Err(Refusal(
                    "cannot combine --provenance with actor shortcuts".into(),
                ));
            }
            serde_json::from_str::<&serde_json::value::RawValue>(raw)
                .map_err(|_| Refusal("invalid --provenance JSON".into()))?;
            raw.clone()
        } else {
            let mut who = json!({});
            if let Some(id) = &self.actor_id {
                who["id"] = json!(id)
            }
            if let Some(name) = &self.actor {
                who["displayName"] = json!(name)
            }
            if !self.explicit() {
                if !write {
                    return Ok(None);
                }
                let Some(name) = default_name() else {
                    return Ok(None);
                };
                who["displayName"] = Value::String(name)
            }
            json!({"principals":[who]}).to_string()
        };
        let body = format!(r#"{{"arguments":{{}},"provenance":{raw}}}"#);
        bdp_protocol::rc811::request::decode(body.as_bytes())
            .map_err(|_| Refusal("invalid or duplicate caller evidence".into()))?;
        Ok(Some(raw))
    }
}
fn default_name() -> Option<String> {
    let env = |k| std::env::var(k).ok().filter(|v| !v.is_empty());
    env("BEADS_ACTOR")
        .or_else(|| {
            let out = std::process::Command::new("git")
                .args(["config", "--get", "user.name"])
                .output()
                .ok()?;
            if !out.status.success() {
                return None;
            }
            let name = String::from_utf8(out.stdout).ok()?.trim_end().to_owned();
            (!name.is_empty()).then_some(name)
        })
        .or_else(|| env("USER"))
}
#[test]
fn assertions() {
    let mut a = Attribution::default();
    assert_eq!(a.evidence(false).unwrap(), None);
    a.actor_id = Some("urn:example:a".into());
    assert_eq!(
        a.evidence(true).unwrap().unwrap(),
        r#"{"principals":[{"id":"urn:example:a"}]}"#
    );
    a.provenance = Some("{}".into());
    assert!(a.evidence(false).is_err());
    a.actor_id = None;
    assert_eq!(a.evidence(true).unwrap().unwrap(), "{}");
    for raw in [
        r#"{"principals":[{"basis":"verified"}]}"#,
        r#"{"message":"x","message":"y"}"#,
        "{},\"x\":1",
    ] {
        a.provenance = Some(raw.into());
        assert!(a.evidence(false).is_err());
    }
}
