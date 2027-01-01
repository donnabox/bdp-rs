//! Opt-in anonymous JSON read slice. BDP f9dc15d2 Protocol §§4.1–4.3, 4.8.
//! Deliberately independent of legacy capability discovery and Call dispatch.
use serde_json::Value;
use url::Url;

pub mod binding;
pub mod call;
pub mod catalog;
pub mod changes;
pub mod create;
mod index;
pub use index::{Index, IndexMedia};
mod markdown;
mod front;
pub use front::markdown_parts;
mod metadata;
pub use metadata::Metadata;
mod named;
pub mod operator;
pub mod predicates;
pub mod request;
pub mod selector;
pub mod settlement;
pub mod transfer;
pub mod upload;

pub const VERSION: &str = "0.2.3-rc.8.1.3";
const PAGE: &str = "application/json;bdp=page";
const JSON: &str = "application/json";

pub enum Read {
    Import(upload::Upload),
    Backup(call::Catalog, transfer::Backup),
    Installed(Box<call::Plan>),
    Scope,
    Changes(changes::Checkpoint),
    Follow(changes::Checkpoint, changes::Sink),
    Export {
        data_only: Option<bool>,
        history: Option<bool>,
    },
    Types,
    Operations,
    Revisions(String),
    Show {
        id: String,
        revision: Option<String>,
    },
    List {
        predicates: Vec<(String, String)>,
        include_system: bool,
        limit: Option<u64>,
        page_size: Option<std::num::NonZeroU32>,
    },
    /// A continuation of an intrinsic List only. Other walks may have empty intermediate pages.
    ListPage(String),
}

fn id_path(id: &str) -> Result<String, String> {
    id.split('/')
        .map(|part| {
            if crate::route::rc8::name_segment(part) {
                Ok(crate::http::pct_encode(part))
            } else {
                Err("invalid ID segment".to_owned())
            }
        })
        .collect::<Result<Vec<_>, _>>()
        .map(|parts| parts.join("/"))
}

fn continuation(base: &Url, next: &str) -> Result<Url, String> {
    let url = Url::parse(next).map_err(|e| e.to_string())?;
    let prefix = format!("{}-/pages/", base.path());
    let token = url.path().strip_prefix(&prefix).unwrap_or("");
    if url.origin() != base.origin()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
        || token.is_empty()
        || token.contains('/')
        || next
            .split_once("://")
            .and_then(|(_, rest)| rest.split_once('/'))
            .is_none_or(|(host, path)| {
                host.contains('@') || path != &url[url::Position::BeforePath..][1..]
            })
    {
        return Err("invalid or off-mount continuation".into());
    }
    Ok(url)
}

#[derive(Clone)]
pub struct Answer {
    pub status: u16,
    pub bytes: Vec<u8>,
    /// Problem status in a marked terminal Reply. The HTTP status remains 200.
    pub terminal_fault: Option<u16>,
    links: Vec<String>,
}

async fn get(http: &reqwest::Client, url: Url, page: bool) -> Result<Answer, String> {
    let response = http
        .get(url)
        .header("BDP-Version", VERSION)
        .header("Accept", if page { PAGE } else { JSON })
        .send()
        .await
        .map_err(|e| e.to_string())?;
    checked(response, page).await
}

async fn checked(response: reqwest::Response, page: bool) -> Result<Answer, String> {
    let status = response.status().as_u16();
    let headers = response.headers();
    let versions = headers.get_all("BDP-Version").iter().collect::<Vec<_>>();
    // A refusal before selection need not name a selected version.
    if (status == 200 || !versions.is_empty()) && (versions.len() != 1 || versions[0] != VERSION) {
        return Err("missing, repeated or incompatible BDP-Version".into());
    }
    receive(response, page).await
}

async fn receive(response: reqwest::Response, page: bool) -> Result<Answer, String> {
    let status = response.status().as_u16();
    let headers = response.headers();
    if headers.get_all("content-type").iter().count() != 1 {
        return Err("missing or ambiguous media".into());
    }
    let media = headers
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    let mut parts = media.split(';').map(str::trim);
    if status == 200 && (parts.next() != Some(JSON) || parts.any(|x| x == "bdp=page") != page) {
        return Err("unexpected read media".into());
    }
    let links = headers
        .get_all("link")
        .iter()
        .map(|h| h.to_str().map(str::to_owned).map_err(|_| "invalid Link"))
        .collect::<Result<_, _>>()?;
    let bytes = response.bytes().await.map_err(|e| e.to_string())?.to_vec();
    if status != 200
        && (!(400..600).contains(&status)
            || media.split(';').next().map(str::trim) != Some("application/problem+json"))
    {
        return Err(format!("unexpected HTTP {status}"));
    }
    if status != 200 {
        if !crate::server::operation::unique_names(&bytes) {
            return Err("ambiguous Problem".into());
        }
        let problem: Value = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
        let code = problem["code"].as_str().ok_or("missing Problem code")?;
        if problem["status"] != status
            || !problem["title"].is_string()
            || problem["type"] != format!("tag:bdp.dev,2026:problem/{code}")
            || !matches!(
                problem["retry"].as_str(),
                Some("never" | "after-state-change" | "after-delay")
            )
        {
            return Err("invalid Problem".into());
        }
    }
    Ok(Answer {
        status,
        bytes,
        terminal_fault: None,
        links,
    })
}

