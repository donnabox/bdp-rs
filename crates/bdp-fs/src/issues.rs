//! Core and Issue sync over a flat, user-editable Markdown directory.
use bdp_primitives::*;
use bdp_sync::{contract, resources};
use serde_json::{json, Value};
use serde_yaml::{Mapping, Value as Yaml};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, Write as _},
    path::{Path, PathBuf},
};
use uuid::Uuid;

const PREFIX: &str = "sys/packages/issue/sync/";
use bdp_sync::resources::FIELDS;
type Result<T> = std::result::Result<T, BdpError>;
fn backend(e: impl std::fmt::Display) -> BdpError {
    BdpError::Backend(e.to_string())
}
fn invalid() -> BdpError {
    BdpError::InvalidParameter {
        param: "arguments".into(),
        detail: "invalid Issue arguments".into(),
    }
}
fn unsupported() -> BdpError {
    BdpError::Upstream {
        status: 501,
        code: "capability-not-supported",
        title: "unsupported Markdown Issue input".into(),
        detail: None,
        extensions: RawJson("{}".into()),
    }
}
fn missing(id: &str) -> BdpError {
    BdpError::NotFound(ResourceId::head(Scope::This, Id(id.to_owned().into())))
}
fn safe(id: &str) -> bool {
    !id.starts_with('.') && !id.contains('/') && bdp_sync::coordinator::local_path(id)
}
fn validate(name: &str, a: &Value) -> Result<()> {
    if !contract::valid(name, a)
        || a.get("since")
            .is_some_and(|s| !contract::utc_second(s.as_str().unwrap()))
    {
        return Err(invalid());
    }
    let target = a["target"]["id"].as_str();
    if target.is_some_and(|s| !safe(s)) {
        return Err(invalid());
    }
    if let (Some(add), Some(remove)) = (
        a["addDependencies"].as_array(),
        a["removeDependencies"].as_array(),
    ) {
        if add.iter().any(|e| remove.contains(e)) {
            return Err(invalid());
        }
    }
    let mut count = 0;
    for k in ["dependencies", "addDependencies", "removeDependencies"] {
        for edge in a[k].as_array().into_iter().flatten() {
            let peer = edge["peer"]["id"].as_str().unwrap();
            if !safe(peer) || target == Some(peer) {
                return Err(invalid());
            }
            if !matches!(edge["kind"].as_str(), Some("Blocks" | "ParentChild")) {
                return Err(unsupported());
            }
            count += 1;
        }
    }
    if name == "updateIssue" && count == 0 && a.get("fields").is_none() {
        return Err(invalid());
    }
    if a.get("ifRevision").is_some() || count > 1 || (count > 0 && a.get("fields").is_some()) {
        return Err(unsupported());
    }
    Ok(())
}

