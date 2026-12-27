//! One serialized finite invocation at a time, on a dedicated workspace.
//! The caller validates operations and outcomes and owns the writer lease.
use super::*;
use serde_json::Value;
use std::collections::BTreeMap;

fn invalid() -> BdpError {
    BdpError::Backend("inconsistent trace journal".into())
}

#[derive(Default)]
pub struct Trace {
    pub frames: BTreeMap<i64, String>,
    pub calls: BTreeMap<i64, String>,
    active: Option<String>,
    seen: BTreeSet<String>,
    previous: i64,
    last_tx: Option<String>,
    transactions: BTreeSet<String>,
}

impl Trace {
    pub fn pending(&self) -> Option<&str> {
        self.active.as_deref()
    }

    fn advance(&mut self, n: i64) -> Result<(), BdpError> {
        if n <= self.previous {
            return Err(invalid());
        }
        self.previous = n;
        Ok(())
    }

    pub(super) fn resource(&mut self, n: i64, tx: &str) -> Result<(), BdpError> {
        self.advance(n)?;
        if self.last_tx.as_deref() != Some(tx) {
            if !self.transactions.insert(tx.to_owned()) {
                return Err(invalid());
            }
            self.last_tx = Some(tx.to_owned());
        }
        if let Some(id) = &self.active {
            self.calls.insert(n, id.clone());
        }
        Ok(())
    }

    pub(super) fn frame(&mut self, n: i64, raw: String) -> Result<(), BdpError> {
        self.advance(n)?;
        let row: Value = serde_json::from_str(&raw).map_err(|_| invalid())?;
        let id = row["callId"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(invalid)?;
        if row["cause"] != id || !matches!(row["outputFormat"].as_str(), Some("json" | "markdown"))
        {
            return Err(invalid());
        }
        match row["kind"].as_str() {
            Some("call-enter")
                if self.active.is_none()
                    && self.seen.insert(id.to_owned())
                    && row["operation"]["id"]
                        .as_str()
                        .is_some_and(|s| !s.is_empty())
                    && row.get("outcome").is_none() =>
            {
                self.active = Some(id.to_owned())
            }
            Some("call-leave")
                if self.pending() == Some(id)
                    && row.get("operation").is_none()
                    && matches!(row["outcome"]["kind"].as_str(), Some("success" | "fault")) =>
            {
                self.active = None
            }
            _ => return Err(invalid()),
        }
        self.last_tx = None;
        self.frames.insert(n, raw);
        Ok(())
    }
}

impl PgScope {
    /// Select before binding. Reopen requires an already settled journal.
    pub fn with_trace(mut self) -> Self {
        self.traced = true;
        self
    }

    /// Append one already admitted frame under the same lock as resources.
    /// Revalidate the entire resulting cut before publishing the new ordinal.
    pub async fn append_trace(&self, fields: &Value) -> Result<(), BdpError> {
        if !self.traced || !fields.is_object() {
            return Err(invalid());
        }
        let mut writer = self.writer.as_ref().ok_or_else(invalid)?.lock().await;
        let tx = writer.transaction().await.map_err(be)?;
        tx.query_one(
            "select pg_advisory_xact_lock(hashtextextended($1, 623))",
            &[&self.scope_name],
        )
        .await
        .map_err(be)?;
        tx.query_one(
            "select 1 from bdp_installations i join bdp_change_epochs e using(scope,epoch)
            where i.scope=$1 and i.digest like 'trace-v1:%'",
            &[&self.scope_name],
        )
        .await
        .map_err(be)?;
        tx.execute("insert into bdp_call_frames(scope,transaction_id,fields) values ($1,$2,$3::text::jsonb)",
            &[&self.scope_name,&Uuid::new_v4().to_string(),&fields.to_string()]).await.map_err(be)?;
        let scoped = PgScope {
            traced: true,
            common: self.common,
            importing: false,
            changed: false,
            client: tx,
            scope_name: self.scope_name.clone(),
            writer: None,
        };
        scoped.journal().await?;
        scoped.client.commit().await.map_err(be)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    #[tokio::test]
    async fn mixed_log_boundaries() {
        let mut s = crate::tests::scope().await.with_trace();
        let digest = "c".repeat(64);
        s.bind_installation(&digest, true).await.unwrap();
        let mut plain = crate::tests::reopen(&s).await;
        assert!(plain.bind_installation(&digest, false).await.is_err());
        let enter = json!({"kind":"call-enter","operation":{"id":"op"},"callId":"a","cause":"a","outputFormat":"markdown"});
        s.append_trace(&enter).await.unwrap();
        assert!(plain.journal().await.is_err());
        assert_eq!(s.journal().await.unwrap().trace.pending(), Some("a"));
        assert!(s.append_trace(&enter).await.is_err());
        let mut leave = json!({"kind":"call-leave","callId":"b","cause":"b","outputFormat":"json","outcome":{"kind":"success","value":true}});
        assert!(s.append_trace(&leave).await.is_err());
        leave["callId"] = json!("a");
        assert!(s.append_trace(&leave).await.is_err());
        leave["cause"] = json!("a");
        s.append_trace(&leave).await.unwrap();
        assert!(s.append_trace(&enter).await.is_err());
        let mut again = plain.with_trace();
        again.bind_installation(&digest, false).await.unwrap();
        let cut = again.journal().await.unwrap();
        assert!(cut.trace.pending().is_none());
        assert_eq!(cut.trace.frames.len(), 2);
    }
}
