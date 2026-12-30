//! Keep executable activation separate from ordinary URI resolution. A URL read
//! from a service, environment or connection file never becomes an executable.
use super::*;

pub(super) struct Destination {
    pub target: String,
    pub provider: Option<Provider>,
}

pub(super) enum Provider {
    Stdio(Vec<String>),
    #[cfg(unix)]
    Pair(Vec<String>),
    #[cfg(unix)]
    Socket(PathBuf),
}

impl Destination {
    pub fn resolve(scope: &Option<String>, store: &Option<String>) -> Result<Self> {
        use bdp_cli::project::Refusal;
        if scope.as_deref().is_some_and(|s| s.starts_with("usp:")) {
            return Err(Refusal("use pipe: instead of the prototype usp: spelling".into()).into());
        }
        let Some((scheme, value)) = scope
            .as_deref()
            .and_then(|s| s.split_once(':'))
            .filter(|(k, _)| matches!(*k, "pipe" | "stdio" | "uds"))
        else {
            return Ok(Self {
                target: resolve_target(scope, store)?.context(NEED_TARGET)?,
                provider: None,
            });
        };
        if store.is_some() {
            return Err(Refusal(format!("{scheme}: conflicts with --store")).into());
        }
        #[cfg(not(unix))]
        if scheme != "stdio" {
            anyhow::bail!("{scheme}: requires Unix")
        }
        #[cfg(unix)]
        if scheme == "uds" {
            let path = PathBuf::from(value);
            if !path.is_absolute() {
                return Err(Refusal("uds: requires an absolute socket path".into()).into());
            }
            return Ok(Self {
                target: store_spelling(bdp_protocol::usp::UDS_BASE),
                provider: Some(Provider::Socket(path)),
            });
        }
        let argv = shlex::split(value)
            .ok_or_else(|| Refusal(format!("invalid quoting in {scheme}: command")))?;
        if !argv
            .first()
            .is_some_and(|p| std::path::Path::new(p).is_absolute())
        {
            return Err(Refusal(format!("{scheme}: requires an absolute executable path")).into());
        }
        #[cfg(unix)]
        if scheme == "pipe" {
            return Ok(Self {
                target: store_spelling(bdp_protocol::usp::USP_BASE),
                provider: Some(Provider::Pair(argv)),
            });
        }
        Ok(Self {
            target: store_spelling(bdp_protocol::STDIO_BASE),
            provider: Some(Provider::Stdio(argv)),
        })
    }

    pub async fn open(&self, login: Option<&authn::Binding>) -> Result<Backend> {
        use bdp_protocol::RemoteScope;
        if let Some(login) = login.filter(|b| !b.signed_out) {
            let base = self
                .target
                .strip_prefix("remote:")
                .context("expected HTTP service")?;
            let auth = login.activate(base)?;
            return Ok(Backend::Remote(
                RemoteScope::connect_protected(base, Box::new(auth))
                    .await
                    .map_err(be)?,
            ));
        }
        let Some(provider) = &self.provider else {
            return open_store(&self.target).await;
        };
        let command = |argv: &[String]| {
            let mut c = tokio::process::Command::new(&argv[0]);
            c.env_clear().args(&argv[1..]);
            c
        };
        let remote = match provider {
            Provider::Stdio(argv) => RemoteScope::connect_stdio(command(argv))
                .await
                .map_err(be)
                .with_context(|| format!("starting stdio provider {}", argv[0]))?,
            #[cfg(unix)]
            Provider::Pair(argv) => {
                let mut child = command(argv);
                child.stdout(std::io::stderr());
                RemoteScope::connect_usp(child)
                    .await
                    .map_err(be)
                    .with_context(|| format!("starting pipe: provider {}", argv[0]))?
            }
            #[cfg(unix)]
            Provider::Socket(path) => RemoteScope::connect_uds(path)
                .await
                .map_err(be)
                .with_context(|| format!("connecting to Unix socket {}", path.display()))?,
        };
        Ok(Backend::Remote(remote))
    }
}
