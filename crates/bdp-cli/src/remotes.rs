//! Personal routing for BDP endpoints only. Never place a nickname on the wire.
use super::*;
use bdp_cli::project::Refusal;
use serde_json::{json, Value};
use std::{fs, io::Write, path::Path};

const VERBS: &[&str] = &["add", "list", "show", "rename", "remove", "default", "help"];
fn name_ok(name: &str) -> bool {
    (1..=63).contains(&name.len())
        && !VERBS.contains(&name)
        && name.bytes().enumerate().all(|(i, c)| {
            c.is_ascii_lowercase() || c.is_ascii_digit() || (i != 0 && matches!(c, b'-' | b'_'))
        })
}
fn endpoint(raw: &str) -> Result<String> {
    if raw.starts_with("pipe:") || raw.starts_with("stdio:") || raw.starts_with("uds:") {
        if raw.chars().any(char::is_control) {
            return Err(Refusal("invalid endpoint".into()).into());
        }
        Destination::resolve(&Some(raw.into()), &None)?;
        return Ok(raw.into());
    }
    let invalid = || {
        Refusal(
            "use an absolute HTTP(S) service root without credentials, query or fragment".into(),
        )
    };
    if !raw.starts_with("http://") && !raw.starts_with("https://")
        || raw.contains('\\')
        || raw.chars().any(|c| c.is_control() || c.is_whitespace())
        || raw
            .split_once("://")
            .is_some_and(|(_, v)| v.split('/').next().unwrap_or("").contains('@'))
    {
        return Err(invalid().into());
    }
    let url = url::Url::parse(raw).map_err(|_| invalid())?;
    if !url.has_host()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(invalid().into());
    }
    Ok(url.as_str().trim_end_matches('/').into())
}
#[derive(Default, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Registry {
    endpoints: BTreeMap<String, String>,
    default: Option<String>,
    directories: BTreeMap<PathBuf, String>,
}
fn path() -> Result<PathBuf> {
    let path = connection_path()?.with_file_name("remotes.json");
    if !path.is_absolute() {
        return Err(
            Refusal("personal remote configuration requires an absolute home".into()).into(),
        );
    }
    Ok(path)
}
impl Registry {
    pub fn load() -> Result<Self> {
        let file = path()?;
        #[cfg(unix)]
        if let Ok(info) = file.symlink_metadata() {
            use std::os::unix::fs::PermissionsExt;
            if !info.is_file() || info.permissions().mode() & 0o022 != 0 {
                return Err(Refusal("personal remote configuration must be a regular file writable only by its owner".into()).into());
            }
        }
        let bytes = match fs::read(file) {
            Ok(data) => data,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(e.into()),
        };
        let r: Self =
            serde_json::from_slice(&bytes).context("invalid personal remote configuration")?;
        for (n, v) in &r.endpoints {
            if !name_ok(n) || endpoint(v)? != *v {
                return Err(Refusal("invalid saved remote".into()).into());
            }
        }
        for alias in r.directories.values().chain(r.default.iter()) {
            r.lookup(alias)?;
        }
        Ok(r)
    }
    fn lookup(&self, n: &str) -> Result<&str> {
        self.endpoints.get(n).map(String::as_str).ok_or_else(|| {
            Refusal(if name_ok(n) {
                format!("unknown remote {n} (see bdp remote list)")
            } else {
                "invalid remote name".into()
            })
            .into()
        })
    }
    fn free(&self, n: &str) -> Result<()> {
        if !name_ok(n) {
            return Err(Refusal("invalid or reserved remote name".into()).into());
        }
        if let Some(url) = self.endpoints.get(n) {
            return Err(Refusal(format!("remote {n} already names {url}")).into());
        }
        Ok(())
    }
    fn nearest(&self) -> Result<Option<(&PathBuf, &String)>> {
        Ok(std::env::current_dir()?
            .ancestors()
            .find_map(|d| self.directories.get_key_value(d)))
    }
    pub fn select(&self, explicit: Option<&str>) -> Result<Option<String>> {
        if let Some(raw) = explicit {
            if raw.starts_with("http://") || raw.starts_with("https://") {
                return Ok(Some(endpoint(raw)?));
            }
            return Ok(Some(self.lookup(raw)?.into()));
        }
        if let Some(n) = std::env::var_os("BDP_REMOTE") {
            let raw = n.to_str().context("BDP_REMOTE must be UTF-8")?;
            if !raw.is_empty() {
                return self.select(Some(raw));
            }
        }
        if std::env::var("BDP_SCOPE").is_ok_and(|s| !s.trim().is_empty()) {
            return Ok(None);
        }
        if !self.directories.is_empty() {
            if let Some((_, n)) = self.nearest()? {
                return Ok(Some(self.lookup(n)?.into()));
            }
        }
        if self.default.is_some() && read_connection().is_none() {
            return self.select(self.default.as_deref());
        }
        Ok(None)
    }
    fn save(&self, path: &Path) -> Result<()> {
        let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
        let mut opts = fs::OpenOptions::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts.write(true).create_new(true).open(&tmp)?;
        let result = (|| -> Result<()> {
            file.write_all(&serde_json::to_vec_pretty(self)?)?;
            file.sync_all()?;
            fs::rename(&tmp, path)?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(tmp);
        }
        result
    }
}

#[derive(Parser)]
#[command(
    name = "bdp remote",
    about = "Personal HTTP(S), pipe:, stdio: and uds: services. Use bdp remote NAME COMMAND to project one."
)]
struct Manage {
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    command: Command,
}
#[derive(Subcommand)]
enum Command {
    Add {
        name: String,
        url: String,
        #[arg(long)]
        default: bool,
        #[arg(long,value_parser=["bdp"])]
        protocol: Option<String>,
    },
    List,
    Show {
        name: String,
    },
    Rename {
        old: String,
        new: String,
    },
    Remove {
        name: String,
        #[arg(long)]
        force: bool,
    },
    Default {
        name: Option<String>,
        #[arg(long)]
        local: bool,
        #[arg(long, conflicts_with = "name")]
        clear: bool,
    },
}
pub fn management(words: &[String]) -> bool {
    words.first().is_some_and(|s| s == "remote")
        && words
            .get(1)
            .is_none_or(|v| VERBS.contains(&v.as_str()) || v.starts_with('-'))
}
pub fn manage(words: Vec<String>, mode: OutputMode) -> Result<()> {
    let cli = match Manage::try_parse_from(words) {
        Ok(c) => c,
        Err(e) if e.use_stderr() => return Err(Refusal(e.to_string()).into()),
        Err(e) => {
            e.print()?;
            return Ok(());
        }
    };
    let mode = if cli.json { OutputMode::Json } else { mode };
    if mode == OutputMode::Jsonl && !matches!(cli.command, Command::List) {
        return Err(Refusal("JSONL requires remote list".into()).into());
    }
    let location = path()?;
    let write = !matches!(
        cli.command,
        Command::List
            | Command::Show { .. }
            | Command::Default {
                name: None,
                clear: false,
                ..
            }
    );
    let _lock = if write {
        fs::create_dir_all(location.parent().unwrap())?;
        let f = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(location.with_extension("lock"))?;
        f.lock()?;
        Some(f)
    } else {
        None
    };
    let mut r = Registry::load()?;
    let entry = |name: &str| -> Result<Value> {
        Ok(
            json!({"name":name,"url":r.lookup(name)?,"protocol":"bdp","default":r.default.as_deref()==Some(name),
   "directories":r.directories.iter().filter(|(_,n)|n.as_str()==name).map(|(d,_)|d).collect::<Vec<_>>() }),
        )
    };
    let value = match cli.command {
        Command::List => Value::Array(
            r.endpoints
                .keys()
                .map(|n| entry(n))
                .collect::<Result<_>>()?,
        ),
        Command::Show { name } => entry(&name)?,
        Command::Add {
            name, url, default, ..
        } => {
            r.free(&name)?;
            let url = endpoint(&url)?;
            r.endpoints.insert(name.clone(), url.clone());
            if default {
                r.default = Some(name.clone())
            }
            json!({"name":name,"url":url,"default":default})
        }
        Command::Rename { old, new } => {
            r.free(&new)?;
            r.lookup(&old)?;
            let url = r.endpoints.remove(&old).unwrap();
            r.endpoints.insert(new.clone(), url);
            for label in r.directories.values_mut().chain(r.default.iter_mut()) {
                if *label == old {
                    *label = new.clone()
                }
            }
            json!(new)
        }
        Command::Remove { name, force } => {
            r.lookup(&name)?;
            if !force
                && r.default
                    .iter()
                    .chain(r.directories.values())
                    .any(|n| n == &name)
            {
                return Err(Refusal(
                    "remote in use as a default, clear it or specify --force".into(),
                )
                .into());
            }
            if r.default.as_ref() == Some(&name) {
                r.default = None
            }
            r.directories.retain(|_, v| v != &name);
            r.endpoints.remove(&name);
            json!(name)
        }
        Command::Default { name, local, clear } => {
            if let Some(n) = &name {
                r.lookup(n)?;
            }
            if local {
                let dir = std::env::current_dir()?;
                if let Some(n) = name {
                    r.directories.insert(dir, n);
                } else if clear && r.directories.remove(&dir).is_none() {
                    if let Some((root, _)) = r.nearest()? {
                        return Err(Refusal(format!(
                            "inherited default, clear it in {}",
                            root.display()
                        ))
                        .into());
                    }
                }
                r.nearest()?
                    .map_or(Value::Null, |(dir, n)| json!({"directory":dir,"name":n}))
            } else {
                if clear || name.is_some() {
                    r.default = name
                }
                json!(r.default)
            }
        }
    };
    if write {
        r.save(&location)?;
    }
    print_read(&value, mode)
}

