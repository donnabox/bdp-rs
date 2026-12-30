//! Server configuration is independent of the client's remembered connection.
use super::*;
use anyhow::ensure;
use std::{fs, io::Read, net::SocketAddr, os::unix::fs::MetadataExt, path::Path};

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    socket: PathBuf,
    port: u16,
    database: String,
    role: String,
    epoch: String,
    #[serde(default, deserialize_with = "installation")]
    installation: Option<Approval>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Approval {
    extension_sha256: String,
    catalog_sha256: String,
}

fn installation<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<Option<Approval>, D::Error> {
    <Approval as serde::Deserialize>::deserialize(d).map(Some)
}

impl Approval {
    fn verified(&self) -> Result<bdp_protocol::rc811::catalog::leaf::Installation> {
        let home =
            PathBuf::from(std::env::var_os("BDP_HOME").context("missing service directory")?);
        let dir = home.join("installation");
        private_directory(&dir)?;
        for name in ["model.md", "core.md", "extension.md"] {
            let meta = dir.join(name).symlink_metadata()?;
            ensure!(
                meta.is_file()
                    && meta.nlink() == 1
                    && meta.uid() == rustix::process::geteuid().as_raw()
                    && meta.mode() & 0o077 == 0,
                "expected private installation document"
            );
        }
        let catalog = bdp_cli::workspace::open::documents(&dir, &self.extension_sha256)?;
        ensure!(
            catalog.fingerprint() == self.catalog_sha256,
            "unverified catalog"
        );
        Ok(catalog)
    }
}

fn private_directory(path: &Path) -> Result<()> {
    let m = path.symlink_metadata()?;
    ensure!(
        path.is_absolute()
            && path.canonicalize()? == path
            && m.is_dir()
            && m.uid() == rustix::process::geteuid().as_raw()
            && m.mode() & 0o077 == 0,
        "expected canonical private directory"
    );
    Ok(())
}

fn manifest() -> Result<Option<Manifest>> {
    use rustix::fs::{Mode, OFlags, open};
    let Some(home) = std::env::var_os("BDP_HOME") else {
        return Ok(None);
    };
    let home = PathBuf::from(home);
    let path = home.join("server.json");
    match path.symlink_metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        other => {
            other?;
        }
    }
    private_directory(&home)?;
    let file = fs::File::from(open(
        &path,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )?);
    let m = file.metadata()?;
    ensure!(
        m.is_file()
            && m.uid() == rustix::process::geteuid().as_raw()
            && m.mode() & 0o077 == 0
            && m.nlink() == 1,
        "expected private server configuration"
    );
    let mut data = Vec::new();
    file.take(16385).read_to_end(&mut data)?;
    ensure!(data.len() <= 16384, "oversize server configuration");
    Ok(Some(
        serde_json::from_slice(&data).context("invalid server configuration")?,
    ))
}

pub(super) async fn try_serve(cli: &Cli, target: &str) -> Result<()> {
    let Cmd::Serve {
        bind,
        base_url,
        rc51,
        rc6,
        rc7,
        operations,
        presentation_fixture,
        bearer_file,
        stdio,
    } = &cli.cmd
    else {
        return Ok(());
    };
    let spec = target.strip_prefix("rust:").unwrap_or(target);
    if spec != "pg" && !spec.starts_with("pg:") {
        return Ok(());
    }
    let Some(m) = manifest()? else { return Ok(()) };
    ensure!(
        bearer_file.is_none() && !*stdio && std::env::var_os("BDP_USP_FD").is_none() && !*rc51
            && !*rc6
            && !*rc7
            && !*operations
            && !*presentation_fixture
            && std::env::var_os("BDP_RC6_FIXTURE").is_none()
            && std::env::var("BDP_RC6").as_deref() != Ok("1"),
        "incompatible legacy configuration"
    );
    let conn = spec
        .strip_prefix("pg:")
        .context("explicit local connection required")?;
    ensure!(
        cli.scope.is_some() != cli.store.is_some(),
        "explicit local scope required"
    );
    private_directory(&m.socket)?;
    let addr: SocketAddr = bind.as_deref().unwrap_or("127.0.0.1:8080").parse()?;
    ensure!(addr.ip().is_loopback(), "expected loopback listener");
    let origin = format!("http://{addr}");
    let mount = base_url
        .as_deref()
        .unwrap_or(&origin)
        .strip_prefix(&origin)
        .context("base must match listener")?;
    let mount = match mount {
        "/" | "" => "",
        x => {
            let x = x.strip_suffix('/').unwrap_or(x);
            ensure!(
                x.starts_with('/')
                    && x[1..].split('/').all(|part| !part.is_empty()
                        && !matches!(part, "." | ".." | "-")
                        && part
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"-._~".contains(&b))),
                "invalid mount"
            );
            x
        }
    };
    ensure!(
        base_url.is_none() || addr.port() != 0,
        "explicit base requires fixed port"
    );
    let catalog = m
        .installation
        .as_ref()
        .map(Approval::verified)
        .transpose()?;
    let mut store = bdp_postgres::PgScope::reopen(
        conn,
        bdp_postgres::prepared::Prepared {
            socket: &m.socket,
            port: m.port,
            database: &m.database,
            role: &m.role,
            epoch: &m.epoch,
            installation: catalog.as_ref().map(|c| c.fingerprint()),
        },
    )
    .await
    .map_err(|_| anyhow!("unverified database"))?;
    if let Some(c) = &catalog {
        store = bdp_cli::workspace::open::admit(store, c, false).await?;
    } else {
        store
            .claim_workspace()
            .await
            .map_err(|_| anyhow!("workspace unavailable"))?;
        let cut = store
            .journal()
            .await
            .map_err(|_| anyhow!("unverified journal"))?;
        ensure!(
            cut.epoch == m.epoch && cut.revisions.is_empty() && cut.trace.frames.is_empty(),
            "expected empty kernel journal"
        );
    }
    let listener = tokio::net::TcpListener::bind(addr).await?;
    let base = format!("http://{}{mount}", listener.local_addr()?);
    let positions = store
        .retained_positions(&base, bdp_protocol::rc811::VERSION)
        .await
        .map_err(|_| anyhow!("missing page domain"))?;
    rc811::local::listen(
        store, listener, base, mount, positions, catalog, false, false, None,
    )
    .await?;
    anyhow::bail!("listener stopped")
}