impl Answer {
    fn json(&self) -> Result<Value, String> {
        serde_json::from_slice(&self.bytes).map_err(|e| e.to_string())
    }
}

pub async fn read(scope: &str, read: Read) -> Result<Answer, String> {
    read_as(scope, read, false).await
}

/// Select the bounded Markdown presentation of the local profile.
pub async fn read_markdown(scope: &str, read: Read) -> Result<Answer, String> {
    if !matches!(
        read,
        Read::Show { .. } | Read::List { .. } | Read::ListPage(_)
    ) {
        return Err("unsupported Markdown operation".into());
    }
    read_as(scope, read, true).await
}

fn endpoint(scope: &str) -> Result<(Url, reqwest::Client), String> {
    let base = Url::parse(scope).map_err(|e| e.to_string())?;
    if !matches!(base.scheme(), "http" | "https")
        || base.query().is_some()
        || base.fragment().is_some()
        || !base.username().is_empty()
        || base.password().is_some()
    {
        return Err("expected anonymous HTTP scope".into());
    }
    let base = if base.path().ends_with('/') {
        base
    } else {
        Url::parse(&format!("{base}/")).unwrap()
    };
    let http = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .no_proxy()
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .map_err(|e| e.to_string())?;
    Ok((base, http))
}

fn capabilities(caps: &Answer) -> Result<Value, String> {
    if !crate::server::operation::unique_names(&caps.bytes) {
        return Err("invalid or ambiguous capabilities".into());
    }
    let doc = caps.json()?;
    if !doc["scope"]["provenance"].is_boolean()
        || !doc["scope"]["storageClasses"].is_array()
        || !matches!(
            doc["scope"]["revisionModel"].as_str(),
            Some("versioned" | "unversioned")
        )
        || !matches!(
            doc["scope"]["idModel"].as_str(),
            Some("permanent" | "reusable")
        )
        || (doc["scope"]["revisionModel"] == "versioned"
            && (doc["scope"]["idModel"] != "permanent" || doc["scope"]["provenance"] != true))
        || !doc["intrinsics"]["types"].is_object()
        || !doc["intrinsics"]["operations"].is_object()
        || !doc["intrinsics"]["list"].is_object()
        || !doc["intrinsics"]["show"].is_object()
    {
        return Err("invalid RC8.1.1 capabilities".into());
    }
    Ok(doc)
}

fn scope_pair(root: &Answer, caps: &Answer) -> Result<Answer, String> {
    // CLI §7: both documents, after both checks. Keep the original
    // numeric tokens in metadata instead of serializing through f64.
    #[derive(serde::Serialize)]
    struct Discovery<'a> {
        service: &'a serde_json::value::RawValue,
        capabilities: &'a serde_json::value::RawValue,
    }
    let pair = Discovery {
        service: serde_json::from_slice(&root.bytes).map_err(|e| e.to_string())?,
        capabilities: serde_json::from_slice(&caps.bytes).map_err(|e| e.to_string())?,
    };
    Ok(Answer {
        status: 200,
        terminal_fault: None,
        links: vec![],
        bytes: serde_json::to_vec(&pair).map_err(|e| e.to_string())?,
    })
}

/// Only a positively identified legacy root permits legacy discovery.
/// An HTTP refusal is a final answer, never a reason to try another route.
#[derive(Clone)]
pub enum Discovery {
    InvalidMetadata(String),
    Legacy,
    Answer(Answer),
}

/// Intrinsic journal reads require a validated discovery pair only.
pub enum Journal {
    Legacy,
    Refused(Answer),
    Current(Box<JournalScope>),
}

pub struct JournalScope {
    fields: reqwest::header::HeaderMap,
    base: Url,
    http: reqwest::Client,
    caps: Value,
}