fn reference<'a>(text: &'a str) -> Result<(Option<&'a str>, wire::WireResourceId)> {
    let (alias, path) = match text.strip_prefix("//") {
        Some(s) => {
            let (alias, id) = s
                .split_once('/')
                .ok_or_else(|| Refusal("expected //NAME/id".into()))?;
            if !name_ok(alias) {
                return Err(Refusal("invalid remote name".into()).into());
            }
            (Some(alias), id)
        }
        None => (None, text),
    };
    let (id, rev) = match path.split_once('@') {
        None => (path, None),
        Some((_, r)) if r.is_empty() || r.contains('@') => {
            return Err(Refusal("expected one nonempty revision".into()).into())
        }
        Some((id, "current" | "unpinned")) => (id, None),
        Some((id, r)) => (id, Some(r.to_owned())),
    };
    if id.split('/').any(|s| matches!(s, "" | "." | "..")) {
        return Err(Refusal("invalid resource ID".into()).into());
    }
    Ok((
        alias,
        wire::WireResourceId {
            scope: None,
            id: id.into(),
            rev,
        },
    ))
}

/// Expand only parameters declared as references. No JSON tree walk or
/// rewriting of arbitrary strings, and no rerouting of the enclosing Call.
pub fn qualify(member: &Value, arguments: &mut serde_json::Map<String, Value>) -> Result<()> {
    for d in member["body"]["signature"]["parameters"]
        .as_array()
        .into_iter()
        .flatten()
    {
        let Some(v) = d["name"].as_str().and_then(|key| arguments.get_mut(key)) else {
            continue;
        };
        let reference_kind = match d["type"]["kind"].as_str() {
            Some("ref") => Some("ResourceRef"),
            Some("array" | "set") if d["type"]["element"]["kind"] == "ref" => Some("[ResourceRef]"),
            _ => d.pointer("/metadata/lumen/type").and_then(Value::as_str),
        };
        let refs: &mut [Value] = match reference_kind {
            Some("ResourceRef") => std::slice::from_mut(v),
            Some("[ResourceRef]") => {
                if let Some(a) = v.as_array_mut() {
                    a
                } else {
                    continue;
                }
            }
            _ => continue,
        };
        for obj in refs {
            let Some(id) = obj["id"].as_str() else {
                continue;
            };
            if !id.starts_with("//") && !id.contains('@') {
                continue;
            }
            if obj.as_object().is_none_or(|o| o.len() != 1) {
                return Err(Refusal("conflicting resource reference components".into()).into());
            }
            let (alias, mut r) = reference(id)?;
            if let Some(alias) = alias {
                let registry = Registry::load()?;
                let url = registry.lookup(alias)?;
                if !url.starts_with("http://") && !url.starts_with("https://") {
                    return Err(Refusal(
                        "local transports cannot be embedded in a reference".into(),
                    )
                    .into());
                }
                r.scope = Some(url.into())
            }
            *obj = serde_json::to_value(r)?;
        }
    }
    Ok(())
}

