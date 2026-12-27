//! Atomic storage step for already authorized, type-checked current records.
//! Protocol §6 import-inception. No caller-supplied destination commit facts.
use super::*;

/// The planner supplies the observed destination revision for replacement.
/// Absence asserts a new identity. This path cannot revive retired IDs.
pub struct CurrentRow {
    pub id: Id,
    pub expected: Option<Rev>,
    pub body: CreateBody,
    pub created_at: Option<Timestamp>,
    pub source_provenance: Option<RawJson>,
}

impl CurrentRow {
    pub(super) fn provenance(&self, previous: Option<&str>) -> Result<String, BdpError> {
        // A missing source is an explicit evidence boundary. An ordinary
        // update inherits inception but has no source key of its own.
        let mut v = serde_json::json!({"principals":[],"inception":"import","previousRevision":previous,"source":null});
        if let Some(source) = &self.source_provenance {
            // A source principal is evidence, never the local writer.
            reject_inexact_numbers("provenance", &source.0)?;
            let evidence: serde_json::Value = serde_json::from_slice(&source.0).map_err(be)?;
            if !evidence.is_object() {
                return Err(BdpError::InvalidParameter {
                    param: "provenance".into(),
                    detail: "expected a source record".into(),
                });
            }
            v["source"] = evidence;
        }
        Ok(v.to_string())
    }
}

impl PgScope {
    /// Commit the changed, live subset of an already validated current file.
    /// A stale plan rolls back the batch. Preview exercises the same SQL but
    /// publishes no revisions and returns no speculative pins.
    pub async fn restore_current(
        &self,
        rows: &[CurrentRow],
        preview: bool,
    ) -> Result<Vec<ResourceId>, BdpError> {
        self.apply_current(rows, preview, false).await
    }

    /// Explicit replacement policy. A retired identity still requires its
    /// observed tombstone revision. Never treat a retired ID as a free one.
    pub async fn restore_replacing_current(
        &self,
        rows: &[CurrentRow],
        preview: bool,
    ) -> Result<Vec<ResourceId>, BdpError> {
        self.apply_current(rows, preview, true).await
    }