impl Journal {
    pub async fn open(scope: &str) -> Result<Self, String> {
        let mut pair = match discover(scope).await? {
            Discovery::Legacy => return Ok(Self::Legacy),
            Discovery::Answer(a) if a.status != 200 => return Ok(Self::Refused(a)),
            Discovery::InvalidMetadata(e) => return Err(e),
            Discovery::Answer(a) => a.json()?,
        };
        let (base, http) = endpoint(scope)?;
        Ok(Self::Current(Box::new(JournalScope {
            fields: Default::default(),
            base,
            http,
            caps: pair["capabilities"].take(),
        })))
    }
}

impl JournalScope {
    /// Explicit package journal reads must still use the dedicated GET.
    pub async fn require_package(&self, name: &str) -> Result<Option<Answer>, String> {
        operator::Operator::require_get(self.base.as_str(), name, &self.caps).await
    }

    pub fn caller(&mut self, values: &Metadata) -> Result<(), String> {
        self.fields = values.target(&self.caps)?;
        Ok(())
    }

    pub async fn revisions(
        self,
        id: String,
        limit: Option<std::num::NonZeroU64>,
        after: Option<String>,
    ) -> Result<Answer, String> {
        self.revisions_with_lines(id, limit, after, false).await
    }

    pub async fn revisions_with_lines(
        self,
        id: String,
        limit: Option<std::num::NonZeroU64>,
        after: Option<String>,
        lines: bool,
    ) -> Result<Answer, String> {
        if !self.caps["intrinsics"]["revisions"].is_object() || after.as_deref() == Some("") {
            return Err("invalid or unavailable Revisions request".into());
        }
        let mut url = self
            .base
            .join(&format!("{}/-/revisions", id_path(&id)?))
            .map_err(|e| e.to_string())?;
        let mut query = vec![];
        if let Some(n) = limit {
            query.push(format!("limit={n}"));
        }
        if let Some(cursor) = after {
            query.push(format!("after={}", crate::http::pct_encode(&cursor)));
        }
        if !query.is_empty() {
            url.set_query(Some(&query.join("&")));
        }
        history(
            &self.http,
            &self.base,
            url,
            &id,
            &self.caps,
            self.fields,
            lines,
        )
        .await
    }

    pub async fn changes(
        self,
        checkpoint: changes::Checkpoint,
        sink: Option<changes::Sink>,
    ) -> Result<Answer, String> {
        let read = match sink {
            Some(sink) => Read::Follow(checkpoint, sink),
            None => Read::Changes(checkpoint),
        };
        execute(
            self.base,
            self.http,
            self.caps,
            read,
            ReadMedia::Json,
            self.fields,
        )
        .await
    }
}

/// Ordinary connect, scope and inventory reads. Keep legacy detection out of exact-version reads.
pub async fn discover(scope: &str) -> Result<Discovery, String> {
    discover_with_index(scope, None).await
}

/// Read one inventory only after both discovery documents are verified.
pub async fn discover_with_index(
    scope: &str,
    index: Option<(Index, IndexMedia)>,
) -> Result<Discovery, String> {
    discover_with_metadata(scope, index, &Metadata::default()).await
}

/// Bind user metadata only after successful, unadorned discovery.
pub async fn discover_with_metadata(
    scope: &str,
    index: Option<(Index, IndexMedia)>,
    input: &Metadata,
) -> Result<Discovery, String> {
    discover_read(scope, index, input, false, None).await
}

/// Keep bootstrap inventory separate from the explicitly requested GET.
pub async fn package_index(
    scope: &str,
    index: (Index, IndexMedia),
    input: &Metadata,
) -> Result<Discovery, String> {
    discover_read(scope, Some(index), input, true, None).await
}

type RenderPair = fn(&str, &str) -> Vec<u8>;

/// Render the original two Markdown sources only after validating both
/// requested reads against the initial JSON discovery view.
pub async fn discover_markdown(
    scope: &str,
    input: &Metadata,
    render: RenderPair,
) -> Result<Discovery, String> {
    discover_read(scope, None, input, false, Some(render)).await
}

tokio::task_local! {
    static COMMAND_PAIR: (String, std::cell::Cell<Option<Discovery>>);
}

/// Bind provider flags using verified anonymous discovery. Hand off that pair
/// only to the first discovery in this command, never to another task or scope.
/// The caller cannot inject a pair or change the proof used for dispatch.
pub async fn with_command_discovery<F: std::future::Future>(
    scope: &str,
    command: impl FnOnce(Discovery) -> F,
) -> Result<F::Output, String> {
    let pair = discover(scope).await?;
    Ok(COMMAND_PAIR
        .scope(
            (scope.to_owned(), std::cell::Cell::new(Some(pair.clone()))),
            command(pair),
        )
        .await)
}