/// Resolve a set of operands before contacting any endpoint. Stage complete
/// results until every read has succeeded. A pin miss is terminal.
pub async fn mixed(
    words: &[String],
    scope: &Option<String>,
    store: &Option<String>,
    named: Option<&str>,
    mode: OutputMode,
) -> Result<bool> {
    let args = match words {
        [show, rest @ ..] if show == "show" => rest,
        [surface, core, show, rest @ ..]
            if matches!(surface.as_str(), "reflected" | "asdesired")
                && core == "core"
                && show == "show" =>
        {
            rest
        }
        _ => return Ok(false),
    };
    if !args.iter().any(|x| x.starts_with("//")) {
        return Ok(false);
    }
    let mut mode = mode;
    let mut operands = vec![];
    let mut json_flag = false;
    let mut literal = false;
    for word in args {
        if !literal && word == "--" {
            literal = true;
            continue;
        }
        if !literal && word == "--json" {
            if json_flag || mode == OutputMode::Jsonl || mode == OutputMode::Raw {
                return Err(Refusal("duplicate or conflicting --json".into()).into());
            }
            json_flag = true;
            mode = OutputMode::Json;
            continue;
        }
        if !literal && word.starts_with('-') {
            return Err(Refusal("qualified show takes IDs and an output mode".into()).into());
        }
        operands.push(reference(word)?);
    }
    let registry = Registry::load()?;
    // A fully addressed read needs no implicit fallback. Explicit selectors
    // must still be validated, even when no operand uses their destination.
    let fallback = if store.is_none()
        && scope.is_none()
        && (named.is_some() || operands.iter().any(|(alias, _)| alias.is_none()))
    {
        registry.select(named)?
    } else {
        scope.clone()
    };
    let mut plan = Vec::new();
    for (alias, r) in operands {
        let dest = if let Some(n) = alias {
            Destination::resolve(&Some(registry.lookup(n)?.into()), &None)?
        } else {
            Destination::resolve(&fallback, store)?
        };
        if !dest.target.starts_with("remote:") {
            return Err(Refusal("mixed show requires a service".into()).into());
        }
        plan.push((dest, r, alias));
    }
    let mut backends = BTreeMap::new();
    let mut documents = vec![];
    let mut blocks = vec![];
    let plural = plan.len() > 1;
    for (dest, r, alias) in plan {
        let target = alias;
        if !backends.contains_key(&target) {
            let Backend::Remote(mut remote) = dest.open().await? else {
                unreachable!()
            };
            let members = remote
                .installed_members()
                .await
                .map_err(be)?
                .ok_or_else(|| Refusal("scope lacks installed operations".into()))?;
            if !members
                .as_array()
                .into_iter()
                .flatten()
                .any(|o| super::dispatch::core_show(o))
            {
                return Err(Refusal("selected scope does not project Core show".into()).into());
            }
            remote.set_output_format(if mode == OutputMode::Markdown {
                mode.format()
            } else {
                OutputMode::Json.format()
            });
            backends.insert(target, remote);
        }
        let remote = &backends[&target];
        if mode == OutputMode::Markdown {
            let label = alias.unwrap_or("selected scope");
            let bytes = remote
                .show_markdown(r, None)
                .await
                .map_err(be)
                .with_context(|| format!("show from {label}"))?;
            let text = String::from_utf8(bytes)?;
            blocks.push(if plural {
                format!("## {label}\n\n{text}")
            } else {
                text
            });
        } else {
            let v = remote
                .show_document(r.clone(), None)
                .await
                .map_err(be)
                .with_context(|| {
                    format!("show {} from {}", r.id, alias.unwrap_or("selected scope"))
                })?;
            if v["id"]["id"] != r.id || r.rev.is_some_and(|rev| v["id"]["rev"] != rev) {
                anyhow::bail!("response does not match requested resource or revision")
            }
            documents.push(v);
        }
    }
    if mode == OutputMode::Markdown {
        let pieces = blocks
            .iter()
            .map(|s| s.trim_end_matches('\n'))
            .collect::<Vec<_>>();
        print_text_read(bdp_protocol::client::TextRead::Markdown(
            pieces.join("\n\n") + "\n",
        ))?;
    } else if documents.len() == 1 && mode != OutputMode::Jsonl {
        print_read(&documents[0], mode)?
    } else {
        print_read(&Value::Array(documents), mode)?
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pinned_names_are_exact() {
        let (name, r) = reference("//west/issues/42@r1").unwrap();
        assert_eq!(name, Some("west"));
        assert_eq!(r.id, "issues/42");
        assert_eq!(r.rev.as_deref(), Some("r1"));
        for raw in ["doc", "doc@current", "doc@unpinned"] {
            assert_eq!(reference(raw).unwrap().1.rev, None)
        }
        for raw in [
            "//foo",
            "//east/",
            "///doc",
            "doc@",
            "doc@one@two",
            "//east/../foo",
        ] {
            assert!(reference(raw).is_err())
        }
    }
    #[test]
    fn plain_text_is_not_a_reference() {
        let decl = json!({"body":{"signature":{"parameters":[{"name":"title","type":{"kind":"scalar","of":"string"}},{"name":"links","type":{"kind":"array","element":{"kind":"ref"}}}]}}});
        let mut args = json!({"title":"//literal/doc@r7","links":[{"id":"doc@r1"}]});
        qualify(&decl, args.as_object_mut().unwrap()).unwrap();
        assert_eq!(
            args,
            json!({"title":"//literal/doc@r7","links":[{"id":"doc","rev":"r1"}]})
        )
    }
}
