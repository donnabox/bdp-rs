//! Optional private storage adapter, separate from the client command package.
//! Never registered on a normal data scope. The host supplies a dedicated
//! connection and validates filesystem, launch and credential trust.
use bdp_primitives::*;
use serde::{Deserialize, Serialize};
use tokio_postgres::Client;
use uuid::Uuid;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Protocol {
    Bdp,
    V0,
    Workspace,
    Dolt,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Endpoint {
    pub uri: String,
    pub protocol: Protocol,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ca_file: Option<String>,
    pub allow_plaintext: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct LoginBinding {
    pub provider: String,
    pub account: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Destination {
    pub endpoint: Endpoint,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub login: Option<LoginBinding>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Remote {
    pub name: String,
    pub destination: Destination,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub enum Selection {
    Named { name: String },
    Connected { destination: Destination },
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct DirectoryDefault {
    pub directory: String,
    pub selection: Selection,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Registry {
    pub remotes: Vec<Remote>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_default: Option<String>,
    pub directories: Vec<DirectoryDefault>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Snapshot {
    pub revision: String,
    pub registry: Registry,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub enum Placement {
    User {},
    Directory { directory: String },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub enum Subject {
    Named { name: String },
    Connected { directory: String },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum Edit {
    Add {
        remote: Remote,
        #[serde(skip_serializing_if = "Option::is_none")]
        make_default: Option<Placement>,
    },
    Remove {
        name: String,
        force: bool,
    },
    Choose {
        placement: Placement,
        name: String,
    },
    Clear {
        placement: Placement,
    },
    Connect {
        directory: String,
        endpoint: Endpoint,
        force: bool,
    },
    Disconnect {
        directory: String,
    },
    BindLogin {
        subject: Subject,
        login: LoginBinding,
    },
}

fn invalid(detail: &str) -> BdpError {
    BdpError::InvalidParameter {
        param: "arguments".into(),
        detail: detail.into(),
    }
}
fn text(s: &str) -> bool {
    !s.trim().is_empty() && !s.chars().any(char::is_control)
}
fn directory_ok(s: &str) -> bool {
    s == "/"
        || (s.starts_with('/')
            && text(s)
            && s[1..].split('/').all(|p| !matches!(p, "" | "." | "..")))
}
fn endpoint_ok(e: &Endpoint) -> bool {
    if !text(&e.uri)
        || e.project_id.as_deref().is_some_and(|s| !text(s))
        || e.scope
            .as_deref()
            .is_some_and(|s| !text(s) || url::Url::parse(s).is_err())
        || e.ca_file.as_deref().is_some_and(|s| !text(s))
    {
        return false;
    }
    if let Some(cmd) = e
        .uri
        .strip_prefix("pipe:")
        .or_else(|| e.uri.strip_prefix("stdio:"))
    {
        return e.protocol == Protocol::Bdp
            && shlex::split(cmd)
                .is_some_and(|words| words.first().is_some_and(|exe| exe.starts_with('/')))
            && !e.allow_plaintext
            && e.ca_file.is_none();
    }
    let Ok(u) = url::Url::parse(&e.uri) else {
        return false;
    };
    if !u.username().is_empty()
        || u.password().is_some()
        || u.query().is_some()
        || u.fragment().is_some()
        || e.uri.contains('\\')
        || e.uri.trim() != e.uri
    {
        return false;
    }
    match e.protocol {
        Protocol::Workspace => {
            e.uri.starts_with("workspace:///")
                && u.host().is_none()
                && directory_ok(u.path())
                && e.ca_file.is_none()
                && !e.allow_plaintext
        }
        Protocol::Dolt => {
            u.scheme() == "dolt"
                && u.host().is_some()
                && u.port().is_some_and(|p| p != 0)
                && u.path().len() > 1
                && !u.path()[1..].contains('/')
                && !e.allow_plaintext
        }
        Protocol::Bdp | Protocol::V0 => {
            matches!(u.scheme(), "https" | "http") && u.host().is_some()
        }
    }
}
fn login_ok(l: &LoginBinding) -> bool {
    text(&l.provider) && text(&l.account) && l.label.as_deref().is_none_or(text)
}
fn destination_ok(d: &Destination) -> bool {
    endpoint_ok(&d.endpoint) && d.login.as_ref().is_none_or(login_ok)
}

impl Registry {
    fn contains(&self, name: &str) -> bool {
        self.remotes.iter().any(|r| r.name == name)
    }
    fn valid(&self) -> bool {
        self.remotes.windows(2).all(|w| w[0].name < w[1].name)
            && self
                .directories
                .windows(2)
                .all(|w| w[0].directory < w[1].directory)
            && self
                .remotes
                .iter()
                .all(|r| text(&r.name) && !r.name.contains('/') && destination_ok(&r.destination))
            && self
                .user_default
                .as_deref()
                .is_none_or(|n| self.contains(n))
            && self.directories.iter().all(|d| {
                directory_ok(&d.directory)
                    && match &d.selection {
                        Selection::Named { name } => self.contains(name),
                        Selection::Connected { destination } => destination_ok(destination),
                    }
            })
    }
    fn place(&mut self, p: Placement, name: Option<String>) -> Result<(), &'static str> {
        if name.as_deref().is_some_and(|n| !self.contains(n)) {
            return Err("unknown remote");
        }
        match p {
            Placement::User {} => self.user_default = name,
            Placement::Directory { directory } => {
                if !directory_ok(&directory) {
                    return Err("expected canonical absolute directory");
                }
                if self.directories.iter().any(|d| {
                    d.directory == directory && matches!(d.selection, Selection::Connected { .. })
                }) {
                    return Err("unnamed connection exists, disconnect first");
                }
                self.directories.retain(|d| d.directory != directory);
                if let Some(name) = name {
                    self.directories.push(DirectoryDefault {
                        directory,
                        selection: Selection::Named { name },
                    })
                }
            }
        }
        Ok(())
    }

    // Consume the previous value so a rejected compound edit cannot leak a partial result.
    pub fn edited(mut self, edit: Edit) -> Result<Self, &'static str> {
        match edit {
            Edit::Add {
                remote,
                make_default,
            } => {
                if self.contains(&remote.name) || remote.destination.login.is_some() {
                    return Err("add requires a new name without a login");
                }
                let name = remote.name.clone();
                self.remotes.push(remote);
                if let Some(p) = make_default {
                    self.place(p, Some(name))?
                }
            }
            Edit::Choose { placement, name } => self.place(placement, Some(name))?,
            Edit::Clear { placement } => self.place(placement, None)?,
            Edit::Remove { name, force } => {
                if !self.contains(&name) {
                    return Err("unknown remote");
                }
                let selected = |d: &DirectoryDefault| matches!(&d.selection,Selection::Named{name:n} if n==&name);
                let user = self.user_default.as_ref() == Some(&name);
                if !force && (user || self.directories.iter().any(selected)) {
                    return Err("remote is a default, clear it or use --force");
                }
                if user {
                    self.user_default = None
                }
                self.directories.retain(|d| !selected(d));
                self.remotes.retain(|r| r.name != name);
            }
            Edit::Connect {
                directory,
                endpoint,
                force,
            } => {
                let mut login = None;
                if let Some(d) = self.directories.iter().find(|d| d.directory == directory) {
                    match &d.selection {
                        Selection::Connected { destination }
                            if destination.endpoint == endpoint =>
                        {
                            login = destination.login.clone()
                        }
                        _ if !force => return Err("directory already bound, use --force"),
                        _ => (),
                    }
                }
                self.directories.retain(|d| d.directory != directory);
                self.directories.push(DirectoryDefault {
                    directory,
                    selection: Selection::Connected {
                        destination: Destination { endpoint, login },
                    },
                });
            }
            Edit::Disconnect { directory } => {
                let i = self
                    .directories
                    .iter()
                    .position(|d| {
                        d.directory == directory
                            && matches!(d.selection, Selection::Connected { .. })
                    })
                    .ok_or("no unnamed connection at this directory")?;
                self.directories.remove(i);
            }
            Edit::BindLogin { subject, login } => {
                let dest = match subject {
                    Subject::Named { name } => self
                        .remotes
                        .iter_mut()
                        .find(|r| r.name == name)
                        .map(|r| &mut r.destination),
                    Subject::Connected { directory } => self
                        .directories
                        .iter_mut()
                        .find(|d| d.directory == directory)
                        .and_then(|d| match &mut d.selection {
                            Selection::Connected { destination } => Some(destination),
                            _ => None,
                        }),
                }
                .ok_or("missing login target")?;
                dest.login = Some(login);
            }
        }
        self.remotes.sort_by(|a, b| a.name.cmp(&b.name));
        self.directories
            .sort_by(|a, b| a.directory.cmp(&b.directory));
        if !self.valid() {
            return Err("invalid registry entry");
        }
        Ok(self)
    }
}

/// One registry per PostgreSQL login in a dedicated trusted database.
/// Pass an authenticated connection. Never derive the login from Call arguments.
pub struct PgRegistry {
    client: Client,
}

fn db_error(_: tokio_postgres::Error) -> BdpError {
    BdpError::Backend("personal registry database operation failed".into())
}
fn corrupt() -> BdpError {
    BdpError::Backend("invalid stored registry".into())
}

impl PgRegistry {
    /// Open this login's registry after installation. Concurrent opens share the first revision.
    pub async fn open(client: Client) -> Result<Self, BdpError> {
        let revision = Uuid::new_v4().to_string();
        client.execute(
            "INSERT INTO public.bdp_personal_remotes(owner_oid,revision,registry)
                    VALUES((SELECT oid FROM pg_catalog.pg_roles WHERE rolname=session_user),$1,'{\"remotes\":[],\"directories\":[]}')
                    ON CONFLICT (owner_oid) DO NOTHING",
            &[&revision],
        )
        .await
        .map_err(db_error)?;
        Ok(Self { client })
    }

    pub async fn snapshot(&self) -> Result<Snapshot, BdpError> {
        let row = self
            .client
            .query_one(
                "SELECT revision,registry::text FROM public.bdp_personal_remotes
                                       WHERE owner_oid=(SELECT oid FROM pg_catalog.pg_roles WHERE rolname=session_user)",
                &[],
            )
            .await
            .map_err(db_error)?;
        let registry: Registry =
            serde_json::from_str(row.try_get(1).map_err(db_error)?).map_err(|_| corrupt())?;
        if !registry.valid() {
            return Err(corrupt());
        }
        Ok(Snapshot {
            revision: row.try_get(0).map_err(db_error)?,
            registry,
        })
    }

    pub async fn apply(&self, revision: String, edit: Edit) -> Result<Snapshot, BdpError> {
        let old = self.snapshot().await?;
        let stale = || BdpError::PreconditionFailed {
            id: ResourceId::head(Scope::This, Id("sys/packages/remotes/apply".into())),
            detail: "registry changed, read a fresh snapshot".into(),
        };
        if old.revision != revision {
            return Err(stale());
        }
        let registry = old.registry.edited(edit).map_err(invalid)?;
        let next = Uuid::new_v4().to_string();
        let json = serde_json::to_string(&registry).map_err(|_| corrupt())?;
        // PostgreSQL rechecks the revision predicate after waiting for a writer.
        let changed = self
            .client
            .execute(
                "UPDATE public.bdp_personal_remotes SET revision=$1,registry=$2::text::jsonb
            WHERE owner_oid=(SELECT oid FROM pg_catalog.pg_roles WHERE rolname=session_user) AND revision=$3",
                &[&next, &json, &revision],
            )
            .await
            .map_err(db_error)?;
        if changed != 1 {
            return Err(stale());
        }
        Ok(Snapshot {
            revision: next,
            registry,
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ApplyArgs {
    revision: String,
    edit: Edit,
}

fn record_schema() -> RawJson {
    RawJson(r#"{"kind":"record","open":true,"properties":[]}"#.into())
}

impl BdpScope for PgRegistry {
    fn capabilities(&self) -> Vec<PrimitiveCapabilities> {
        vec![
            PrimitiveCapabilities::Get(GetCaps { selector: false }),
            PrimitiveCapabilities::Call(CallCaps {}),
        ]
    }
    fn scope_capabilities(&self) -> ScopeCapabilities {
        ScopeCapabilities {
            storage_classes: vec![StorageClass::Durable],
            revision_model: RevisionModel::Unversioned,
            id_model: IdModel::Reusable,
            aliases: None,
            body_form_spill: false,
        }
    }
    async fn get(
        &self,
        r: &ResourceId,
        _: Option<&Selector>,
    ) -> Result<BdpResult<Resource>, BdpError> {
        Err(BdpError::NotFound(r.clone()))
    }
    fn operations(&self) -> Vec<OperationDecl> {
        ["snapshot", "apply"]
            .into_iter()
            .map(|name| {
                let read = name == "snapshot";
                let parameters = if read {
                    vec![]
                } else {
                    [
                        (
                            "revision",
                            RawJson(r#"{"kind":"scalar","of":"string"}"#.into()),
                        ),
                        ("edit", record_schema()),
                    ]
                    .into_iter()
                    .map(|(n, t)| ParameterDecl {
                        name: n.into(),
                        required: Some(true),
                        ty: t,
                        ..Default::default()
                    })
                    .collect()
                };
                OperationDecl {
                    address: Some(format!("sys/packages/remotes/{name}")),
                    member_name: name.into(),
                    parameters,
                    safe: Some(read),
                    atomic: Some(true),
                    response_format: Some(vec!["json".into()]),
                    success: Some(record_schema()),
                    ..Default::default()
                }
            })
            .collect()
    }
    async fn call(&self, op: &ResourceId, req: Request) -> Result<BdpResult<CallReply>, BdpError> {
        if op.scope != Scope::This || op.rev.is_some() {
            return Err(BdpError::NotFound(op.clone()));
        }
        let mut request: serde_json::Value =
            serde_json::from_slice(&req.0 .0).map_err(|_| invalid("expected Call object"))?;
        let args = request
            .get_mut("arguments")
            .ok_or_else(|| invalid("missing arguments"))?
            .take();
        let result = match op.id.0.as_ref() {
            "sys/packages/remotes/snapshot" => {
                if args.as_object().is_none_or(|m| !m.is_empty()) {
                    return Err(invalid("expected empty arguments"));
                }
                self.snapshot().await
            }
            "sys/packages/remotes/apply" => {
                let a: ApplyArgs = serde_json::from_value(args)
                    .map_err(|_| invalid("expected revision and valid edit"))?;
                self.apply(a.revision, a.edit).await
            }
            _ => return Err(BdpError::NotFound(op.clone())),
        };
        let outcome = match result {
            Ok(snapshot) => Outcome::Ok(CallValue::Reply(Reply(RawJson(
                serde_json::to_vec(&snapshot).map_err(|_| corrupt())?.into(),
            )))),
            Err(e) => Outcome::Fault(e),
        };
        Ok(BdpResult::ok(CallReply::bare(outcome)))
    }
}