async fn discover_read(
    scope: &str,
    index: Option<(Index, IndexMedia)>,
    input: &Metadata,
    package: bool,
    render: Option<RenderPair>,
) -> Result<Discovery, String> {
    let (base, http) = endpoint(scope)?;
    let prior = COMMAND_PAIR.try_with(|(bound, slot)| {
        if bound != scope {
            return Err("scope changed during flag binding");
        }
        Ok(slot.take())
    });
    let pair = match prior {
        Ok(Err(e)) => return Err(e.into()),
        Ok(Ok(Some(pair))) => pair,
        _ => discovery_pair(&base, &http, Default::default(), None, None).await?,
    };
    let Discovery::Answer(ref bootstrap) = pair else {
        if !input.is_empty() {
            return Ok(Discovery::InvalidMetadata(
                "legacy discovery cannot carry request metadata".into(),
            ));
        }
        return Ok(pair);
    };
    if bootstrap.status != 200 || (index.is_none() && input.is_empty() && render.is_none()) {
        return Ok(pair);
    }
    let prior = bootstrap.json()?;
    let caps = &prior["capabilities"];
    let fields = match input.fields(caps) {
        Ok(fields) => fields,
        Err(e) => return Ok(Discovery::InvalidMetadata(e)),
    };
    if let Some((index, media)) = index {
        if package {
            let name = match index {
                Index::Types => "types",
                Index::Operations => "operations",
            };
            if let Some(refusal) = operator::Operator::require_get(scope, name, caps).await? {
                return Ok(Discovery::Answer(refusal));
            }
        }
        let answer = if fields.is_empty() {
            index.read(&http, &base, media, caps).await?
        } else {
            index.request(&http, &base, media, caps, fields).await?
        };
        return Ok(Discovery::Answer(answer));
    }
    discovery_pair(&base, &http, fields, Some((&prior, &bootstrap.bytes)), render).await
}

async fn discovery_pair(
    base: &Url,
    http: &reqwest::Client,
    fields: reqwest::header::HeaderMap,
    expected: Option<(&Value, &[u8])>,
    render: Option<RenderPair>,
) -> Result<Discovery, String> {
    use std::sync::OnceLock;
    static ROOT: OnceLock<jsonschema::Validator> = OnceLock::new();
    static CAPS: OnceLock<jsonschema::Validator> = OnceLock::new();

    let accept = if render.is_some() { "text/markdown" } else { JSON };
    let response = http
        .get(base.clone())
        .headers(fields.clone())
        .header("BDP-Version", VERSION)
        .header("Accept", accept)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let root_headers = response.headers().clone();
    let legacy = response.status() == 200 && !response.headers().contains_key("BDP-Version");
    let mut root = if render.is_some() {
        markdown::receive(response).await?
    } else if legacy {
        receive(response, false).await?
    } else {
        checked(response, false).await?
    };
    if root.status != 200 {
        return Ok(Discovery::Answer(root));
    }
    let mut sources = [String::new(), String::new()];
    if render.is_some() {
        sources[0] = markdown::discovery_source(&mut root, true)?;
    }
    if !crate::server::operation::unique_names(&root.bytes) {
        return Err("ambiguous service descriptor".into());
    }
    let service = root.json()?;
    if legacy {
        if expected.is_some() {
            return Err("scope lost its selected version".into());
        }
        let descriptor: crate::wire::WireServiceDescriptor =
            serde_json::from_slice(&root.bytes).map_err(|_| "unrecognized headerless service")?;
        if descriptor.version != crate::server::BDP_VERSION
            || descriptor.links.service_meta.as_deref()
                != Some(base.join("sys/capabilities").unwrap().as_str())
            || service.get("supportedVersions").is_some()
        {
            return Err("unverified legacy service".into());
        }
        return Ok(Discovery::Legacy);
    }
    if service["version"] != VERSION
        || !ROOT
            .get_or_init(|| create::compile("ServiceDescriptor"))
            .is_valid(&service)
    {
        return Err("incompatible service descriptor".into());
    }
    if let Some(versions) = service["supportedVersions"].as_array() {
        let mut seen = std::collections::HashSet::new();
        for entry in versions {
            if !seen.insert(entry["version"].as_str().ok_or("missing version")?) {
                return Err("duplicate supported version".into());
            }
        }
        if !seen.contains(VERSION) {
            return Err("selected version not advertised".into());
        }
    }
    if let Some((prior, _)) = expected {
        for key in ["scope", "authentication", "supportedVersions"] {
            if service.get(key) != prior["service"].get(key) {
                return Err("service identity or offers changed during discovery".into());
            }
        }
        metadata::reply(&prior["capabilities"], &root_headers)?;
    }
    let response = http
        .get(base.join("-/capabilities").unwrap())
        .headers(fields)
        .header("BDP-Version", VERSION)
        .header("Accept", accept)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let caps_headers = response.headers().clone();
    let mut caps = if render.is_some() {
        markdown::receive(response).await?
    } else {
        checked(response, false).await?
    };
    if caps.status != 200 {
        return Ok(Discovery::Answer(caps));
    }
    if render.is_some() {
        sources[1] = markdown::discovery_source(&mut caps, false)?;
    }
    let doc = capabilities(&caps)?;
    if !CAPS
        .get_or_init(|| create::compile("Capabilities"))
        .is_valid(&doc)
    {
        return Err("invalid direct capabilities".into());
    }
    metadata::validate(&doc, &caps.bytes)?;
    if let Some((prior, bytes)) = expected {
        for key in ["scope", "requestMetadata", "replyMetadata"] {
            if doc.get(key) != prior["capabilities"].get(key) {
                return Err("scope or declaration changed during discovery".into());
            }
        }
        metadata::check_defaults(bytes, &caps.bytes)?;
    }
    metadata::reply(&doc, &caps_headers)?;
    metadata::reply(&doc, &root_headers)?;
    if let Some(render) = render {
        root.bytes = render(&sources[0], &sources[1]);
        return Ok(Discovery::Answer(root));
    }
    Ok(Discovery::Answer(scope_pair(&root, &caps)?))
}

