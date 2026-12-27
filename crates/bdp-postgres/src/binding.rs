//! Explicit initialization and verification for an isolated installation.
//! The operator verifies documents before either action. Never attach an
//! installation to an existing log, even one with no resource revisions.
use super::*;

impl PgScope {
    /// Claim one dedicated development workspace for the lifetime of its
    /// transaction writer connection. Only coordinates cooperating servers.
    /// Separate key space from per-transaction locks (the reader is a
    /// different session). A disconnected writer cannot issue more writes.
    pub async fn claim_workspace(&mut self) -> Result<(), BdpError> {
        let writer = self
            .writer
            .as_mut()
            .ok_or_else(|| BdpError::Backend("missing writer".into()))?;
        let claimed: bool = writer
            .get_mut()
            .query_one(
                "select pg_try_advisory_lock(811, hashtext($1))",
                &[&self.scope_name],
            )
            .await
            .map_err(be)?
            .get(0);
        if !claimed {
            return Err(BdpError::Backend("workspace already open".into()));
        }
        Ok(())
    }

    pub async fn bind_installation(
        &mut self,
        digest: &str,
        initialize: bool,
    ) -> Result<(), BdpError> {
        self.bind_catalog(digest, initialize, &[]).await
    }

    /// Seed a preverified, operator-owned catalog together with the binding.
    /// Never pass import input here. On reopen the supplied rows must already
    /// be the complete, immutable system prefix of this dedicated journal.
    pub async fn bind_catalog(
        &mut self,
        digest: &str,
        initialize: bool,
        records: &[&serde_json::Value],
    ) -> Result<(), BdpError> {
        let mismatch = || BdpError::Backend("installation, scope or log identity mismatch".into());
        if digest.len() != 64
            || !digest
                .bytes()
                .all(|c| c.is_ascii_digit() || matches!(c, b'a'..=b'f'))
        {
            return Err(mismatch());
        }
        let tx = self.client.transaction().await.map_err(be)?;
        tx.batch_execute("select pg_advisory_xact_lock(623, 1)")
            .await
            .map_err(be)?;
        let name = &self.scope_name;
        // Never silently adopt an existing workspace or open traced
        // contents on a listener without the same explicit consent.
        let mode_key;
        let digest = if self.traced {
            mode_key = format!("trace-v1:{digest}");
            mode_key.as_str()
        } else {
            digest
        };
        if initialize {
            tx.batch_execute(
                "create table if not exists bdp_change_epochs (
                scope text primary key, epoch text not null);
                create table if not exists bdp_installations (
                scope text primary key, epoch text not null, digest text not null)",
            )
            .await
            .map_err(be)?;
            let used: bool = tx
                .query_one(
                    "select exists(select from resources where scope=$1)
                     or exists(select from edges where scope=$1 or to_scope=$1)
                     or exists(select from bdp_call_frames where scope=$1)
                     or exists(select from bdp_call_replay where scope=$1)
                     or exists(select from bdp_change_epochs where scope=$1)
                     or exists(select from bdp_installations where scope=$1)",
                    &[name],
                )
                .await
                .map_err(be)?
                .get(0);
            if used {
                return Err(mismatch());
            }
            let epoch = Uuid::new_v4().to_string();
            tx.execute(
                "insert into bdp_change_epochs(scope,epoch) values ($1,$2)",
                &[name, &epoch],
            )
            .await
            .map_err(be)?;
            tx.execute(
                "insert into bdp_installations(scope,epoch,digest) values ($1,$2,$3)",
                &[name, &epoch, &digest],
            )
            .await
            .map_err(be)?;
        }
        let binding = tx
            .query_opt(
                "select i.digest from bdp_installations i
            join bdp_change_epochs e using(scope,epoch) where i.scope=$1",
                &[name],
            )
            .await
            .map_err(be)?;
        if binding.as_ref().map(|r| r.get::<_, &str>(0)) != Some(digest) {
            return Err(mismatch());
        }
        let transaction = Uuid::new_v4().to_string();
        let mut seen = BTreeSet::new();
        for row in records {
            let field = |v: &serde_json::Value| {
                v.as_str()
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .ok_or_else(mismatch)
            };
            let id = field(&row["id"]["id"])?;
            let rev = field(&row["id"]["rev"])?;
            let kind = field(&row["type"])?;
            let authority = field(&row["authority"])?;
            let body = row["body"].to_string();
            if !id.starts_with("sys/")
                || !seen.insert(id.clone())
                || !matches!(kind.as_str(), "Package" | "PackageDefinition")
                || !row["body"].is_object()
                || row.as_object().map(|o| o.len()) != Some(4)
                || row["id"].as_object().map(|o| o.len()) != Some(2)
            {
                return Err(mismatch());
            }
            if initialize {
                tx.execute("insert into resources
                    (scope,id,rev,category,kind,type_id,properties,op,provenance,transaction,created_at)
                    values ($1,$2,$3,'bead',$4,$5,$6::text::jsonb,'create',
                    '{\"inception\":\"create\",\"principals\":[]}'::jsonb,$7,now())",
                    &[name,&id,&rev,&kind,&authority,&body,&transaction]).await.map_err(be)?;
            }
        }
        // Compare in append order. No extra system revisions, no later
        // substitutions, and no history before the installation transaction.
        let stored = tx
            .query(
                "select id,rev,kind,type_id,properties::text,transaction,
             (category='bead' and op='create' and prev_rev is null and metadata is null
              and type_scope is null and created_at=committed_at
              and provenance='{\"inception\":\"create\",\"principals\":[]}'::jsonb
              and content_type is null and body_text is null and body_bin is null
              and not exists (select from resources u where u.scope=$1
                  and u.id <> 'sys' and u.id not like 'sys/%'
                  and (u.ordinal <= r.ordinal or u.transaction=r.transaction))),
             committed_at::text
             from resources r where scope=$1 and (id='sys' or id like 'sys/%')
             order by ordinal",
                &[name],
            )
            .await
            .map_err(be)?;
        let mut group = None;
        let mut expected = records.iter();
        for r in stored {
            let id: &str = r.get(0);
            let key = (r.get::<_, String>(5), r.get::<_, String>(7));
            let row = expected.next().ok_or_else(mismatch)?;
            let data: serde_json::Value =
                serde_json::from_str(r.get::<_, Option<&str>>(4).ok_or_else(mismatch)?)
                    .map_err(|_| mismatch())?;
            if !r.get::<_, bool>(6)
                || key.0.is_empty()
                || group.as_ref().is_some_and(|g| g != &key)
                || row["id"]["id"] != id
                || row["id"]["rev"] != r.get::<_, &str>(1)
                || row["type"] != r.get::<_, &str>(2)
                || row["authority"] != r.get::<_, Option<&str>>(3).ok_or_else(mismatch)?
                || row["body"] != data
            {
                return Err(mismatch());
            }
            group = Some(key);
        }
        if expected.len() != 0 {
            return Err(mismatch());
        }