// Stage on the same volume. A fresh name must never replace an editor's file.
fn publish(path: &Path, bytes: &[u8], replace: bool) -> io::Result<()> {
    let dir = path.parent().unwrap();
    let tmp = dir.join(format!(".{}.tmp", Uuid::new_v4()));
    let mut opts = File::options();
    opts.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts.open(&tmp)?;
    let result = (|| {
        if replace {
            file.set_permissions(fs::symlink_metadata(path)?.permissions())?;
        }
        file.write_all(bytes)?;
        file.sync_all()?;
        if replace {
            fs::rename(&tmp, path)?;
        } else {
            fs::hard_link(&tmp, path)?;
        }
        File::open(dir)?.sync_all()
    })();
    let _ = fs::remove_file(tmp);
    result
}
fn regular(path: &Path) -> io::Result<Vec<u8>> {
    if !fs::symlink_metadata(path)?.is_file() {
        return Err(io::Error::other("expected regular file"));
    }
    fs::read(path)
}
struct Issue {
    path: PathBuf,
    original: Vec<u8>,
    header: Mapping,
    fields: Value,
    // Only outgoing dependencies live on disk. The inverse is derived on read.
    outgoing: Vec<Value>,
    incoming: Vec<Value>,
    updated_at: String,
}
fn parts(text: &str) -> Option<(&str, &str)> {
    let mut lines = text.split_inclusive('\n');
    if lines.next()?.trim_end_matches(['\r', '\n']) != "---" {
        return None;
    }
    let start = text.find('\n')? + 1;
    let mut end = start;
    for line in lines {
        if line.trim_end_matches(['\r', '\n']) == "---" {
            return Some((&text[start..end], &text[end + line.len()..]));
        }
        end += line.len();
    }
    None
}
impl Issue {
    fn read(path: PathBuf) -> Result<(String, Self)> {
        if !fs::symlink_metadata(&path).map_err(backend)?.is_file() {
            return Err(backend("expected regular Markdown file"));
        }
        let mut file = File::open(&path).map_err(backend)?;
        let mut original = vec![];
        std::io::Read::read_to_end(&mut file, &mut original).map_err(backend)?;
        let modified = file
            .metadata()
            .and_then(|m| m.modified())
            .map_err(backend)?;
        let updated_at = time::OffsetDateTime::from(modified)
            .replace_nanosecond(0)
            .map_err(backend)?
            .format(&time::format_description::well_known::Rfc3339)
            .map_err(backend)?;
        if !contract::utc_second(&updated_at) {
            return Err(backend("invalid file timestamp"));
        }
        let bad = || backend(format!("invalid issue file {}", path.display()));
        let (yaml, body) =
            parts(std::str::from_utf8(&original).map_err(|_| bad())?).ok_or_else(bad)?;
        let Yaml::Mapping(mut header) = serde_yaml::from_str::<Yaml>(yaml).map_err(|_| bad())?
        else {
            return Err(bad());
        };
        let id = match header.remove("id") {
            Some(Yaml::String(id)) => id,
            None => path
                .file_stem()
                .and_then(|s| s.to_str())
                .ok_or_else(bad)?
                .to_owned(),
            _ => return Err(bad()),
        };
        if !safe(&id) || header.contains_key("description") {
            return Err(bad());
        }
        let null = match header.remove("bodyIsNull") {
            None => false,
            Some(Yaml::Bool(b)) => b,
            _ => return Err(bad()),
        };
        let mut fields = json!({"status":"open","blocked":false,"description":if null && body.is_empty(){Value::Null}else{json!(body)}});
        for &key in FIELDS {
            if let Some(v) = header.remove(key) {
                fields[key] = serde_json::to_value(v).map_err(|_| bad())?;
            }
        }
        let outgoing: Vec<Value> = match header.remove("dependencies") {
            None => vec![],
            Some(v) => serde_yaml::from_value(v).map_err(|_| bad())?,
        };
        let args = json!({"fields":fields,"dependencies":outgoing});
        if !contract::valid("createIssue", &args)
            || outgoing.iter().any(|e| {
                e["direction"] != "outgoing"
                    || !matches!(e["kind"].as_str(), Some("Blocks" | "ParentChild"))
                    || e["peer"]["id"] == id
            })
        {
            return Err(bad());
        }
        Ok((
            id,
            Self {
                path,
                original,
                header,
                fields,
                outgoing,
                incoming: vec![],
                updated_at,
            },
        ))
    }
    fn save(&self, id: &str) -> Result<()> {
        let mut meta = Mapping::new();
        meta.insert("id".into(), id.into());
        for &k in FIELDS {
            if k != "description" {
                if let Some(v) = self.fields.get(k) {
                    meta.insert(k.into(), serde_yaml::to_value(v).map_err(backend)?);
                }
            }
        }
        if self.fields["description"].is_null() {
            meta.insert("bodyIsNull".into(), true.into());
        }
        if !self.outgoing.is_empty() {
            meta.insert(
                "dependencies".into(),
                serde_yaml::to_value(&self.outgoing).map_err(backend)?,
            );
        }
        meta.extend(self.header.clone());
        let text = format!(
            "---\n{}---\n{}",
            serde_yaml::to_string(&meta).map_err(backend)?,
            self.fields["description"].as_str().unwrap_or("")
        );
        let existing = !self.original.is_empty();
        if existing && regular(&self.path).map_err(backend)? != self.original {
            return Err(backend("issue changed during edit"));
        }
        publish(&self.path, text.as_bytes(), existing).map_err(backend)
    }
}

type Inventory = BTreeMap<String, Issue>;
fn snapshot(rows: &Inventory, id: &str) -> Result<Value> {
    let row = rows.get(id).ok_or_else(|| missing(id))?;
    let deps: Vec<_> = row.outgoing.iter().chain(&row.incoming).collect();
    Ok(
        json!({"ref":{"id":id},"identifier":id,"fields":row.fields,"dependencies":deps,"updatedAt":row.updated_at}),
    )
}