async fn read_as(scope: &str, read: Read, markdown: bool) -> Result<Answer, String> {
    let (base, http) = endpoint(scope)?;
    let root = get(&http, base.clone(), false).await?;
    if root.status != 200 {
        return Ok(root);
    }
    if !crate::server::operation::unique_names(&root.bytes) || root.json()?["version"] != VERSION {
        return Err("incompatible service descriptor".into());
    }
    let caps = get(&http, base.join("-/capabilities").unwrap(), false).await?;
    if caps.status != 200 {
        return Ok(caps);
    }
    let doc = capabilities(&caps)?;
    if matches!(read, Read::Scope) {
        return scope_pair(&root, &caps);
    }
    execute(
        base,
        http,
        doc,
        read,
        ReadMedia::whole(markdown),
        Default::default(),
    )
    .await
}

#[derive(Clone, Copy, PartialEq)]
enum ReadMedia {
    Json,
    Markdown,
    Page,
    Lines,
    HistoryLines,
}

impl ReadMedia {
    fn whole(markdown: bool) -> Self {
        if markdown { Self::Markdown } else { Self::Json }
    }
}

/// Scope verification reads are internal. No user values are sent, but
/// successful representations still have to satisfy reply declarations.
async fn proof_get(http: &reqwest::Client, url: Url, caps: &Value) -> Result<Answer, String> {
    target_get(http, url, caps, Default::default(), ReadMedia::Json).await
}

// User headers are specific to the selected resource. Never put them on
// the client used for discovery, lookup or installation verification.
async fn target_get(
    http: &reqwest::Client,
    url: Url,
    caps: &Value,
    fields: reqwest::header::HeaderMap,
    media: ReadMedia,
) -> Result<Answer, String> {
    let accept = match media {
        ReadMedia::Markdown => "text/markdown",
        ReadMedia::Page => PAGE,
        ReadMedia::Json => JSON,
        ReadMedia::Lines | ReadMedia::HistoryLines => "application/jsonl",
    };
    let response = http
        .get(url)
        .headers(fields)
        .header("BDP-Version", VERSION)
        .header("Accept", accept)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if response.status() == 200 {
        metadata::reply(caps, response.headers())?;
    }
    match media {
        ReadMedia::Markdown => markdown::receive(response).await,
        ReadMedia::Lines | ReadMedia::HistoryLines if response.status() == 200 => {
            finite_headers(&response)?;
            let mut links = Vec::new();
            for field in response.headers().get_all("link") {
                let value = field.to_str().map_err(|_| "invalid Link")?;
                if media == ReadMedia::HistoryLines {
                    links.push(value.to_owned());
                } else if !transfer::final_links(value) {
                    return Err("unexpected JSONL List continuation".into());
                }
            }
            Ok(Answer {
                status: 200,
                bytes: response.bytes().await.map_err(|e| e.to_string())?.to_vec(),
                terminal_fault: None,
                links,
            })
        }
        _ => checked(response, media == ReadMedia::Page).await,
    }
}

