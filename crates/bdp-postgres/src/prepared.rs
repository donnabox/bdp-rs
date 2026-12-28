//! Open an externally provisioned, dedicated local database. Neither
//! connection is allowed to bootstrap, migrate or guess an installation.
use super::*;

pub struct Prepared<'a> {
    pub socket: &'a std::path::Path,
    pub port: u16,
    pub database: &'a str,
    pub role: &'a str,
    pub epoch: &'a str,
    pub installation: Option<&'a str>,
}

fn mismatch() -> BdpError {
    BdpError::Backend("unverified PostgreSQL service destination".into())
}

impl PgScope {
    #[cfg(unix)]
    pub async fn reopen(conn: &str, expected: Prepared<'_>) -> Result<Self, BdpError> {
        use tokio_postgres::config::Host;
        // Do not let last-option-wins parsing hide a competing target.
        // The local service accepts single, unquoted libpq key/value pairs.
        let mut names = std::collections::HashSet::new();
        for word in conn.split_ascii_whitespace() {
            let (name, value) = word.split_once('=').ok_or_else(mismatch)?;
            if !matches!(name, "host" | "port" | "dbname" | "user")
                || !names.insert(name)
                || value.is_empty()
                || value.contains(['\\', '\''])
            {
                return Err(mismatch());
            }
        }
        let cfg: tokio_postgres::Config = conn.parse().map_err(|_| mismatch())?;
        if !matches!(cfg.get_hosts(), [Host::Unix(p)] if p == expected.socket)
            || !cfg.get_hostaddrs().is_empty()
            || cfg.get_ports() != [expected.port]
            || cfg.get_dbname() != Some(expected.database)
            || cfg.get_user() != Some(expected.role)
            || cfg.get_options().is_some()
            || !expected.socket.is_absolute()
            || expected.port == 0
            || expected.epoch.is_empty()
        {
            return Err(mismatch());
        }
        let mut store = Self::sessions(conn, "bdp".into()).await?;
        for session in [&store.client, store.writer.as_mut().unwrap().get_mut()] {
            session
                .batch_execute("set search_path = pg_catalog, public")
                .await
                .map_err(be)?;
            let row = session
                .query_one(
                    "select current_database()::text=$1 and current_user::text=$2
                and inet_server_addr() is null and current_setting('port')::int=$3
                and s.epoch=$4 and s.scope='bdp'
                and ($5::text is not null or (
                    not exists(select from public.resources)
                    and not exists(select from public.edges)
                    and not exists(select from public.bdp_call_frames)
                    and not exists(select from public.bdp_call_replay)
                    and not exists(select from public.bdp_installations)))
                and i.digest is not distinct from $5::text
                and (i.scope is null or i.epoch=s.epoch)
               from public.bdp_server_identity s join public.bdp_change_epochs e using(scope,epoch)
               join public.bdp_page_domains d using(scope,epoch)
               left join public.bdp_installations i using(scope)",
                    &[
                        &expected.database,
                        &expected.role,
                        &i32::from(expected.port),
                        &expected.epoch,
                        &expected.installation,
                    ],
                )
                .await
                .map_err(be)?;
            if row.try_get::<_, Option<bool>>(0).map_err(be)? != Some(true) {
                return Err(mismatch());
            }
            session.batch_execute("select token from public.bdp_page_windows limit 0; select cut from public.bdp_page_cuts limit 0").await.map_err(be)?;
        }
        Ok(store)
    }
}
