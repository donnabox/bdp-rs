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
        tx.commit().await.map_err(be)
    }
}

#[cfg(test)]
mod tests {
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