async fn execute(
    base: Url,
    http: reqwest::Client,
    doc: Value,
    read: Read,
    media: ReadMedia,
    fields: reqwest::header::HeaderMap,
) -> Result<Answer, String> {
    let (url, page) = match &read {
        Read::Backup(catalog, plan) => return plan.send(catalog, &http, &base, &doc, fields).await,
        Read::Import(upload) => return upload.send(&http, &base, &doc, fields).await,
        Read::Installed(plan) => return plan.send(&http, &base, &doc).await,
        Read::Export {
            history,
            data_only,
        } => {
            if !doc["intrinsics"]["export"]["history"].is_boolean() || *history == Some(true) {
                return Err("current export only".into());
            }
            return transfer::export(&http, &base, history.is_some(), *data_only, &doc, fields)
                .await;
        }
        Read::Follow(checkpoint, sink) => {
            if doc["intrinsics"]["changes"]["sse"] != true {
                return Err("SSE Changes unavailable".into());
            }
            return changes::follow(&base, checkpoint, &doc, fields, *sink).await;
        }
        Read::Changes(checkpoint) => {
            if !doc["intrinsics"]["changes"]["sse"].is_boolean() {
                return Err("Changes unavailable".into());
            }
            return changes::catch_up(&http, &base, checkpoint, &doc, fields).await;
        }
        Read::Scope => return Err("scope already resolved".into()),
        Read::Revisions(id) => {
            if !doc["intrinsics"]["revisions"].is_object() {
                return Err("history unavailable".into());
            }
            (
                base.join(&format!("{}/-/revisions", id_path(id)?)).unwrap(),
                false,
            )
        }
        Read::Types => (base.join("-/types").unwrap(), false),
        Read::Operations => (base.join("-/operations").unwrap(), false),
        Read::Show { id, revision } => {
            let mut url = base.join(&id_path(id)?).map_err(|e| e.to_string())?;
            if let Some(pin) = revision {
                url.set_query(Some(&format!("revision={}", crate::http::pct_encode(pin))));
            }
            (url, false)
        }
        Read::List {
            predicates,
            include_system,
            limit,
            page_size,
        } => {
            if let Some(max) = doc["intrinsics"]["list"]["maxResultSize"].as_u64() {
                if limit.is_some_and(|n| n > max) {
                    return Err("List exceeds maxResultSize".into());
                }
            }
            let mut u = base.join("-/list").unwrap();
            if *include_system {
                u.query_pairs_mut().append_pair("includeSystem", "true");
            }
            if let Some(n) = limit {
                u.query_pairs_mut().append_pair("limit", &n.to_string());
            }
            if let Some(n) = page_size {
                u.query_pairs_mut()
                    .append_pair("bdp-page-size", &n.to_string());
            }
            if !predicates.is_empty() {
                let mut parts: Vec<_> = u.query().map(str::to_owned).into_iter().collect();
                for (k, v) in predicates {
                    if !matches!(k.as_str(), "type" | "orderById" | "afterId") && !k.starts_with("body.") {
                        return Err("invalid intrinsic predicate".into());
                    }
                    parts.push(format!(
                        "{}={}",
                        crate::http::pct_encode(k),
                        crate::http::pct_encode(v)
                    ));
                }
                u.set_query(Some(&parts.join("&")));
            }
            (u, page_size.is_some())
        }
        Read::ListPage(next) => (continuation(&base, next)?, true),
    };
    if let Read::Revisions(id) = &read {
        return history(&http, &base, url, id, &doc, fields, false).await;
    }
    let media = if page && media == ReadMedia::Json {
        ReadMedia::Page
    } else {
        media
    };
    let markdown = media == ReadMedia::Markdown;
    let page = media == ReadMedia::Page
        || (markdown && matches!(read, Read::List { .. } | Read::ListPage(_)));
    let answer = target_get(&http, url, &doc, fields, media).await?;
    if answer.status == 200 {
        let value = if markdown {
            markdown::value(&answer.bytes, !page)?
        } else if media == ReadMedia::Lines {
            let mut rows = Vec::new();
            for line in answer.bytes.split_inclusive(|b| *b == b'\n') {
                if !line.ends_with(b"\n") || !crate::server::operation::unique_names(line) {
                    return Err("incomplete or ambiguous List row".into());
                }
                rows.push(serde_json::from_slice(line).map_err(|e| e.to_string())?);
            }
            Value::Array(rows)
        } else {
            if !crate::server::operation::unique_names(&answer.bytes) {
                return Err("ambiguous resource response".into());
            }
            answer.json()?
        };
        let versioned = doc["scope"]["revisionModel"] == "versioned";
        let valid = |v: &Value| whole(&base, &doc, v) && settlement::read_shape(v, versioned);
        if let Read::Show { id, revision } = read {
            if !valid(&value)
                || value["id"]["id"] != id
                || revision
                    .as_ref()
                    .is_some_and(|pin| value["id"]["rev"] != pin.as_str())
                || (revision.is_none() && value["retired"] == true)
            {
                return Err("wrong Show resource".into());
            }
        } else {
            let rows = if page {
                index::page_rows(&value, &base, &doc)?.0
            } else {
                value
                    .as_array()
                    .ok_or("expected a resource array")?
                    .as_slice()
            };
            let hide_system = matches!(
                read,
                Read::List {
                    include_system: false,
                    ..
                }
            );
            let mut ids = std::collections::BTreeSet::new();
            if !rows.iter().all(|v| {
                valid(v)
                    && v["retired"] != true
                    && v["id"]["id"].as_str().is_some_and(|id| {
                        (!hide_system || !id.starts_with("sys/")) && ids.insert(id)
                    })
            }) {
                return Err("invalid resource in read result".into());
            }
            let count = rows.len() as u64;
            let more = page && value.get("next").is_some();
            if matches!(read, Read::List { .. } | Read::ListPage(_)) && more && count == 0 {
                return Err("empty List page has a successor".into());
            }
            // The opaque continuation does not reveal the original request
            // bounds. Only enforce bounds actually known on this request.
            if let Read::List {
                limit, page_size, ..
            } = read
            {
                if limit.is_some_and(|n| n > 0 && (count > n || (count == n && more))) {
                    return Err("List exceeded logical limit".into());
                }
                if page_size.is_some_and(|n| count > u64::from(n.get())) {
                    return Err("List exceeded requested page size".into());
                }
            }
        }
    }
    // Return original bytes, including integers wider than a machine word.
    Ok(answer)
}