/// One trusted, single-writer directory. Cooperating processes serialize
/// inventory changes. External editors cannot participate in revision guards.
pub struct MarkdownIssues {
    root: PathBuf,
    state: PathBuf,
    scope: String,
}
impl MarkdownIssues {
    pub fn open(root: PathBuf) -> Result<Self> {
        fs::create_dir_all(&root).map_err(backend)?;
        let root = root.canonicalize().map_err(backend)?;
        let state = root.join(".bdp-sync");
        match fs::create_dir(&state) {
            Ok(()) => (),
            Err(e)
                if e.kind() == io::ErrorKind::AlreadyExists
                    && fs::symlink_metadata(&state).map_err(backend)?.is_dir() =>
            {
                ()
            }
            Err(e) => return Err(backend(e)),
        }
        let file = state.join("scope");
        if !file.try_exists().map_err(backend)? {
            if let Err(e) = publish(&file, Uuid::new_v4().as_bytes(), false) {
                if e.kind() != io::ErrorKind::AlreadyExists {
                    return Err(backend(e));
                }
            }
        }
        let scope = Uuid::from_slice(&regular(&file).map_err(backend)?)
            .map_err(backend)?
            .urn()
            .to_string();
        Ok(Self { root, state, scope })
    }
    fn lock(&self) -> Result<File> {
        if !fs::symlink_metadata(&self.state).map_err(backend)?.is_dir() {
            return Err(backend("invalid sync directory"));
        }
        let file = File::open(&self.state).map_err(backend)?;
        file.lock().map_err(backend)?;
        Ok(file)
    }
    fn load(&self) -> Result<Inventory> {
        let mut rows = Inventory::new();
        for item in fs::read_dir(&self.root).map_err(backend)? {
            let path = item.map_err(backend)?.path();
            if path.extension().is_some_and(|s| s == "md")
                && !path.file_name().unwrap().to_string_lossy().starts_with('.')
            {
                let (id, row) = Issue::read(path)?;
                self.check_retired(&id)?;
                if rows.insert(id, row).is_some() {
                    return Err(backend("duplicate issue id"));
                }
            }
        }
        // Build the inverse index once per walk, even for filtered reads.
        let mut incoming = BTreeMap::<String, Vec<Value>>::new();
        for (source, row) in &rows {
            for edge in &row.outgoing {
                let target = edge["peer"]["id"].as_str().unwrap();
                let inverse = incoming.entry(target.to_owned()).or_default();
                if edge["kind"] == "ParentChild"
                    && inverse.iter().any(|e| e["kind"] == "ParentChild")
                {
                    return Err(backend("multiple parents"));
                }
                inverse
                    .push(json!({"kind":edge["kind"],"direction":"incoming","peer":{"id":source}}));
            }
        }
        for (id, edges) in incoming {
            rows.get_mut(&id)
                .ok_or_else(|| backend("dangling issue dependency"))?
                .incoming = edges;
        }
        Ok(rows)
    }
    fn retired(&self, id: &str) -> PathBuf {
        self.state.join(format!("retired-{id}"))
    }
    fn check_retired(&self, id: &str) -> Result<()> {
        if !safe(id) {
            return Err(invalid());
        }
        if self.retired(id).try_exists().map_err(backend)? {
            return Err(BdpError::Erased {
                id: ResourceId::head(Scope::This, Id(id.into())),
                at: Rev("retired".into()),
            });
        }
        Ok(())
    }
    fn insert(&self, rows: &Inventory, id: &str, fields: Value) -> Result<Value> {
        if !safe(id) || id.len() > 220 {
            return Err(invalid());
        }
        if rows.contains_key(id) || self.retired(id).try_exists().map_err(backend)? {
            return Err(BdpError::IdentityTaken(ResourceId::head(
                Scope::This,
                Id(id.into()),
            )));
        }
        let issue = Issue {
            path: self.root.join(format!("{id}.md")),
            original: vec![],
            header: Mapping::new(),
            fields,
            outgoing: vec![],
            incoming: vec![],
            updated_at: String::new(),
        };
        issue.save(id)?;
        snapshot(&self.load()?, id)
    }
    fn execute(&self, name: &str, a: &Value) -> Result<Value> {
        let _guard = self.lock()?;
        let mut rows = self.load()?;
        let id = a["target"]["id"].as_str().unwrap_or_default();
        if !id.is_empty() {
            self.check_retired(id)?;
        }
        match name {
            "fetchIssues" => rows
                .iter()
                .filter(|(_, row)| {
                    a["since"]
                        .as_str()
                        .is_none_or(|since| row.updated_at.as_str() >= since)
                })
                .map(|(k, _)| snapshot(&rows, k))
                .collect(),
            "fetchIssue" => snapshot(&rows, id),
            "createIssue" => {
                let id = Uuid::new_v4().to_string();
                if rows.contains_key(&id) {
                    return Err(backend("duplicate generated id"));
                }
                let mut fields = json!({"status":"open","blocked":false,"description":null});
                fields
                    .as_object_mut()
                    .unwrap()
                    .extend(a["fields"].as_object().unwrap().clone());
                self.insert(&rows, &id, fields)
            }
            "updateIssue" => {
                let row = rows.get_mut(id).ok_or_else(|| missing(id))?;
                if let Some(fields) = a["fields"].as_object() {
                    if fields.iter().any(|(k, v)| row.fields.get(k) != Some(v)) {
                        row.fields.as_object_mut().unwrap().extend(fields.clone());
                        row.save(id)?;
                    }
                } else {
                    let add = a["addDependencies"].get(0).is_some();
                    let edge = if add {
                        &a["addDependencies"][0]
                    } else {
                        &a["removeDependencies"][0]
                    };
                    let peer = edge["peer"]["id"].as_str().unwrap();
                    if !rows.contains_key(peer) {
                        return Err(missing(peer));
                    }
                    let (src, dst) = if edge["direction"] == "incoming" {
                        (peer, id)
                    } else {
                        (id, peer)
                    };
                    let outgoing =
                        json!({"direction":"outgoing","kind":edge["kind"],"peer":{"id":dst}});
                    if add
                        && edge["kind"] == "ParentChild"
                        && rows[dst]
                            .incoming
                            .iter()
                            .any(|e| e["kind"] == "ParentChild" && e["peer"]["id"] != src)
                    {
                        return Err(BdpError::PreconditionFailed {
                            id: ResourceId::head(Scope::This, Id(dst.to_owned().into())),
                            detail: "different parent".into(),
                        });
                    }
                    let row = rows.get_mut(src).unwrap();
                    if row.outgoing.contains(&outgoing) != add {
                        if add {
                            row.outgoing.push(outgoing)
                        } else {
                            row.outgoing.retain(|e| e != &outgoing)
                        }
                        row.save(src)?;
                    }
                }
                snapshot(&self.load()?, id)
            }
            _ => Err(unsupported()),
        }
    }
}