    async fn apply_current(
        &self,
        rows: &[CurrentRow],
        preview: bool,
        replace: bool,
    ) -> Result<Vec<ResourceId>, BdpError> {
        let mut writer = self.writer.as_ref().unwrap().lock().await;
        let tx = writer.transaction().await.map_err(be)?;
        tx.query_one(
            "select pg_advisory_xact_lock(hashtextextended($1, 623))",
            &[&self.scope_name],
        )
        .await
        .map_err(be)?;
        let mut store = PgScope {
            traced: self.traced,
            common: self.common,
            importing: true,
            changed: false,
            client: tx,
            scope_name: self.scope_name.clone(),
            writer: None,
        };
        let txn = Uuid::new_v4().to_string();
        let mut ids = Vec::with_capacity(rows.len());
        for row in rows {
            let mut guards = row
                .expected
                .clone()
                .map_or_else(Guards::if_absent, Guards::if_revision);
            guards.revive = replace && row.expected.is_some();
            let write = Write::Put {
                target: ResourceId::head(Scope::This, row.id.clone()),
                body: row.body.clone(),
                guards,
            };
            ids.push(
                store
                    .apply_with_source(&write, &txn, EdgeMode::Installed, Some(row))
                    .await?,
            );
        }
        if preview {
            store.client.rollback().await.map_err(be)?;
            ids.clear();
        } else {
            store.client.commit().await.map_err(be)?;
        }
        Ok(ids)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const ORIGINAL: &str = "2000-02-01T12:13:14Z";
    const SOURCE: &str = "2011-03-01T12:13:14Z";
    fn record(id: &str, expected: Option<Rev>, title: &str, when: &str) -> CurrentRow {
        CurrentRow{
      id:Id(id.to_owned().into()),expected,
      body:CreateBody{authority:None,r#type:Kind("Document".into()),metadata:None,
       body:RawJson(serde_json::json!({"title":title}).to_string().into())},
      created_at:Some(Timestamp(when.to_owned().into())),
      source_provenance:Some(RawJson(serde_json::json!({"principals":[],"inception":"create","committedAt":SOURCE,"creation":{"principals":[],"committedAt":"1998-01-01T00:00:00Z"}}).to_string().into()))
    }
    }
    #[tokio::test]
    async fn import_birth_is_independent_of_both_commits() {
        let store = super::super::tests::scope().await;
        let new = record("a", None, "first", ORIGINAL);
        assert!(store
            .restore_current(std::slice::from_ref(&new), true)
            .await
            .unwrap()
            .is_empty());
        assert!(store.head(&store.scope_name, "a").await.unwrap().is_none());
        let pin = store
            .restore_current(&[new], false)
            .await
            .unwrap()
            .remove(0);
        let bad = record("a", Some(Rev("stale".into())), "stale", SOURCE);
        assert!(matches!(
            store
                .restore_current(&[record("b", None, "rollback", SOURCE), bad], false)
                .await,
            Err(BdpError::RevisionMismatch { .. })
        ));
        assert!(store.head(&store.scope_name, "b").await.unwrap().is_none());
        let later = record("a", pin.rev.clone(), "second", SOURCE);
        let second = store
            .restore_current(&[later], false)
            .await
            .unwrap()
            .remove(0);
        assert_ne!(second.rev, pin.rev);
        let replay = record("a", second.rev.clone(), "second", SOURCE);
        assert_eq!(
            store.restore_current(&[replay], false).await.unwrap(),
            vec![second.clone()]
        );
        for id in [pin, second] {
            let r = store.get(&id, None).await.unwrap().value.unwrap();
            assert_eq!(r.created_at.unwrap().0.as_ref(), ORIGINAL);
            let evidence = r.provenance.unwrap();
            assert_ne!(evidence.committed_at.0.as_ref(), SOURCE);
            assert_ne!(evidence.committed_at.0.as_ref(), ORIGINAL);
            assert!(matches!(evidence.inception, Inception::Import));
        }
        let rows=store.client.query("select provenance->'source'->>'committedAt', provenance->'source'->'creation'->>'committedAt' from resources where scope=$1",&[&store.scope_name]).await.unwrap();
        assert_eq!(rows.len(), 2);
        for row in rows {
            assert_eq!(row.get::<_, String>(0), SOURCE);
            assert_eq!(row.get::<_, String>(1), "1998-01-01T00:00:00Z");
        }
    }

    #[tokio::test]
    async fn replacement_needs_exact_retirement() {
        let mut store = super::super::tests::scope().await;
        store.prepare_change_log().await.unwrap();
        let original = store
            .restore_current(&[record("a", None, "one", ORIGINAL)], false)
            .await
            .unwrap()
            .remove(0);
        let target = ResourceId::head(Scope::This, Id("a".into()));
        store.delete(target, Guards::default()).await.unwrap();
        let cut = store.journal().await.unwrap();
        let retired = Rev(cut.revisions[1].rev.clone().into());
        let replacement = record("a", Some(retired.clone()), "new", SOURCE);
        assert!(matches!(
            store
                .restore_current(std::slice::from_ref(&replacement), false)
                .await,
            Err(BdpError::Erased { .. })
        ));
        for preview in [true, false] {
            assert!(matches!(
                store
                    .restore_replacing_current(&[record("a", None, "bad", SOURCE)], preview)
                    .await,
                Err(BdpError::IdentityTaken(_))
            ));
            assert!(matches!(
                store
                    .restore_replacing_current(
                        &[
                            record("b", None, "first", SOURCE),
                            record("a", original.rev.clone(), "stale", SOURCE)
                        ],
                        preview
                    )
                    .await,
                Err(BdpError::RevisionMismatch { .. })
            ));
        }
        assert!(store
            .restore_replacing_current(std::slice::from_ref(&replacement), true)
            .await
            .unwrap()
            .is_empty());
        assert_eq!(store.journal().await.unwrap().revisions.len(), 2);
        store
            .restore_replacing_current(&[replacement], false)
            .await
            .unwrap();
        let after = store.journal().await.unwrap();
        assert_eq!(after.revisions.len(), 3);
        for i in 0..2 {
            assert_eq!(
                after.revisions[i].representation,
                cut.revisions[i].representation
            );
        }
        let row: serde_json::Value =
            serde_json::from_str(&after.revisions[2].representation).unwrap();
        let first: serde_json::Value =
            serde_json::from_str(&cut.revisions[0].representation).unwrap();
        assert_eq!(first["createdAt"], "2000-02-01T12:13:14+00:00");
        assert_eq!(row["createdAt"], first["createdAt"]);
        assert_eq!(row["provenance"]["previousRevision"], retired.0.as_ref());
        assert_eq!(row["provenance"]["inception"], "import");
        assert_eq!(
            row["provenance"]["creation"]["committedAt"],
            "1998-01-01T00:00:00Z"
        );
    }
}
