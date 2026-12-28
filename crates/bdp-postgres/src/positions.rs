//! Issuance evidence for the anonymous, single-version development listener.
//! Retain anonymous page cuts outside logical resources and the journal.
use super::*;
use ring::hmac;

pub struct PagePositions {
    key: hmac::Key,
    prefix: String,
}

impl PgScope {
    /// Read the provisioned domain without creating a table or a new key.
    pub async fn retained_positions(
        &self,
        base: &str,
        version: &str,
    ) -> Result<PagePositions, BdpError> {
        let row = self.client.query_one(
            "select secret from bdp_page_domains join bdp_change_epochs using(scope,epoch) where scope=$1",
            &[&self.scope_name],
        ).await.map_err(be)?;
        let key: &[u8] = row.try_get(0).map_err(be)?;
        if key.len() != 32 {
            return Err(BdpError::Backend("invalid page domain".into()));
        }
        Ok(PagePositions {
            key: hmac::Key::new(hmac::HMAC_SHA256, key),
            prefix: format!("page\0{base}\0{version}\0"),
        })
    }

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
            check (octet_length(secret)=32), primary key(scope, epoch));
            create table if not exists bdp_page_cuts(cut text primary key, scope text not null, items text[] not null);
            create table if not exists bdp_page_windows(
                token text primary key, cut text not null references bdp_page_cuts on delete cascade,
                parent text, first_row integer not null check(first_row>0),
                page_size integer not null check(page_size>0), markdown boolean not null,
                expires timestamptz not null, unique(parent,markdown));
            create index if not exists bdp_page_expiry on bdp_page_windows(cut,expires)",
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

/// A resource listing can include the same rows as a discovery index.
/// Remember the originating collection even on a machine-to-Markdown switch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageKind {
    Resources,
    Types,
    Operations,
}

/// A previously issued position into immutable, already-projected rows.
pub struct PageWindow {
    pub kind: PageKind,
    pub rows: Vec<String>,
    pub start: usize,
    pub size: usize,
    pub markdown: bool,
}

impl PagePositions {
    /// Lifetime starts once per successor. Allow a delivery margin beyond
    /// the advertised minute on the dedicated loopback listener.
    pub const MIN_SECONDS: i32 = 60;

    pub async fn load(&self, store: &PgScope, token: &str) -> Result<Option<PageWindow>, BdpError> {
        if !self.issued(token) {
            return Ok(None);
        }
        let row = store
            .client
            .query_opt(
                "select c.items,w.first_row,w.page_size,w.markdown,c.cut
            from bdp_page_windows w join bdp_page_cuts c using(cut)
            where w.token=$1 and c.scope=$2 and w.expires>clock_timestamp()
            and w.first_row < cardinality(c.items)",
                &[&token, &store.scope_name],
            )
            .await
            .map_err(be)?;
        Ok(row.map(|r| PageWindow {
            kind: match r.get::<_, &str>(4).split_once(':') {
                Some(("types", _)) => PageKind::Types,
                Some(("operations", _)) => PageKind::Operations,
                _ => PageKind::Resources,
            },
            rows: r.get(0),
            start: r.get::<_, i32>(1) as usize,
            size: r.get::<_, i32>(2) as usize,
            markdown: r.get(3),
        }))
    }

    /// Commit the cut before exposing the URL. Only initial issuance stores
    /// rows. Subsequent branches share the immutable cut and have independent
    /// deadlines. Repeating a branch never refreshes its deadline.
    pub async fn retain(
        &self,
        store: &PgScope,
        parent: Option<&str>,
        rows: &[String],
        start: usize,
        size: usize,
        markdown: bool,
    ) -> Result<String, BdpError> {
        self.retain_cut(
            store,
            parent,
            (PageKind::Resources, rows),
            start,
            size,
            markdown,
        )
        .await
    }