fn whole(base: &Url, doc: &Value, v: &Value) -> bool {
    local_identity(base, &v["id"])
        && v["id"]["id"].as_str().is_some_and(|s| id_path(s).is_ok())
        && v["type"].is_string()
        && match (doc["scope"]["revisionModel"].as_str(), v["id"].get("rev")) {
            (Some("versioned"), Some(pin)) => pin.as_str().is_some_and(|v| !v.is_empty()),
            (Some("versioned"), None) => v["storageClass"] == "intrinsic",
            (_, pin) => pin.is_none(),
        }
        && v.get("body")
            .is_some_and(|body| body.is_null() == (v["retired"] == true))
}

fn local_identity(base: &Url, id: &Value) -> bool {
    let scope = &id["scope"];
    scope.is_null() || scope.as_str() == Some(base.as_str())
}

// Check the raw path before URL resolution can erase traversal segments.
// Only the resource ID may vary in spelling. The route parser decodes each
// segment once, retaining literal plus and rejecting encoded separators.
fn history_path(base: &Url, id: &str, reference: &str) -> bool {
    if reference.starts_with('?') {
        return true;
    }
    let path = reference.split('?').next().unwrap_or_default();
    let path = path
        .strip_prefix(&base[..url::Position::BeforePath])
        .unwrap_or(path);
    let mount = base.path().strip_suffix('/').unwrap_or(base.path());
    matches!(
        path.strip_prefix(mount).and_then(|tail| crate::route::rc8::target(tail).ok()),
        Some(crate::route::rc8::Target::Revisions(resource)) if resource == id
    )
}

#[test]
fn history_path_respects_id_boundaries() {
    let base = Url::parse("http://localhost/v-bdp/").unwrap();
    for segment in ["a+b", "a%2Bb", "%61%2bb"] {
        let link = format!("{base}{segment}/-/revisions?after=opaque");
        assert!(history_path(&base, "a+b", &link));
        assert!(!history_path(&base, "a b", &link));
        assert!(!history_path(&base, "a%2Bb", &link));
    }
    for path in [
        "/v-bdp/a%2Fb/-/revisions",
        "/v-bdp/x/../a/b/-/revisions",
        "/v-bdp/%2e/a/b/-/revisions",
        "/%76-bdp/a/b/-/revisions",
        "/v-bdp/a/b/%2D/revisions",
        "/v-bdp/a/b/-/%72evisions",
    ] {
        assert!(!history_path(&base, "a/b", path));
    }
}

