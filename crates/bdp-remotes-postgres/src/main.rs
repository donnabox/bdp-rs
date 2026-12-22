//! Executable-only provider. No Rust client links this package.
mod remotes;
#[cfg(test)]
mod tests;

use bdp_protocol::Server;
use std::io::{Error, ErrorKind, Result};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let [socket, database, user, port] = args.as_slice() else {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "usage: bdp-remotes-postgres SOCKET_DIRECTORY DATABASE USER PORT",
        ));
    };
    if !std::path::Path::new(socket).is_absolute() {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "expected absolute PostgreSQL socket directory",
        ));
    }
    let port = port
        .parse::<u16>()
        .ok()
        .filter(|p| *p != 0)
        .ok_or_else(|| Error::new(ErrorKind::InvalidInput, "invalid port"))?;
    let mut config = tokio_postgres::Config::new();
    #[cfg(unix)]
    config.host_path(socket);
    #[cfg(not(unix))]
    return Err(Error::new(
        ErrorKind::Unsupported,
        "requires a Unix PostgreSQL socket",
    ));
    config.dbname(database).user(user).port(port);
    let (client, driver) = config
        .connect(tokio_postgres::NoTls)
        .await
        .map_err(|_| Error::other("cannot connect to the private registry database"))?;
    tokio::spawn(async move {
        let _ = driver.await;
    });
    let registry = remotes::PgRegistry::open(client).await.map_err(|_| {
        Error::other("cannot open registry, check installation and role permissions")
    })?;
    let server = Server::new(registry).with_rc6(true);
    #[cfg(unix)]
    if std::env::var_os("BDP_USP_FD").is_some() {
        return server.serve_usp().await;
    }
    server.serve_stdio().await
}