        tx.commit().await.map_err(be)
    }
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn protected_prefix() {
        use serde_json::json;
        let mut a = crate::tests::scope().await;
        let digest = "e".repeat(64);
        let definition = json!({"id":{"id":"sys/definitions/doc","rev":"immutable"},
            "type":"PackageDefinition","authority":"urn:model","body":{"document":"x\n"}});
        let package = json!({"id":{"id":"sys/packages/test","rev":"binding"},
            "type":"Package","authority":"urn:model","body":{"definition":definition["id"]}});
        let rows = [&definition, &package];
        a.bind_catalog(&digest, true, &rows).await.unwrap();
        let first = a.journal().await.unwrap();
        assert_eq!(first.revisions.len(), 2);
        let left = &first.revisions[0];
        let right = &first.revisions[1];
        assert_eq!(left.rev, "immutable");
        assert_eq!(left.transaction, right.transaction);
        assert!(left.ordinal < right.ordinal);
        let v: serde_json::Value = serde_json::from_str(&left.representation).unwrap();
        assert_eq!(v["provenance"]["creation"]["principals"], json!([]));
        assert_eq!(v["createdAt"], v["provenance"]["committedAt"]);
        let mut b = crate::tests::reopen(&a).await;
        b.bind_catalog(&digest, false, &rows).await.unwrap();
        assert!(b.bind_installation(&digest, false).await.is_err());
        assert!(
            b.bind_catalog(&digest, false, &[&definition])
                .await
                .is_err()
        );
        let mut changed = package.clone();
        changed["body"]["definition"]["rev"] = json!("other");
        assert!(
            b.bind_catalog(&digest, false, &[&definition, &changed])
                .await
                .is_err()
        );
        assert_eq!(b.journal().await.unwrap().revisions.len(), 2);
        b.client.execute("update resources set metadata=jsonb_build_object('x',1) where scope=$1 and id='sys/packages/test'", &[&b.scope_name]).await.unwrap();
        assert!(b.bind_catalog(&digest, false, &rows).await.is_err());
        let mut c = crate::tests::scope().await;
        assert!(
            c.bind_catalog(&digest, true, &[&definition, &definition])
                .await
                .is_err()
        );
        c.bind_catalog(&digest, true, &rows).await.unwrap();
    }

    #[tokio::test]
    async fn exclusive_writer() {
        let mut a = crate::tests::scope().await;
        let mut b = crate::tests::reopen(&a).await;
        a.claim_workspace().await.unwrap();
        assert!(b.claim_workspace().await.is_err());
        let mut other = crate::tests::scope().await;
        other.claim_workspace().await.unwrap();
        drop(a);
        // Connection shutdown is asynchronous.
        for _ in 0..100 {
            if b.claim_workspace().await.is_ok() {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        panic!("writer lock survived connection close");
    }

    #[tokio::test]
    async fn no_adoption_or_rebinding() {
        let mut a = crate::tests::scope().await;
        let digest = "a".repeat(64);
        assert!(a.bind_installation(&digest, false).await.is_err());
        assert!(a.bind_installation(&"A".repeat(64), true).await.is_err());
        let mut b = crate::tests::reopen(&a).await;
        let (left, right) = tokio::join!(
            a.bind_installation(&digest, true),
            b.bind_installation(&digest, true)
        );
        assert_ne!(left.is_ok(), right.is_ok());
        let epoch = a.journal().await.unwrap().epoch;
        assert!(a.bind_installation(&digest, true).await.is_err());
        assert!(b.bind_installation(&"b".repeat(64), false).await.is_err());
        b.bind_installation(&digest, false).await.unwrap();
        assert_eq!(b.journal().await.unwrap().epoch, epoch);
        a.client
            .execute(
                "update bdp_change_epochs set epoch='cut' where scope=$1",
                &[&a.scope_name],
            )
            .await
            .unwrap();
        assert!(b.bind_installation(&digest, false).await.is_err());
        a.client
            .execute(
                "delete from bdp_installations where scope=$1",
                &[&a.scope_name],
            )
            .await
            .unwrap();
        assert!(b.bind_installation(&digest, true).await.is_err());
        assert!(b.bind_installation(&digest, false).await.is_err());
        let mut old = crate::tests::scope().await;
        old.prepare_change_log().await.unwrap();
        assert!(old.bind_installation(&digest, true).await.is_err());
        let mut pending = crate::tests::scope().await;
        pending
            .client
            .execute(
                "insert into bdp_call_replay(scope,invocation) values ($1,'x')",
                &[&pending.scope_name],
            )
            .await
            .unwrap();
        assert!(pending.bind_installation(&digest, true).await.is_err());
        assert!(pending.journal().await.is_err());
    }
}