// Finish one retained walk before exposing any prefix. Restrict links to
// this exact resource path, mount and origin. Never restart from a lost cut.
async fn history(
    http: &reqwest::Client,
    base: &Url,
    first: Url,
    id: &str,
    caps: &Value,
    fields: reqwest::header::HeaderMap,
    lines: bool,
) -> Result<Answer, String> {
    use serde_json::value::RawValue;
    let mut original = Vec::new();
    let media = if lines {
        ReadMedia::HistoryLines
    } else {
        ReadMedia::Json
    };
    let limit = first
        .query_pairs()
        .find(|(key, _)| key == "limit")
        .map(|(_, value)| value.into_owned());
    let mut url = first.clone();
    // An equivalent path spelling must not disguise a repeated cursor.
    let mut positions = std::collections::HashSet::new();
    if let Some((_, after)) = first.query_pairs().find(|(key, _)| key == "after") {
        positions.insert(after.into_owned());
    }
    let mut pins = std::collections::HashSet::new();
    let mut rows = Vec::<Box<RawValue>>::new();
    loop {
        let answer = target_get(http, url.clone(), caps, fields.clone(), media).await?;
        if answer.status != 200 {
            return Ok(answer);
        }
        let part: Vec<Box<RawValue>> = if lines {
            let mut window = Vec::new();
            for line in answer.bytes.split_inclusive(|b| *b == b'\n') {
                if !line.ends_with(b"\n") || !crate::server::operation::unique_names(line) {
                    return Err("incomplete or ambiguous revision row".into());
                }
                window.push(serde_json::from_slice(line).map_err(|e| e.to_string())?);
            }
            original.extend_from_slice(&answer.bytes);
            window
        } else {
            if !crate::server::operation::unique_names(&answer.bytes) {
                return Err("ambiguous revision window".into());
            }
            serde_json::from_slice(&answer.bytes).map_err(|e| e.to_string())?
        };
        if limit
            .as_ref()
            .is_some_and(|s| part.len() as u64 > s.parse::<u64>().unwrap_or(0))
        {
            return Err("invalid revision window".into());
        }
        if part.is_empty() {
            return Err("empty revision window".into());
        }
        for raw in part {
            let value: Value = serde_json::from_str(raw.get()).map_err(|e| e.to_string())?;
            let rev = value["id"]["rev"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or("missing revision")?;
            if !local_identity(base, &value["id"])
                || value["id"]["id"] != id
                || !pins.insert(rev.to_owned())
                || !value["type"].is_string()
                || value
                    .get("body")
                    .is_none_or(|v| v.is_null() != (value["retired"] == true))
            {
                return Err("invalid revision".into());
            }
            if !lines {
                rows.push(raw);
            }
        }
        let mut next = None;
        for link in answer.links {
            let Some(reference) = transfer::next_link(&link)? else {
                continue;
            };
            if !history_path(base, id, reference) {
                return Err("misdirected history link".into());
            }
            let dest = url.join(reference).map_err(|e| e.to_string())?;
            if dest.origin() != first.origin()
                || dest.fragment().is_some()
                || !dest.username().is_empty()
                || dest.password().is_some()
                || !(reference == dest.as_str()
                    || reference == &dest[url::Position::BeforePath..]
                    || reference == &dest[url::Position::AfterPath..])
            {
                return Err("misdirected history link".into());
            }
            let q = crate::route::rc8::scalar_query(
                dest.query().unwrap_or(""),
                &["after", "limit"],
                &crate::route::rc8::Target::Revisions(id.to_string()),
            )
            .map_err(|_| "invalid history query")?;
            let after = q
                .get("after")
                .filter(|s| !s.is_empty())
                .ok_or("invalid history position")?;
            if !positions.insert(after.clone()) {
                return Err("cyclic history link".into());
            }
            if limit.as_ref().is_some_and(|n| q.get("limit") != Some(n))
                || q.get("limit")
                    .is_some_and(|n| n.parse::<u64>().unwrap_or(0) == 0)
                || next.replace(dest).is_some()
            {
                return Err("invalid history position".into());
            }
        }
        match next {
            Some(dest) => url = dest,
            None => break,
        }
    }
    Ok(Answer {
        status: 200,
        bytes: if lines {
            original
        } else {
            serde_json::to_vec(&rows).map_err(|e| e.to_string())?
        },
        terminal_fault: None,
        links: Vec::new(),
    })
}

fn finite_headers(response: &reqwest::Response) -> Result<(), String> {
    let one = |key: &str| {
        let mut values = response.headers().get_all(key).iter();
        let value = values.next()?.to_str().ok()?;
        values.next().is_none().then_some(value.to_owned())
    };
    if one("bdp-version").as_deref() != Some(VERSION)
        || !one("content-type").is_some_and(|v| {
            v.split(';')
                .next()
                .unwrap()
                .trim()
                .eq_ignore_ascii_case("application/jsonl")
        })
    {
        return Err("wrong JSONL response".into());
    }
    if response.version() == reqwest::Version::HTTP_11
        || response.version() == reqwest::Version::HTTP_10
    {
        let length = one("content-length")
            .and_then(|s| s.parse::<u64>().ok())
            .is_some();
        let chunked = one("transfer-encoding").is_some_and(|s| s.eq_ignore_ascii_case("chunked"));
        if length == chunked {
            return Err("ambiguous or missing JSONL framing".into());
        }
    }
    Ok(())
}
