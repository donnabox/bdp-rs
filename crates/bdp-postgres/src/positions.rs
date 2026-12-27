//! Issuance evidence for the anonymous, single-version development listener.
//! Only the per-log key survives loss of volatile page windows. No logical
//! resource, journal entry or per-request SQL write is needed.
use super::*;
use ring::hmac;

pub struct PagePositions {
    key: hmac::Key,
    prefix: String,
}

impl PgScope {
    /// Open only after admission. A replacement epoch has its own domain.
    pub async fn page_positions(
        &mut self,
        base: &str,
        version: &str,
    ) -> Result<PagePositions, BdpError> {
        let tx = self.client.transaction().await.map_err(be)?;
        tx.batch_execute("select pg_advisory_xact_lock(623, 1)")
            .await
            .map_err(be)?;
        tx.batch_execute(
            "create table if not exists bdp_page_domains (
            scope text not null, epoch text not null, secret bytea not null
            check (octet_length(secret)=32), primary key(scope, epoch))",
        )
        .await
        .map_err(be)?;
        tx.execute(
            "insert into bdp_page_domains(scope,epoch,secret)
            select scope,epoch,uuid_send(gen_random_uuid()) || uuid_send(gen_random_uuid())
            from bdp_change_epochs where scope=$1 on conflict do nothing",
            &[&self.scope_name],
        )
        .await
        .map_err(be)?;
        let row = tx
            .query_one(
                "select secret from bdp_page_domains join bdp_change_epochs
            using(scope,epoch) where scope=$1",
                &[&self.scope_name],
            )
            .await
            .map_err(be)?;
        tx.commit().await.map_err(be)?;
        Ok(PagePositions {
            key: hmac::Key::new(hmac::HMAC_SHA256, row.get::<_, &[u8]>(0)),
            prefix: format!("page\0{base}\0{version}\0"),
        })
    }
}

impl PagePositions {
    pub fn issue(&self) -> String {
        let nonce = Uuid::new_v4().simple().to_string();
        let tag = hmac::sign(&self.key, format!("{}{nonce}", self.prefix).as_bytes());
        format!("{nonce}{}", hex::encode(tag))
    }

    /// Not authorization. A match on a cache miss means a lost position,
    /// never permission to regenerate the result.
    pub fn issued(&self, token: &str) -> bool {
        if token.len() != 96
            || !token
                .bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
        {
            return false;
        }
        let (nonce, tag) = token.split_at(32);
        hmac::verify(
            &self.key,
            format!("{}{nonce}", self.prefix).as_bytes(),
            &hex::decode(tag).unwrap(),
        )
        .is_ok()
    }
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn issued_only_in_original_domain() {
        let mut a = crate::tests::scope().await;
        a.prepare_change_log().await.unwrap();
        let domain = a
            .page_positions("http://localhost:1234", "v1")
            .await
            .unwrap();
        let token = domain.issue();
        assert_ne!(token, domain.issue());
        for unknown in [
            "neverIssued811",
            &"0".repeat(96),
            &token.to_uppercase(),
            &format!("{}x", &token[..95]),
        ] {
            assert!(!domain.issued(unknown));
        }
        let mut b = crate::tests::reopen(&a).await;
        for (base, v, ok) in [
            ("http://localhost:1234", "v1", true),
            ("http://localhost:1234/m", "v1", false),
            ("http://localhost:1235", "v1", false),
            ("http://localhost:1234", "v2", false),
        ] {
            assert_eq!(b.page_positions(base, v).await.unwrap().issued(&token), ok);
        }
        b.client
            .execute(
                "update bdp_change_epochs set epoch='replacement' where scope=$1",
                &[&b.scope_name],
            )
            .await
            .unwrap();
        assert!(
            !b.page_positions("http://localhost:1234", "v1")
                .await
                .unwrap()
                .issued(&token)
        );
    }
}
