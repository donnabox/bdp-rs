//! CLI §3. A missing sibling or hidden Package cannot establish absence.
use super::{Operator, inline::anchored::CORE, resolve::Points, unique_names};
use crate::rc811::{
    Answer, Discovery, PAGE, ReadMedia, VERSION, checked, continuation, create, discover, endpoint,
    metadata, transfer, whole,
};
use serde_json::Value;
use std::{collections::HashSet, sync::OnceLock};
use url::Url;

/// Selection never dispatches. The caller must still check the requested
/// options, offers and authority, including when using an intrinsic.
pub enum Selection {
    Legacy,
    Refused(Answer),
    Absent,
    Installed(Box<Operator>),
}

#[derive(Default)]
struct Inventory {
    ids: HashSet<String>,
    next: HashSet<Url>,
    candidate: Option<Value>,
    rows: Vec<Value>,
}

#[derive(Clone, Copy)]
enum Lookup<'a> {
    All,
    Member(&'a str),
    Address(&'a str),
}

impl Inventory {
    fn page(
        &mut self,
        base: &Url,
        caps: &Value,
        lookup: Lookup<'_>,
        data: &[u8],
    ) -> Result<Option<Url>, String> {
        static SCHEMA: OnceLock<jsonschema::Validator> = OnceLock::new();
        if !unique_names(data) {
            return Err("ambiguous Operations page".into());
        }
        let page: Value = serde_json::from_slice(data).map_err(|e| e.to_string())?;
        let items = page["items"].as_array().ok_or("missing Operations items")?;
        if page
            .as_object()
            .is_none_or(|v| v.keys().any(|k| k != "items" && k != "next"))
            || caps["pages"]["maxPageSize"]
                .as_u64()
                .is_some_and(|max| items.len() as u64 > max)
        {
            return Err("invalid Operations page".into());
        }
        for row in items {
            if !whole(base, caps, row)
                || row["type"] != "Operation"
                || row["retired"] == true
                || !SCHEMA
                    .get_or_init(|| create::compile("rep__model.Operation"))
                    .is_valid(row)
                // Published commands isolate repeated IDs across the complete cut.
                // A Core proof must still reject any duplicated identity here.
                || !matches!(lookup, Lookup::All) && !self.ids.insert(
                    row["id"]["id"]
                        .as_str()
                        .ok_or("missing operation ID")?
                        .to_owned(),
                )
            {
                return Err("invalid or duplicate Operation".into());
            }
            let body = &row["body"];
            let matches = match lookup {
                Lookup::All => false,
                Lookup::Member(name) => body["memberName"] == name,
                Lookup::Address(address) => row["id"]["id"] == address,
            };
            if body["packageAuthority"] == CORE && matches {
                if self.candidate.is_some() {
                    return Err("ambiguous Core member".into());
                }
                self.candidate = Some(row.clone());
            }
            self.rows.push(row.clone());
        }
        let Some(next) = page.get("next") else {
            return Ok(None);
        };
        let url = continuation(base, next.as_str().ok_or("invalid Operations successor")?)?;
        if !self.next.insert(url.clone()) {
            return Err("repeated Operations successor".into());
        }
        Ok(Some(url))
    }
}

impl Operator {
    /// Count one exact Core member in the caller-visible Operations index
    /// before using the stricter complete-installation verifier. Never probe
    /// a guessed point or route a verification error to an intrinsic.
    pub async fn select(scope: &str, name: &str) -> Result<Selection, String> {
        let pair = match discover(scope).await? {
            Discovery::Legacy => return Ok(Selection::Legacy),
            Discovery::InvalidMetadata(e) => return Err(e),
            Discovery::Answer(a) if a.status != 200 => return Ok(Selection::Refused(a)),
            Discovery::Answer(a) => a.json()?,
        };
        Self::visible(
            scope,
            Lookup::Member(name),
            &pair["capabilities"],
            Points::Now,
            false,
        )
        .await
    }

    // Specialized GETs have no Call plan to finish verification later.
    // Require the exact anchored package surface and check all points now.
    pub(in crate::rc811) async fn require_get(
        scope: &str,
        name: &str,
        caps: &Value,
    ) -> Result<Option<Answer>, String> {
        if !matches!(name, "types" | "operations" | "revisions" | "changes")
            || !caps["intrinsics"][name].is_object()
        {
            return Err("specialized GET unavailable".into());
        }
        match Self::visible(scope, Lookup::Member(name), caps, Points::Now, true).await? {
            Selection::Installed(_) => Ok(None),
            Selection::Refused(answer) => Ok(Some(answer)),
            _ => Err("no visible Core member".into()),
        }
    }

    async fn visible(
        scope: &str,
        lookup: Lookup<'_>,
        caps: &Value,
        points: Points,
        package: bool,
    ) -> Result<Selection, String> {
        let (base, http) = endpoint(scope)?;
        let inventory = match operations(&base, &http, caps, lookup).await? {
            Ok(rows) => rows,
            Err(stop) => return Ok(Selection::Refused(stop)),
        };
        Self::verified(&base, &http, caps, points, package, inventory).await
    }

    async fn verified(
        base: &Url,
        http: &reqwest::Client,
        caps: &Value,
        points: Points,
        package: bool,
        inventory: Inventory,
    ) -> Result<Selection, String> {
        let Some(row) = inventory.candidate else {
            return Ok(Selection::Absent);
        };
        let name = row["body"]["memberName"]
            .as_str()
            .ok_or("missing member name")?;
        let durable_path = package && super::durable(&row);
        if package {
            for operation in &inventory.rows {
                check_path(operation, name, operation == &row)?;
            }
        }
        use crate::rc811::{Index, IndexMedia};
        let reply = Index::Types
            .read(http, base, IndexMedia::Json, caps)
            .await?;
        if reply.status != 200 {
            return Ok(Selection::Refused(reply));
        }
        let types = super::resolve::rows(reply)?;
        let result = Self::complete(
            http,
            base,
            caps,
            types,
            inventory.rows,
            points,
            durable_path.then_some(name),
        )
        .await?;
        match &result {
            Selection::Refused(_) => (),
            Selection::Installed(bound)
                if bound.points.get(&bound.address(name)?) == Some(&row) =>
            {
                ()
            }
            _ => return Err("Core binding changed during discovery".into()),
        }
        Ok(result)
    }
}

/// One verified discovery pair per command. No client connection or
/// installation state survives into the next invocation.
pub enum Route<T = Selected> {
    Legacy,
    Refused(Answer),
    Current(Box<T>),
}

pub struct Selected {
    filter: Option<Value>,
    predicates: Vec<(String, String)>,
    sort: Option<Value>,
    fields: reqwest::header::HeaderMap,
    post: metadata::Post,
    base: Url,
    caps: Value,
    name: String,
    installed: Option<Box<Operator>>,
}

// Authored names are not command placements. Repeat the collision
// check on the final index, including rows outside the trusted family.
pub(super) fn check_path(row: &Value, name: &str, intended: bool) -> Result<(), String> {
    let words = serde_json::json!(["core", name]);
    let mut found = false;
    if let Some(paths) = row["metadata"].get("bdp.cli.paths") {
        for path in paths.as_array().ok_or("invalid command placements")? {
            if path["words"] == words {
                if !intended || found || path["outside"] != false {
                    return Err("ambiguous Core command placement".into());
                }
                found = true;
            }
        }
    }
    // A missing path is only a candidate. The complete verifier must
    // independently establish the unique visible Core Package, its exact
    // unrenamed member, metadata and local pins before this route is usable.
    if intended
        && super::durable(row)
        && row["metadata"].get("bdp.cli.paths").is_none()
        && matches!(name, "show" | "list")
        && row["body"]["packageAuthority"] == CORE
        && row["body"]["memberName"] == name
    {
        return Ok(());
    }
    if intended && !found {
        return Err("missing Core command placement".into());
    }
    Ok(())
}

/// An addressed Call can only execute the original literal operand.
pub struct Addressed {
    post: metadata::Post,
    base: Url,
    caps: Value,
    address: String,
    target: Target,
}

enum Target {
    Core(Box<Operator>),
    Domain(Reflection),
}
impl Addressed {
    pub fn writes(&self) -> bool {
        match &self.target {
            Target::Core(_) => matches!(
                self.member(),
                Ok(crate::rc811::binding::Member::Create
                    | crate::rc811::binding::Member::Update
                    | crate::rc811::binding::Member::Delete)
            ),
            Target::Domain(d) => d
                .operation(&self.address)
                .is_ok_and(|r| r["body"]["safe"] == false),
        }
    }

    fn core(&self) -> Result<&Operator, String> {
        match &self.target {
            Target::Core(map) => Ok(map),
            _ => Err("not a Core member".into()),
        }
    }
    fn member(&self) -> Result<crate::rc811::binding::Member, String> {
        self.core()?.ordinary(&self.address)
    }
    /// Decide from the resolved member identity, never the literal path spelling.
    pub fn is_list(&self) -> bool {
        matches!(self.member(), Ok(crate::rc811::binding::Member::List))
    }

    /// Classify local List argument errors before the final binding walk.
    /// The plan independently enforces these checks again before sending.
    pub fn check_order_and_filter(&self, args: &Value) -> Result<(), String> {
        let member = self.member()?;
        if member != crate::rc811::binding::Member::List {
            return Err("expected a List target".into());
        }
        member
            .arguments(self.base.as_str(), args)
            .map_err(|_| "invalid List arguments")?;
        super::verify::check_order_and_filter(
            &self.core()?.points[&self.address]["body"]["limits"],
            args,
        )
    }

    pub fn is_show(&self) -> bool {
        matches!(self.member(), Ok(crate::rc811::binding::Member::Show))
    }

    pub fn caller(
        &mut self,
        values: &crate::rc811::Metadata,
        principal: Option<&str>,
    ) -> Result<(), String> {
        self.post = values.post(&self.caps, principal)?;
        Ok(())
    }

    pub async fn call(self, raw: &str, format: &str) -> Result<Answer, String> {
        let map = match self.target {
            Target::Core(map) => map,
            Target::Domain(service) => {
                if format != "json" {
                    return Err("installed command requires JSON".into());
                }
                return service.send(&self.address, raw, self.post).await;
            }
        };
        let (base, http) = endpoint(self.base.as_str())?;
        let plan = crate::rc811::call::Plan::scoped(*map, &self.address, true, raw, false)?
            .output(format)?;
        plan.context(self.post.clone())
            .send_selected(&http, &base, &self.caps)
            .await
    }
}

impl Route<Addressed> {
    /// Match the literal ID, never a projected spelling or a member alias.
    /// Do not use the supplied path to construct any discovery URL.
    pub async fn addressed(scope: &str, address: &str) -> Result<Self, String> {
        let mut pair = match discover(scope).await? {
            Discovery::Legacy => return Ok(Self::Legacy),
            Discovery::InvalidMetadata(e) => return Err(e),
            Discovery::Answer(a) if a.status != 200 => return Ok(Self::Refused(a)),
            Discovery::Answer(a) => a.json()?,
        };
        let caps = pair["capabilities"].take();
        let (base, http) = endpoint(scope)?;
        let inventory = match operations(&base, &http, &caps, Lookup::Address(address)).await? {
            Ok(inv) => inv,
            Err(stop) => return Ok(Self::Refused(stop)),
        };
        if inventory.candidate.is_none() {
            let domain = Reflection {
                base: base.clone(),
                http,
                caps: caps.clone(),
                rows: inventory.rows,
                packages: Vec::new(),
            };
            domain.operation(address)?;
            return Ok(Self::Current(Box::new(Addressed {
                post: Default::default(),
                base,
                caps,
                address: address.into(),
                target: Target::Domain(domain),
            })));
        }
        let map =
            match Operator::verified(&base, &http, &caps, Points::AtDispatch, false, inventory)
                .await?
            {
                Selection::Refused(a) => return Ok(Self::Refused(a)),
                Selection::Installed(map) => map,
                _ => return Err("no verified operation at that address".into()),
            };
        map.ordinary(address)?;
        Ok(Self::Current(Box::new(Addressed {
            post: Default::default(),
            base,
            caps,
            address: address.to_owned(),
            target: Target::Core(map),
        })))
    }
}

impl Route {
    pub async fn resolve(scope: &str, name: &str) -> Result<Self, String> {
        Self::choose(scope, name, false).await
    }

    /// Explicit commands require a visible package binding. Transfers use their own capabilities.
    pub async fn package(scope: &str, name: &str) -> Result<Self, String> {
        if !matches!(
            name,
            "show" | "list" | "create" | "update" | "delete" | "export" | "import"
        ) {
            return Err("unsupported package command".into());
        }
        Self::choose(scope, name, true).await
    }

    async fn choose(scope: &str, name: &str, package: bool) -> Result<Self, String> {
        let mut pair = match discover(scope).await? {
            Discovery::Legacy => return Ok(Self::Legacy),
            Discovery::InvalidMetadata(e) => return Err(e),
            Discovery::Answer(a) if a.status != 200 => return Ok(Self::Refused(a)),
            Discovery::Answer(a) => a.json()?,
        };
        let caps = pair["capabilities"].take();
        let points = if matches!(
            name,
            "list" | "create" | "update" | "delete" | "export" | "import"
        ) || package
        {
            Points::AtDispatch
        } else {
            Points::Now
        };
        let lookup = Lookup::Member(name);
        let installed = match Operator::visible(scope, lookup, &caps, points, package).await? {
            Selection::Absent if package || matches!(name, "create" | "update" | "delete") => {
                return Err("no visible Core member".into());
            }
            Selection::Absent => None,
            Selection::Refused(a) => return Ok(Self::Refused(a)),
            Selection::Legacy => return Err("scope changed during discovery".into()),
            Selection::Installed(mut map) => {
                if package {
                    if !matches!(name, "export" | "import")
                        && !caps["intrinsics"]["call"].is_object()
                    {
                        return Err("Call unavailable".into());
                    }
                    map.package_path = Some(name.into());
                }
                if matches!(name, "show" | "list" | "create" | "update" | "delete") {
                    map.ordinary(&map.address(name)?)?;
                }
                Some(map)
            }
        };
        Ok(Self::Current(Box::new(Selected {
            filter: None,
            predicates: Vec::new(),
            sort: None,
            fields: Default::default(),
            post: Default::default(),
            base: endpoint(scope)?.0,
            caps,
            name: name.into(),
            installed,
        })))
    }
}

fn intrinsic_predicates(tests: &Value) -> Result<Vec<(String, String)>, String> {
    let mut result = Vec::new();
    for item in tests.as_array().ok_or("expected List predicates")? {
        if item["kind"] == "is-type"
            && item["match"] == "exact"
            && item["type"].get("authority").is_none()
            && !result.iter().any(|(k, _)| k == "type")
        {
            result.push((
                "type".to_string(),
                super::text(&item["type"]["type"])?.to_string(),
            ));
            continue;
        }
        let field = item["field"]
            .as_array()
            .ok_or("intrinsic List requires a direct field")?;
        if item["kind"] != "compare"
            || item["op"] != "eq"
            || field.len() != 2
            || field[0] != "body"
            || item["value"].is_array()
            || item["value"].is_object()
            || item.get("value").is_none()
        {
            return Err("predicate unavailable on intrinsic List".into());
        }
        let key = format!("body.{}", super::text(&field[1])?);
        if result.iter().any(|(k, _)| k == &key) {
            return Err("repeated intrinsic List field".into());
        }
        result.push((key, item["value"].to_string()));
    }
    Ok(result)
}

#[derive(Default)]
struct Population {
    positions: HashSet<Url>,
    ids: HashSet<String>,
}

impl Population {
    fn accept(
        &mut self,
        base: &Url,
        doc: &Value,
        include_system: bool,
        limit: Option<u64>,
    ) -> Result<Option<String>, String> {
        if doc
            .as_object()
            .is_none_or(|v| v.keys().any(|k| k != "items" && k != "next"))
        {
            return Err("invalid List page".into());
        }
        for row in doc["items"].as_array().ok_or("missing List items")? {
            let id = row["id"]["id"].as_str().ok_or("invalid List identity")?;
            if (!include_system && id.starts_with("sys/")) || !self.ids.insert(id.to_owned()) {
                return Err("unexpected List identity".into());
            }
        }
        let more = doc.get("next");
        let count = self.ids.len() as u64;
        if limit.is_some_and(|n| n > 0 && (count > n || count == n && more.is_some())) {
            return Err("List exceeded logical limit".into());
        }
        let Some(link) = more else {
            return Ok(None);
        };
        let next = link.as_str().ok_or("invalid List next")?;
        if !self.positions.insert(continuation(base, next)?) {
            return Err("repeated List position".into());
        }
        Ok(Some(next.to_owned()))
    }
}

impl Selected {
    fn promoted_show(&self, selector: &Value) -> bool {
        selector["expand"].as_array().is_some_and(|a| !a.is_empty())
            && self.caps["intrinsics"]["show"]["expand"] != true
    }

    pub fn caller(
        &mut self,
        values: &crate::rc811::Metadata,
        principal: Option<&str>,
        selector: Option<&Value>,
    ) -> Result<(), String> {
        let post = self
            .installed
            .as_ref()
            .is_some_and(|m| match self.name.as_str() {
                "show" => {
                    m.package_path.is_some() || selector.is_some_and(|s| self.promoted_show(s))
                }
                "create" | "update" | "delete" | "list" => true,
                _ => false,
            });
        if !post && matches!(self.name.as_str(), "show" | "list" | "export" | "import") {
            if principal.is_some() {
                return Err("principal requires POST Call".into());
            }
            self.fields = values.target(&self.caps)?;
            return Ok(());
        }
        if !post {
            return if values.is_empty() && principal.is_none() {
                Ok(())
            } else {
                Err("caller context requires POST Call".into())
            };
        }
        self.post = values.post(&self.caps, principal)?;
        Ok(())
    }

    /// Data-only support is independent in each transfer direction.
    pub fn data_only_offered(&self) -> bool {
        matches!(self.name.as_str(), "export" | "import")
            && self.caps["intrinsics"][&self.name]["dataOnly"] == true
    }

    /// The installed member constrains the specialized endpoint. It is never
    /// invoked as a Call, even when both capabilities are present.
    pub async fn backup(self, plan: transfer::Backup) -> Result<Answer, String> {
        use crate::rc811::{Read, call::Catalog, execute, transfer::Backup};
        let verb = match &plan {
            Backup::Export { .. } => "export",
            Backup::Import(_) => "import",
        };
        if self.name != verb {
            return Err("wrong backup binding".into());
        }
        let read = match (self.installed, plan) {
            (Some(map), plan) => Read::Backup(Catalog::Operator(map), plan),
            (
                None,
                Backup::Export {
                    explicit,
                    data_only,
                },
            ) => Read::Export {
                data_only,
                history: explicit.then_some(false),
            },
            (None, Backup::Import(upload)) => Read::Import(upload),
        };
        let (base, http) = endpoint(self.base.as_str())?;
        execute(base, http, self.caps, read, ReadMedia::Json, self.fields).await
    }

    /// Commit or preview a verified installed mutation exactly once.
    /// The caller supplies raw JSON so predicate operands retain precision.
    pub async fn write(self, raw: &str, format: &str) -> Result<Answer, String> {
        if !matches!(self.name.as_str(), "create" | "update" | "delete") {
            return Err("not a write binding".into());
        }
        let map = self.installed.ok_or("no installed write")?;
        let (base, http) = endpoint(self.base.as_str())?;
        let plan = crate::rc811::call::Plan::scoped(*map, &self.name, false, raw, false)?
            .output(format)?;
        plan.context(self.post.clone())
            .send_selected(&http, &base, &self.caps)
            .await
    }

    /// Property declarations inform CLI parsing only. A package-qualified
    /// hint must resolve to a unique binding and matching installed type.
    pub async fn property_types(&self, name: Option<&str>) -> Result<(Vec<Value>, String), String> {
        use crate::rc811::{Index, IndexMedia, proof_get};
        if self.name != "list" {
            return Err("expected List".into());
        }
        let source = match name {
            Some(n) => n,
            None => {
                let map = self.installed.as_ref().ok_or("expected --type")?;
                let params = &map.points[&map.address("list")?]["body"]["signature"]["parameters"];
                params
                    .as_array()
                    .and_then(|ps| ps.iter().find(|p| p["name"] == "where"))
                    .and_then(|p| p["metadata"]["extern.cli"]["filters"]["from"].as_str())
                    .ok_or("missing filter source")?
            }
        };
        let (_, http) = endpoint(self.base.as_str())?;
        let rows = super::resolve::rows(
            Index::Types
                .read(&http, &self.base, IndexMedia::Json, &self.caps)
                .await?,
        )?;
        let mut ids = HashSet::new();
        let mut types = vec![];
        for r in rows {
            if !whole(&self.base, &self.caps, &r)
                || !ids.insert(super::text(&r["id"]["id"])?.to_owned())
            {
                return Err("invalid Types".into());
            }
            if r["type"] == "BeadType"
                && r["authority"] == super::inline::anchored::MODEL
                && r["retired"] != true
                && r["body"]["memberName"].is_string()
                && r["body"]["packageAuthority"].is_string()
            {
                types.push(r)
            }
        }
        if let Some((package, member)) = source
            .split_once('/')
            .filter(|_| !types.iter().any(|t| t["id"]["id"] == source))
        {
            let url = self
                .base
                .join("-/list?includeSystem=true&type=Package")
                .map_err(|e| e.to_string())?;
            let bindings = super::resolve::rows(proof_get(&http, url, &self.caps).await?)?;
            let mut found = bindings.iter().filter(|b| b["body"]["name"] == package);
            if let Some(binding) = found.next() {
                if found.next().is_some()
                    || !whole(&self.base, &self.caps, binding)
                    || binding["type"] != "Package"
                    || binding["authority"] != super::inline::anchored::MODEL
                    || binding["retired"] == true
                {
                    return Err("invalid package binding".into());
                }
                let body = &binding["body"];
                let id = super::text(&body["members"][member]["id"])?;
                types.retain(|t| {
                    t["id"]["id"] != id
                        || (t["body"]["packageAuthority"] == body["packageAuthority"]
                            && t["body"]["definition"] == body["definition"]
                            && t["body"]["memberName"] == member)
                });
                if !types.iter().any(|t| t["id"]["id"] == id) {
                    return Err("unresolved type binding".into());
                }
                return Ok((types, id.to_string()));
            }
        }
        Ok((types, source.to_string()))
    }

    /// Only installed List has a verified Call delivery plan.
    pub fn installed_about(&self) -> Option<&str> {
        let map = self.installed.as_ref()?;
        let id = map.address(&self.name).ok()?;
        map.points.get(&id)?["body"]["about"].as_str()
    }

    pub fn installed_list(&self) -> bool {
        self.name == "list" && self.installed.is_some()
    }

    /// Check the addressed limits before accepting any predicates. An
    /// intrinsic request can carry only distinct direct scalar equalities.
    pub fn filter_by(&mut self, tests: Vec<Value>) -> Result<(), String> {
        if self.name != "list" || tests.is_empty() {
            return Err("expected List predicates".into());
        }
        let mut args = serde_json::json!({"where": tests});
        crate::rc811::binding::Member::List
            .arguments(self.base.as_str(), &args)
            .map_err(|_| "invalid List predicates")?;
        if let Some(map) = &self.installed {
            let id = map.address("list")?;
            super::verify::check_order_and_filter(&map.points[&id]["body"]["limits"], &args)?;
            self.filter = Some(args["where"].take());
        } else {
            self.predicates = intrinsic_predicates(&args["where"])?;
        }
        Ok(())
    }

    pub fn comparisons(&self) -> bool {
        self.installed_list()
            && self.installed.as_ref().is_some_and(|m| {
                m.address("list").is_ok_and(|id| {
                    let limits = &m.points[&id]["body"]["limits"];
                    limits.is_object()
                        && limits.get("conditions").is_none_or(|v| {
                            v.as_array()
                                .is_some_and(|a| a.iter().any(|k| k == "compare"))
                        })
                })
            })
    }

    pub fn affected_guard(&self) -> bool {
        self.name == "delete"
            && self.installed.as_ref().is_some_and(|m| {
                m.address("delete")
                    .is_ok_and(|id| m.points[&id]["body"]["limits"]["ifAffected"] == true)
            })
    }

    pub fn scan_by_id(&mut self, after: Option<&str>) -> Result<(), String> {
        if self.name != "list" || self.installed.is_some() {
            return Err("expected intrinsic List".into());
        }
        if let Some(id) = after {
            crate::rc811::id_path(id)?;
        }
        self.predicates.push(("orderById".into(), "true".into()));
        if let Some(id) = after {
            self.predicates.push(("afterId".into(), id.into()));
        }
        Ok(())
    }

    /// Admit ordering only against the selected installed List. The final
    /// dispatch verifies the full arguments and installation independently.
    pub fn sort_by(&mut self, keys: Vec<Value>) -> Result<(), String> {
        let map = self
            .installed
            .as_ref()
            .filter(|_| self.installed_list())
            .ok_or("List sorting unavailable")?;
        let id = map.address("list")?;
        let mut args = serde_json::json!({"sort":keys});
        crate::rc811::binding::Member::List
            .arguments(self.base.as_str(), &args)
            .map_err(|_| "invalid List sort keys")?;
        super::verify::check_order_and_filter(&map.points[&id]["body"]["limits"], &args)
            .map_err(|_| "List sorting unavailable")?;
        self.sort = Some(args["sort"].take());
        Ok(())
    }

    /// Selection requires the addressed installed List's own effective limits.
    pub fn can_select_list(&self) -> bool {
        self.installed_list()
            && self.installed.as_ref().is_some_and(|map| {
                map.address("list").is_ok_and(|id| {
                    super::verify::permits_selection(&map.points[&id]["body"]["limits"])
                })
            })
    }

    pub fn supports_pins(&self) -> bool {
        self.caps["scope"]["revisionModel"] == "versioned"
    }

    pub fn can_expand_show(&self) -> bool {
        self.name == "show"
            && (self.caps["intrinsics"]["show"]["expand"] == true
                || self.installed.is_some() && self.caps["intrinsics"]["call"].is_object())
    }

    /// Preserve the entire selector on one request. An installed Show
    /// can expand even when the independent intrinsic cannot.
    pub async fn show_selected(
        &self,
        id: String,
        revision: Option<String>,
        markdown: bool,
        select: Option<&Value>,
    ) -> Result<Answer, String> {
        use crate::rc811::{
            binding::Member, call::Plan, id_path, markdown as md, settlement::Expected, target_get,
        };
        if let Some(map) = self.installed.as_ref().filter(|m| m.package_path.is_some()) {
            if self.name != "show" || revision.is_some() && !self.supports_pins() {
                return Err("incompatible Show request".into());
            }
            let (base, http) = endpoint(self.base.as_str())?;
            let mut args = serde_json::json!({"target":{"id":id}});
            if let Some(pin) = revision {
                args["target"]["rev"] = pin.into();
            }
            if let Some(selector) = select {
                args["select"] = selector.clone();
            }
            let plan = Plan::scoped(*map.clone(), "show", false, &args.to_string(), false)?
                .output(if markdown { "markdown" } else { "json" })?;
            return plan
                .context(self.post.clone())
                .send_selected(&http, &base, &self.caps)
                .await;
        }
        let Some(selector) = select else {
            return self.direct_show(id, revision, markdown).await;
        };
        if self.name != "show" || revision.is_some() && !self.supports_pins() {
            return Err("incompatible Show request".into());
        }
        let (base, http) = endpoint(self.base.as_str())?;
        let mut args = serde_json::json!({"target":{"id":id},"select":selector});
        if let Some(pin) = &revision {
            args["target"]["rev"] = pin.clone().into();
        }
        Member::Show
            .validate(base.as_str(), &args)
            .map_err(|_| "invalid Show arguments")?;
        if self.promoted_show(selector) {
            let map = self
                .installed
                .as_ref()
                .ok_or("Show expansion unavailable")?;
            let plan = Plan::scoped(*map.clone(), "show", false, &args.to_string(), false)?
                .output(if markdown { "markdown" } else { "json" })?;
            return plan
                .context(self.post.clone())
                .send(&http, &base, &self.caps)
                .await;
        }
        let mut url = base.join(&id_path(&id)?).map_err(|e| e.to_string())?;
        let encode = crate::http::pct_encode;
        let mut query = format!("select={}", encode(&selector.to_string()));
        if let Some(pin) = revision {
            query.push_str("&revision=");
            query.push_str(&encode(&pin));
        }
        url.set_query(Some(&query));
        let answer = target_get(
            &http,
            url,
            &self.caps,
            self.fields.clone(),
            ReadMedia::whole(markdown),
        )
        .await?;
        if answer.status == 200 {
            if !markdown && !unique_names(&answer.bytes) {
                return Err("ambiguous Show response".into());
            }
            let value = if markdown {
                md::value(&answer.bytes, true)?
            } else {
                answer.json()?
            };
            let expected = Expected {
                base: &base,
                member: Member::Show,
                arguments: &args,
                get: true,
                versioned: self.supports_pins(),
            };
            if !expected.success(&value) {
                return Err("invalid selected Show result".into());
            }
        }
        Ok(answer)
    }

    /// Preserve the selected route even without a projection.
    pub async fn show(
        &self,
        id: String,
        revision: Option<String>,
        markdown: bool,
    ) -> Result<Answer, String> {
        self.show_selected(id, revision, markdown, None).await
    }

    /// Direct whole Show preserves identity and pins. Never retry as Call.
    async fn direct_show(
        &self,
        id: String,
        revision: Option<String>,
        markdown: bool,
    ) -> Result<Answer, String> {
        use crate::rc811::{Read, execute};
        if self.name != "show" || revision.is_some() && !self.supports_pins() {
            return Err("incompatible Show request".into());
        }
        let (base, http) = endpoint(self.base.as_str())?;
        execute(
            base,
            http,
            self.caps.clone(),
            Read::Show { id, revision },
            ReadMedia::whole(markdown),
            self.fields.clone(),
        )
        .await
    }

    /// Only an explicit terminal Markdown request pages the intrinsic
    /// population. The default terminal uses the complete JSON array.
    pub async fn terminal_population(
        self,
        include_system: bool,
        limit: Option<u64>,
        markdown: bool,
    ) -> Result<Answer, String> {
        use crate::rc811::{Read, execute};
        if self.name != "list" || self.installed.is_some() {
            return Err("expected intrinsic List".into());
        }
        if !markdown {
            return self.list(include_system, limit, "json").await;
        }
        let (base, http) = endpoint(self.base.as_str())?;
        let mut walk = Population::default();
        let mut rows = Vec::new();
        let mut read = Read::List {
            predicates: self.predicates,
            include_system,
            limit,
            page_size: None,
        };
        loop {
            let mut answer = execute(
                base.clone(),
                http.clone(),
                self.caps.clone(),
                read,
                ReadMedia::Markdown,
                self.fields.clone(),
            )
            .await?;
            if answer.status != 200 {
                return Ok(answer);
            }
            // execute validates each window. Retain population, identity
            // and logical bounds across opaque successor URLs too.
            let doc = crate::rc811::markdown::value(&answer.bytes, false)?;
            let next = walk.accept(&base, &doc, include_system, limit)?;
            rows.extend(crate::rc811::markdown::page_rows(&answer.bytes)?);
            let Some(link) = next else {
                answer.bytes = serde_json::to_vec(&rows).map_err(|e| e.to_string())?;
                return Ok(answer);
            };
            read = Read::ListPage(link);
        }
    }

    /// Without installed evidence only the whole intrinsic population is eligible.
    pub async fn list(
        self,
        include_system: bool,
        limit: Option<u64>,
        format: &str,
    ) -> Result<Answer, String> {
        self.list_selected(include_system, limit, format, None)
            .await
    }

    pub async fn list_selected(
        self,
        include_system: bool,
        limit: Option<u64>,
        format: &str,
        select: Option<Value>,
    ) -> Result<Answer, String> {
        use crate::rc811::{Read, call::Plan, execute};
        if select.is_some() && !self.can_select_list() {
            return Err("List selection unavailable".into());
        }
        if self.name != "list" {
            return Err("wrong List binding".into());
        }
        let (base, http) = endpoint(self.base.as_str())?;
        if let Some(map) = self.installed {
            let mut args = serde_json::json!({});
            if let Some(filter) = self.filter {
                args["where"] = filter;
            }
            if let Some(sort) = self.sort {
                args["sort"] = sort;
            }
            if let Some(selector) = select {
                args["select"] = selector;
            }
            if include_system {
                args["includeSystem"] = Value::Bool(true);
            }
            if let Some(n) = limit {
                args["limit"] = n.into();
            }
            let plan =
                Plan::scoped(*map, "list", false, &args.to_string(), false)?.output(format)?;
            return plan
                .context(self.post.clone())
                .send_selected(&http, &base, &self.caps)
                .await;
        }
        let media = match format {
            "json" => ReadMedia::Json,
            "markdown" => ReadMedia::Markdown,
            "page" => ReadMedia::Page,
            "jsonl" => ReadMedia::Lines,
            _ => return Err("unsupported intrinsic List format".into()),
        };
        execute(
            base,
            http,
            self.caps,
            Read::List {
                predicates: self.predicates,
                include_system,
                limit,
                page_size: None,
            },
            media,
            self.fields,
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn population_positions_keep_the_original_bounds() {
        let base = Url::parse("https://example.org/m/").unwrap();
        let row = |id: &str| json!({"id":{"id":id}});
        let first = json!({"items":[row("a")],"next":"https://example.org/m/-/pages/x%2By"});
        for (last, include_system, limit, ok) in [
            (json!({"items":[row("a")]}), false, 2, false),
            (json!({"items":[row("sys/x")]}), false, 2, false),
            (json!({"items":[row("sys/x")]}), true, 2, true),
            (json!({"items":[row("b"),row("c")]}), false, 2, false),
            (json!({"items":[row("b"),row("c")]}), false, 0, true),
            (
                json!({"items":[row("b")],"next":first["next"]}),
                false,
                0,
                false,
            ),
            (
                json!({"items":[row("b")],"next":"https://example.org/m/-/pages/y"}),
                false,
                2,
                false,
            ),
        ] {
            let mut walk = Population::default();
            assert_eq!(
                walk.accept(&base, &first, include_system, Some(limit))
                    .unwrap()
                    .unwrap(),
                first["next"]
            );
            assert_eq!(
                walk.accept(&base, &last, include_system, Some(limit))
                    .is_ok(),
                ok
            );
        }
    }

    #[test]
    fn visible_member_pages() {
        for mount in ["/", "/v-bdp/"] {
            let base = Url::parse(&format!("http://localhost{mount}")).unwrap();
            let link = base.join("-/pages/token").unwrap();
            let caps = json!({"pages":{"maxPageSize":2}});
            let row = |id: &str, name: &str| json!({"id":{"id":id},"type":"Operation","body":{"packageAuthority":CORE,"memberName":name,"signature":{}}});
            let mut i = Inventory::default();
            let page = |i: &mut Inventory, p: Value| {
                i.page(
                    &base,
                    &caps,
                    Lookup::Member("show"),
                    p.to_string().as_bytes(),
                )
            };
            assert_eq!(
                page(&mut i, json!({"items":[],"next":link.as_str()})).unwrap(),
                Some(link.clone())
            );
            let mut foreign = row("alias", "show");
            foreign["body"]["packageAuthority"] = json!("urn:example:other");
            page(&mut i, json!({"items":[row("sibling","list"),foreign]})).unwrap();
            assert!(i.candidate.is_none());
            let hit = row("moved/show", "show");
            page(&mut i, json!({"items":[hit]})).unwrap();
            assert_eq!(i.candidate, Some(hit));
            for p in [
                json!({"items":[row("second","show")]}),
                json!({"items":[row("sibling","create")]}),
                json!({"items":[],"next":link.as_str()}),
                json!({"items":[],"next":null}),
                json!({"items":[],"next":"http://other/-/pages/token"}),
                json!({"items":[],"next":"http://localhost/else/-/pages/token"}),
                json!({"items":[{}]}),
                json!({"items":[row("x","list"),row("y","list"),row("z","list")]}),
                json!({"items":[],"extra":true}),
                json!([]),
            ] {
                assert!(page(&mut i, p).is_err());
            }
        }
    }
}

#[cfg(test)]
#[tokio::test]
#[ignore = "requires a dedicated provisioned service"]
async fn select_installed() {
    let scope = std::env::var("BDP_TEST_SERVICE").unwrap();
    for name in [
        "show", "list", "create", "update", "delete", "export", "import",
    ] {
        let Selection::Installed(map) = Operator::select(&scope, name).await.unwrap() else {
            panic!("missing {name}")
        };
        assert_eq!(
            map.points[&map.address(name).unwrap()]["body"]["memberName"],
            name
        );
    }
}

async fn operations(
    base: &Url,
    http: &reqwest::Client,
    caps: &Value,
    lookup: Lookup<'_>,
) -> Result<Result<Inventory, Answer>, String> {
    let mut url = base.join("-/operations").map_err(|e| e.to_string())?;
    let mut inventory = Inventory::default();
    loop {
        let response = http
            .get(url)
            .header("BDP-Version", VERSION)
            .header("Accept", PAGE)
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if response.status() == 200 {
            metadata::reply(caps, response.headers())?
        }
        let answer = checked(response, true).await?;
        if answer.status != 200 {
            return Ok(Err(answer));
        }
        if !answer.links.iter().all(|v| transfer::final_links(v)) {
            return Err("conflicting Operations link".into());
        }
        let Some(next) = inventory.page(base, caps, lookup, &answer.bytes)? else {
            break;
        };
        url = next;
    }

    Ok(Ok(inventory))
}

/// A command's complete, caller-visible snapshot. Never used as a Core trust anchor.
pub struct Reflection {
    base: Url,
    http: reqwest::Client,
    caps: Value,
    rows: Vec<Value>,
    packages: Vec<Value>,
}
impl Reflection {
    pub async fn open(scope: &str) -> Result<Route<Self>, String> {
        let pair = match discover(scope).await? {
            Discovery::Legacy => return Ok(Route::Legacy),
            Discovery::InvalidMetadata(e) => return Err(e),
            Discovery::Answer(a) if a.status != 200 => return Ok(Route::Refused(a)),
            Discovery::Answer(a) => a.json()?,
        };
        let caps = pair["capabilities"].clone();
        let (base, http) = endpoint(scope)?;
        let rows = match operations(&base, &http, &caps, Lookup::All).await? {
            Ok(inv) => inv.rows,
            Err(a) => return Ok(Route::Refused(a)),
        };
        let mut service = Self {
            base,
            http,
            caps,
            rows,
            packages: Vec::new(),
        };
        let needed = service
            .domains()
            .any(|row| row["metadata"].get("bdp.cli.paths").is_none());
        if needed && service.caps["intrinsics"]["list"].is_object() {
            // Partial or inaccessible bindings authorize no inferred command.
            // Explicit paths remain usable even when the Package is hidden.
            service.packages = service.binding_inventory().await.unwrap_or_default();
        }
        Ok(Route::Current(Box::new(service)))
    }

    // A later Package can invalidate an earlier match. Publish no inferred
    // spellings until the entire cut has been checked.
    async fn binding_inventory(&self) -> Result<Vec<Value>, String> {
        let mut url = self
            .base
            .join("-/list?includeSystem=true&type=Package")
            .map_err(|e| e.to_string())?;
        let mut rows = Vec::new();
        let mut seen = HashSet::new();
        loop {
            let initial = seen.is_empty();
            if !seen.insert(url.clone()) {
                return Err("repeated Package continuation".into());
            }
            let response = self
                .http
                .get(url)
                .header("BDP-Version", VERSION)
                .header(
                    "Accept",
                    if initial {
                        "application/json, application/json;bdp=page"
                    } else {
                        PAGE
                    },
                )
                .send()
                .await
                .map_err(|e| e.to_string())?;
            if response.status() != 200 {
                return Err("Package inventory refused".into());
            }
            metadata::reply(&self.caps, response.headers())?;
            let page = !initial
                || response
                    .headers()
                    .get("content-type")
                    .and_then(|h| h.to_str().ok())
                    .is_some_and(|s| {
                        s.split(';')
                            .skip(1)
                            .any(|v| v.trim().eq_ignore_ascii_case("bdp=page"))
                    });
            let reply = checked(response, page).await?;
            if !page {
                return super::resolve::rows(reply);
            }
            if !reply.links.iter().all(|v| transfer::final_links(v)) || !unique_names(&reply.bytes)
            {
                return Err("ambiguous Package page".into());
            }
            let value = reply.json()?;
            let (items, next) = crate::rc811::index::page_rows(&value, &self.base, &self.caps)?;
            rows.extend_from_slice(items);
            let Some(next) = next else { return Ok(rows) };
            if items.is_empty() {
                return Err("empty nonfinal Package page".into());
            }
            url = next;
        }
    }

    /// Join by declared member reference, never by an installed ID prefix.
    /// Keep the Operation unmodified for the point check before dispatch.
    pub fn binding(&self, row: &Value) -> Option<&Value> {
        super::placement::binding(&self.base, &self.caps, &self.packages, row)
    }

    pub fn domains(&self) -> impl Iterator<Item = &Value> {
        // An ID claimed by a non-domain row cannot become a domain route
        // simply because its other claimant has a visible placement.
        let excluded: HashSet<_> = self
            .rows
            .iter()
            .filter(|r| {
                r["authority"] != super::inline::anchored::MODEL
                    || !r["body"]["packageAuthority"].is_string()
                    || r["body"]["packageAuthority"] == CORE
            })
            .filter_map(|r| r["id"]["id"].as_str())
            .collect();
        self.rows.iter().filter(move |r| {
            r["id"]["id"]
                .as_str()
                .is_some_and(|id| !excluded.contains(id))
        })
    }
    pub async fn invoke(
        &self,
        id: &str,
        args: Value,
        fields: &crate::rc811::Metadata,
        principal: Option<&str>,
    ) -> Result<Answer, String> {
        self.send(id, &args.to_string(), fields.post(&self.caps, principal)?)
            .await
    }
    fn operation(&self, id: &str) -> Result<&Value, String> {
        let mut matching = self.domains().filter(|v| v["id"]["id"] == id);
        let row = matching.next().ok_or("unknown operation")?;
        if matching.next().is_some() {
            return Err("ambiguous operation".into());
        }
        Ok(row)
    }
    async fn send(&self, id: &str, args: &str, post: metadata::Post) -> Result<Answer, String> {
        use crate::rc811::{JSON, id_path, proof_get, request, settlement};
        let row = self.operation(id)?;
        if !self.caps["intrinsics"]["call"].is_object() {
            return Err("Call unavailable".into());
        }

        let body = format!(
            r#"{{"arguments":{args},"outputFormat":"json"{}}}"#,
            post.suffix
        );
        serde_json::from_str::<&serde_json::value::RawValue>(args)
            .map_err(|_| "invalid arguments")?;
        request::decode(body.as_bytes()).map_err(|_| "invalid Request")?;
        let path = id_path(id)?;
        let point = proof_get(
            &self.http,
            self.base.join(&path).map_err(|e| e.to_string())?,
            &self.caps,
        )
        .await?;
        if point.status != 200 {
            return Ok(point);
        }
        if !unique_names(&point.bytes) || point.json()? != *row {
            return Err("Operation changed before dispatch".into());
        }
        let dst = self
            .base
            .join(&format!("{path}/-/call"))
            .map_err(|e| e.to_string())?;
        let unknown = "Call outcome unknown";
        let res = self
            .http
            .post(dst)
            .headers(post.headers)
            .header("Content-Type", JSON)
            .header("Accept", JSON)
            .header("BDP-Version", VERSION)
            .body(body)
            .send()
            .await
            .map_err(|_| unknown)?;
        let h = res.headers().clone();
        let status = res.status().as_u16();
        let bytes = res.bytes().await.map_err(|_| unknown)?.to_vec();
        if h.get_all("BDP-Version").iter().count() != 1
            || h["BDP-Version"] != VERSION
            || request::exact_numbers("Reply", &bytes).is_err()
            || !settlement::outcome(
                &self.caps,
                status,
                &h,
                &bytes,
                false,
                false,
                row["body"]["signature"].get("failure"),
                |value| settlement::conforms(&row["body"]["signature"]["success"], value),
            )
        {
            return Err(unknown.into());
        }
        Ok(Answer {
            status,
            bytes,
            terminal_fault: None,
            links: vec![],
        })
    }
}