    /// The private cut key is text. Existing untagged cuts retain their
    /// original rendering. Descendants reuse their parent's key verbatim.
    pub async fn retain_cut(
        &self,
        store: &PgScope,
        parent: Option<&str>,
        (kind, rows): (PageKind, &[String]),
        start: usize,
        size: usize,
        markdown: bool,
    ) -> Result<String, BdpError> {
        let invalid = || BdpError::Backend("invalid page position".into());
        if start >= rows.len() || size == 0 || parent.is_some_and(|p| !self.issued(p)) {
            return Err(invalid());
        }
        let start = i32::try_from(start).map_err(|_| invalid())?;
        let size = i32::try_from(size).map_err(|_| invalid())?;
        let mut writer = store.writer.as_ref().ok_or_else(invalid)?.lock().await;
        let tx = writer.transaction().await.map_err(be)?;
        // Serialize branch creation with cleanup across local listeners.
        tx.batch_execute("select pg_advisory_xact_lock(623, 2)")
            .await
            .map_err(be)?;
        let cut: String = if let Some(p) = parent {
            if let Some(r) = tx
                .query_opt(
                    "select token from bdp_page_windows where parent=$1 and markdown=$2",
                    &[&p, &markdown],
                )
                .await
                .map_err(be)?
            {
                let token: String = r.get(0);
                if !self.issued(&token) {
                    return Err(invalid());
                }
                tx.commit().await.map_err(be)?;
                return Ok(token);
            }
            tx.query_one("select cut from bdp_page_windows where token=$1", &[&p])
                .await
                .map_err(be)?
                .get(0)
        } else {
            // Dedicated local profile. Fail before publishing an oversized cut.
            if rows.iter().map(String::len).sum::<usize>() > 8 * 1024 * 1024 {
                return Err(BdpError::Backend("page snapshot too large".into()));
            }
            let id = Uuid::new_v4();
            let cut = match kind {
                PageKind::Resources => id.to_string(),
                PageKind::Types => format!("types:{id}"),
                PageKind::Operations => format!("operations:{id}"),
            };
            tx.execute(
                "insert into bdp_page_cuts(cut,items,scope) values($1,$2,$3)",
                &[&cut, &rows, &store.scope_name],
            )
            .await
            .map_err(be)?;
            cut
        };
        // Discard a walk only after its last issued branch expires.
        tx.execute(
            "delete from bdp_page_cuts c where c.scope=$1 and c.cut<>$2 and not exists
            (select from bdp_page_windows w where w.cut=c.cut and w.expires>statement_timestamp())",
            &[&store.scope_name, &cut],
        )
        .await
        .map_err(be)?;
        let token = self.issue();
        tx.execute(
            "insert into bdp_page_windows(token,cut,parent,first_row,page_size,markdown,expires)
            values($1,$2,$3,$4,$5,$6,clock_timestamp()+make_interval(secs=>$7))",
            &[
                &token,
                &cut,
                &parent,
                &start,
                &size,
                &markdown,
                &f64::from(Self::MIN_SECONDS + 5),
            ],
        )
        .await
        .map_err(be)?;
        tx.commit().await.map_err(be)?;
        Ok(token)
    }
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn independent_deadlines_and_stable_branches() {
        let mut a = crate::tests::scope().await;
        a.prepare_change_log().await.unwrap();
        let d = a.page_positions("base", "wire").await.unwrap();
        let rows = vec!["a".to_string(), "b".to_string(), "c".to_string()];
        let first = d.retain(&a, None, &rows, 1, 1, false).await.unwrap();
        let mut b = crate::tests::reopen(&a).await;
        let d = b.page_positions("base", "wire").await.unwrap();
        assert_eq!(d.load(&b, &first).await.unwrap().unwrap().rows, rows);
        let child = d
            .retain(&b, Some(&first), &rows, 2, 1, false)
            .await
            .unwrap();
        let md = d.retain(&b, Some(&first), &rows, 2, 1, true).await.unwrap();
        assert_ne!(md, child);
        assert!(d.load(&b, &md).await.unwrap().unwrap().markdown);
        let parameters: &[&(dyn tokio_postgres::types::ToSql + Sync)] = &[&child];
        let deadline = || {
            b.client.query_one(
                "select expires::text from bdp_page_windows where token=$1",
                parameters,
            )
        };
        let before: String = deadline().await.unwrap().get(0);
        assert_eq!(
            child,
            d.retain(&b, Some(&first), &rows, 2, 1, false)
                .await
                .unwrap()
        );
        assert_eq!(before, deadline().await.unwrap().get::<_, String>(0));
        b.client
            .execute(
                "update bdp_page_windows set expires=now() where token=$1",
                &[&first],
            )
            .await
            .unwrap();
        assert!(d.load(&b, &first).await.unwrap().is_none());
        assert_eq!(d.load(&b, &child).await.unwrap().unwrap().start, 2);
        b.client
            .execute(
                "update bdp_page_windows set expires=now() where parent=$1",
                &[&first],
            )
            .await
            .unwrap();
        let other = d.retain(&b, None, &rows, 1, 1, false).await.unwrap();
        assert!(
            b.client
                .query_opt("select 1 from bdp_page_windows where token=$1", &[&child])
                .await
                .unwrap()
                .is_none()
        );
        assert!(d.load(&b, &other).await.unwrap().is_some());
        assert!(
            d.retain(
                &b,
                None,
                &["x".repeat(8 * 1024 * 1024), "y".into()],
                1,
                1,
                false
            )
            .await
            .is_err()
        );
    }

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