// Lowercase hex also works on case-insensitive volumes.
fn journal_key(key: &[u8; 32]) -> String {
    use std::fmt::Write;
    let mut name = String::with_capacity(64);
    for byte in key {
        write!(name, "{byte:02x}").unwrap();
    }
    name
}

impl BdpScope for MarkdownIssues {
    fn discovery_identity(&self) -> Option<String> {
        Some(self.scope.clone())
    }
    fn capabilities(&self) -> Vec<PrimitiveCapabilities> {
        resources::capabilities(false)
    }
    fn primary_resource_type(&self) -> Option<&'static str> {
        Some(resources::KIND)
    }
    fn types(&self) -> Vec<TypeDecl> {
        resources::types()
    }
    fn supports_core_write(&self) -> bool {
        true
    }
    fn scope_capabilities(&self) -> ScopeCapabilities {
        ScopeCapabilities {
            storage_classes: vec![StorageClass::Durable],
            revision_model: RevisionModel::Unversioned,
            id_model: IdModel::Permanent,
            aliases: None,
            body_form_spill: false,
        }
    }
    async fn get(&self, id: &ResourceId, sel: Option<&Selector>) -> Result<BdpResult<Resource>> {
        reject_unsupported_selector(SelectorSite::Get, sel, &self.capabilities())?;
        if id.rev.is_some() || id.scope != Scope::This {
            return Err(invalid());
        }
        let row = self.execute("fetchIssue", &json!({"target":{"id":id.id.0.as_ref()}}))?;
        Ok(BdpResult::ok(resources::resource(&row)))
    }
    async fn list(
        &self,
        f: &Filter,
        sel: Option<&Selector>,
        page: Page,
    ) -> Result<BdpResult<Vec<Resource>>> {
        resources::list(self.execute("fetchIssues", &json!({}))?, f, sel, page)
    }
    async fn create(
        &self,
        requested: Option<RequestedId>,
        body: CreateBody,
    ) -> Result<BdpResult<ResourceId>> {
        let (id, _) = self
            .core_write(None, false, false, &Guards::default(), |_| {
                Ok(Write::Create { requested, body })
            })
            .await?;
        Ok(BdpResult::ok(id))
    }
    async fn patch(
        &self,
        target: ResourceId,
        patch: JsonPatch,
        guards: Guards,
    ) -> Result<BdpResult<ResourceId>> {
        let (id, _) = self
            .core_write(Some(&target), false, false, &guards, |old| {
                resources::patched(old, target.clone(), patch, guards.clone())
            })
            .await?;
        Ok(BdpResult::ok(id))
    }
    async fn delete(&self, target: ResourceId, guards: Guards) -> Result<BdpResult<ResourceId>> {
        let (id, _) = self
            .core_write(Some(&target), false, false, &guards, |_| {
                Ok(Write::Delete {
                    target: target.clone(),
                    guards: guards.clone(),
                })
            })
            .await?;
        Ok(BdpResult::ok(id))
    }
    async fn core_write(
        &self,
        target: Option<&ResourceId>,
        preview: bool,
        allow_missing: bool,
        guards: &Guards,
        plan: impl FnOnce(Option<&Resource>) -> Result<Write> + Send,
    ) -> Result<(ResourceId, Option<Resource>)> {
        let _lock = self.lock()?;
        let mut rows = self.load()?;
        let mut old = None;
        if let Some(t) = target {
            self.check_retired(&t.id.0)?;
            if rows.contains_key(t.id.0.as_ref()) {
                let row = snapshot(&rows, &t.id.0)?;
                resources::guard(&row, guards)?;
                old = Some(resources::resource(&row));
            } else if !allow_missing {
                return Err(missing(&t.id.0));
            }
        }
        let write = plan(old.as_ref())?;
        if preview && !matches!(write, Write::Delete { .. }) {
            return Err(invalid());
        }
        let row = match write {
            Write::Create { requested, body } => {
                let id = match requested {
                    None => Uuid::new_v4().to_string(),
                    Some(RequestedId::Exact(id)) => id.0.to_string(),
                    _ => return Err(unsupported()),
                };
                self.insert(&rows, &id, resources::fields(body)?)?
            }
            Write::Put {
                target: t, body, ..
            } if target == Some(&t) => {
                let id = t.id.0.as_ref();
                let fields = resources::fields(body)?;
                if let Some(row) = rows.get_mut(id) {
                    if row.fields != fields {
                        row.fields = fields;
                        row.save(id)?;
                    }
                    snapshot(&self.load()?, id)?
                } else {
                    self.insert(&rows, id, fields)?
                }
            }
            Write::Delete { target: t, .. } if target == Some(&t) => {
                let id = t.id.0.as_ref();
                resources::deletable(&snapshot(&rows, id)?)?;
                if !preview {
                    let row = &rows[id];
                    if regular(&row.path).map_err(backend)? != row.original {
                        return Err(backend("issue changed during delete"));
                    }
                    fs::rename(&row.path, self.retired(id)).map_err(backend)?;
                    File::open(&self.root)
                        .and_then(|d| d.sync_all())
                        .map_err(backend)?;
                    File::open(&self.state)
                        .and_then(|d| d.sync_all())
                        .map_err(backend)?;
                }
                return Ok((t, None));
            }
            _ => return Err(unsupported()),
        };
        let rep = resources::resource(&row);
        Ok((rep.id.clone(), Some(rep)))
    }
    fn operations(&self) -> Vec<OperationDecl> {
        contract::operations(PREFIX, |name| {
            let mut limits = json!({"fields":FIELDS,"dependencyKinds":["Blocks","ParentChild"]});
            match name {
                "fetchIssues" => limits["since"] = json!(true),
                "createIssue" => {
                    limits["dependencyKinds"] = json!([]);
                    limits["maxDependencyEdits"] = json!(0);
                }
                "updateIssue" => {
                    limits["ifRevision"] = json!(false);
                    limits["mixedEdits"] = json!(false);
                    limits["maxDependencyEdits"] = json!(1);
                }
                _ => (),
            }
            limits
        })
    }
    fn reserve_externally(&self, operation: &str) -> bool {
        operation.starts_with(PREFIX) || resources::core_mutation(operation)
            || operation.starts_with("sys/packages/operation/") || operation.starts_with("sys/lambdas/")
    }
    async fn reserve_external(
        &self,
        key: &[u8; 32],
        fingerprint: &[u8; 32],
        op: &str,
        a: &Value,
    ) -> Result<CallReservation> {
        if !resources::core_mutation(op) && !op.starts_with("sys/packages/operation/") && !op.starts_with("sys/lambdas/") {
            validate(op.strip_prefix(PREFIX).ok_or_else(unsupported)?, a)?;
        }
        let _guard = self.lock()?;
        let path = self.state.join(journal_key(key));
        match regular(&path) {
            Ok(intent) => {
                if intent != fingerprint {
                    return Err(invalid());
                }
                let receipt = match regular(&path.with_extension("reply")) {
                    Ok(bytes) => Some(RawJson(bytes.into())),
                    Err(e) if e.kind() == io::ErrorKind::NotFound => None,
                    Err(e) => return Err(backend(e)),
                };
                Ok(CallReservation::Existing(receipt))
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                publish(&path, fingerprint, false).map_err(backend)?;
                Ok(CallReservation::Reserved)
            }
            Err(e) => Err(backend(e)),
        }
    }
    async fn finish_call(&self, key: &[u8; 32], record: RawJson) -> Result<()> {
        let _guard = self.lock()?;
        publish(
            &self.state.join(journal_key(key)).with_extension("reply"),
            &record.0,
            false,
        )
        .map_err(backend)
    }
    async fn call(&self, op: &ResourceId, request: Request) -> Result<BdpResult<CallReply>> {
        let name = op.id.0.strip_prefix(PREFIX).ok_or_else(unsupported)?;
        let a = Value::Object(named_arguments(&request.0 .0)?);
        validate(name, &a)?;
        let outcome = match self.execute(name, &a) {
            Ok(v) => Outcome::Ok(CallValue::Reply(Reply(RawJson(v.to_string().into())))),
            Err(e) => Outcome::Fault(e),
        };
        Ok(BdpResult::ok(CallReply::bare(outcome)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_front_matter_delimiters_are_consumed() {
        assert_eq!(
            parts("---\r\ntitle: test\r\n---\r\n\r\n---\n"),
            Some(("title: test\r\n", "\r\n---\n"))
        );
        assert_eq!(parts("---\ntitle: incomplete"), None);
        assert_eq!(parts("---\ntitle: text\n---"), Some(("title: text\n", "")));
    }

    #[test]
    fn reject_conflicting_or_unsupported_edits_before_writing() {
        let edge = json!({"peer":{"id":"b"},"kind":"Blocks","direction":"outgoing"});
        let target = json!({"id":"a"});
        assert!(matches!(
            validate(
                "updateIssue",
                &json!({"target":target,"addDependencies":[edge],"removeDependencies":[edge]})
            ),
            Err(BdpError::InvalidParameter { .. })
        ));
        assert!(matches!(
            validate(
                "updateIssue",
                &json!({"target":target,"ifRevision":"1","fields":{"blocked":false}})
            ),
            Err(BdpError::Upstream { status: 501, .. })
        ));
    }

    #[test]
    fn editor_file_round_trips_and_stale_buffer_is_refused() {
        let root = std::env::temp_dir().join(Uuid::new_v4().to_string());
        let store = MarkdownIssues::open(root.clone()).unwrap();
        let path = root.join("a.md");
        fs::write(
            &path,
            "---\ntitle: test\ncustom:\n  estimate: 5\n---\n  body\n",
        )
        .unwrap();
        let row = store
            .execute(
                "updateIssue",
                &json!({"target":{"id":"a"},"fields":{"blocked":true}}),
            )
            .unwrap();
        assert_eq!(row["fields"]["description"], "  body\n");
        let (_, prior) = Issue::read(path.clone()).unwrap();
        assert_eq!(prior.header["custom"]["estimate"], 5);
        fs::write(&path, "---\ntitle: changed\n---\n").unwrap();
        assert!(prior.save("a").is_err());
        assert_eq!(Issue::read(path).unwrap().1.fields["title"], "changed");
        fs::remove_dir_all(root).unwrap();
    }
}
