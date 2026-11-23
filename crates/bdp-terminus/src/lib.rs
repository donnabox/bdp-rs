//! bdp-terminus — a THIRD `BdpScope` backend, spiked on TerminusDB's embedded
//! `terminus-store` crate (a tokio-enabled immutable *layered* triple store).
//!
//! This is a **feasibility spike**, not a complete backend. It implements the one
//! mandatory primitive (`get`) plus `put`, with a verified round-trip, to ground the
//! fit assessment in `NOTES.md`. Everything else is left at the trait's
//! `not_implemented` default.
//!
//! ## The mapping (bead ⇒ triples)
//! A bead with id `S` is stored as triples sharing subject `S`:
//! - `S  bdp:category  "bead"`                     (value)
//! - `S  bdp:kind      "<kind>"`                    (value)
//! - `S  bdp:type      <typeId>`                    (**node** edge → its BeadType)
//! - `S  bdp:createdAt "<rfc3339>"`                 (value)
//! - `S  bdp:properties "<raw json>"`               (value — lossless blob)
//! - `S  bdp:metadata   "<raw json>"`               (value — lossless blob)
//! - for every top-level ref-property `k = {scope?, "id":T, rev?}` (a **bare** ResourceId,
//!   BDP §80 — no `{$ref}` wrapper): `S  prop:k  T`  (**node** edge → the referent)
//!
//! The JSON blobs make the round-trip lossless; the `bdp:type` / `prop:*` **node**
//! edges are the real demonstration — refs become native graph edges a WOQL/Datalog
//! walk could traverse (see `NOTES.md` Q1/Q3).
//!
//! ## Revisions, for free
//! Each `put` commits a new immutable **layer** (child of the current head) and moves
//! the graph's head to it. terminus-store layers are content-addressed by a `[u32;5]`
//! name; we hex-encode that as the BDP `Rev`. A pinned-rev `get` resolves that exact
//! layer and reads the bead's state *as of* that layer — native time-travel. This is
//! the key hypothesis under test (`NOTES.md` Q2).

#![allow(async_fn_in_trait)]

use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use tokio::sync::Mutex;

use terminus_store::store::{NamedGraph, Store, StoreLayer};
use terminus_store::structure::TypedDictEntry;
use terminus_store::{open_directory_store, Layer, ObjectType, ValueTriple};

use bdp_primitives::{
    BdpError, BdpResult, BdpScope, ChangeContent, ChangeEvent, ChangeOp, ChangesCaps, CreateBody,
    Cursor, GetCaps, Id, Inception, Kind, ListFilter, Ordinal, Page, PrimitiveCapabilities,
    ProtocolMeta, Provenance, PutCaps, RawJson, Representation, ResourceId, Rev, Scope, Selector,
    Timestamp, Transaction,
};

// ---- Predicate vocabulary -------------------------------------------------------

const P_CATEGORY: &str = "bdp:category";
const P_KIND: &str = "bdp:kind";
const P_TYPE: &str = "bdp:type";
const P_CREATED: &str = "bdp:createdAt";
const P_PROPS: &str = "bdp:properties";
const P_META: &str = "bdp:metadata";
const PROP_EDGE_PREFIX: &str = "prop:";

/// The spike maps `Scope::This` onto a single named graph with this label.
const DEFAULT_GRAPH: &str = "bdp";

// =================================================================================
// TerminusScope
// =================================================================================

/// A `BdpScope` backed by an embedded terminus-store directory store.
pub struct TerminusScope {
    store: Store,
    graph_label: String,
    /// Serializes the read-modify-write of the head pointer so concurrent `put`s
    /// cannot lose an update (terminus-store `set_head` is CAS, but we keep it simple).
    write_lock: Mutex<()>,
}

impl TerminusScope {
    /// Open (or create) a store rooted at `path`. `open_directory_store` expects the
    /// directory to already exist and fails on the first write otherwise (surfaced by
    /// the `lumen` CLI with `--store terminus:/fresh/path`), so ensure it up front.
    /// Best-effort: a genuine failure (e.g. a permission error) still surfaces on the
    /// first store operation as a `Backend` error.
    pub fn open(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        let _ = std::fs::create_dir_all(&path);
        Self {
            store: open_directory_store(path),
            graph_label: DEFAULT_GRAPH.to_string(),
            write_lock: Mutex::new(()),
        }
    }

    fn require_this(scope: &Scope) -> Result<(), BdpError> {
        match scope {
            Scope::This => Ok(()),
            _ => Err(BdpError::Unprocessable(
                "bdp-terminus spike only serves the local scope (`This`)".into(),
            )),
        }
    }

    async fn open_graph(&self) -> Result<Option<NamedGraph>, BdpError> {
        self.store.open(&self.graph_label).await.map_err(be)
    }

    async fn open_or_create_graph(&self) -> Result<NamedGraph, BdpError> {
        match self.store.open(&self.graph_label).await.map_err(be)? {
            Some(g) => Ok(g),
            None => self.store.create(&self.graph_label).await.map_err(be),
        }
    }
}

impl BdpScope for TerminusScope {
    fn capabilities(&self) -> Vec<PrimitiveCapabilities> {
        vec![
            PrimitiveCapabilities::Get(GetCaps { selector: false }),
            PrimitiveCapabilities::Put(PutCaps {}),
            // The changefeed is the layer chain walked in commit order.
            PrimitiveCapabilities::Changes(ChangesCaps::default()),
        ]
    }

    async fn get(
        &self,
        r: &ResourceId,
        _selector: Option<&Selector>,
    ) -> Result<BdpResult<Representation>, BdpError> {
        Self::require_this(&r.scope)?;
        let graph = match self.open_graph().await? {
            Some(g) => g,
            None => return Err(BdpError::NotFound(r.clone())),
        };

        // Resolve the layer to read from: a pinned rev -> that exact layer
        // (time-travel); otherwise the current head.
        let layer: StoreLayer = match &r.rev {
            Some(rev) => {
                let name = rev_to_layer_name(&rev.0)
                    .ok_or_else(|| BdpError::Unprocessable(format!("malformed rev {:?}", rev.0)))?;
                self.store
                    .get_layer_from_id(name)
                    .await
                    .map_err(be)?
                    .ok_or_else(|| BdpError::NotFound(r.clone()))?
            }
            None => graph
                .head()
                .await
                .map_err(be)?
                .ok_or_else(|| BdpError::NotFound(r.clone()))?,
        };

        let rep = read_bead(&layer, &r.id, &r.scope)?
            .ok_or_else(|| BdpError::NotFound(r.clone()))?;

        let read_rev = Rev(Arc::from(layer_name_to_rev(layer.name())));
        let mut out = BdpResult::ok(rep);
        out.protocol.rev = Some(read_rev);
        out.protocol.head = Some(r.rev.is_none());
        Ok(out)
    }

    async fn put(
        &self,
        target: ResourceId,
        body: CreateBody,
    ) -> Result<BdpResult<ResourceId>, BdpError> {
        Self::require_this(&target.scope)?;
        let _guard = self.write_lock.lock().await;

        let graph = self.open_or_create_graph().await?;
        let head = graph.head().await.map_err(be)?;

        // A full-state upsert: preserve created_at on an existing bead, else mint it.
        let (existed, created_at) = match &head {
            Some(h) => match read_created_at(h, &target.id)? {
                Some(ts) => (true, ts),
                None => (false, now_rfc3339()),
            },
            None => (false, now_rfc3339()),
        };

        // Child builder off the current head (or a base layer for an empty graph).
        let builder = match &head {
            Some(h) => h.open_write().await.map_err(be)?,
            None => self.store.create_base_layer().await.map_err(be)?,
        };

        // Full-state semantics: drop any prior triples for this subject first.
        if existed {
            if let Some(h) = &head {
                if let Some(sid) = h.subject_id(&target.id.0) {
                    for idt in h.triples_s(sid) {
                        if let Some(vt) = h.id_triple_to_string(&idt) {
                            builder.remove_value_triple(vt).map_err(be)?;
                        }
                    }
                }
            }
        }

        for vt in bead_to_triples(&target.id, &body, &created_at)? {
            builder.add_value_triple(vt).map_err(be)?;
        }

        let layer = builder.commit().await.map_err(be)?;
        if !graph.set_head(&layer).await.map_err(be)? {
            return Err(BdpError::Backend(
                "head moved under us (concurrent write)".into(),
            ));
        }

        // The write return is the **pinned ref**: the target id with `rev` = the minted
        // revision (here, the content-addressed name of the layer this put committed).
        // create-vs-update now lives on `ChangeEvent.op` in the changefeed, not here —
        // `existed` above only governs created_at preservation.
        let rev = Rev(Arc::from(layer_name_to_rev(layer.name())));
        let reference = ResourceId::pinned(target.scope, target.id, rev.clone());
        let mut out = BdpResult::ok(reference);
        out.protocol.rev = Some(rev);
        Ok(out)
    }

    /// changes — the changefeed. **The immutable layer chain IS the commit history**, so
    /// this walks `head -> parent -> ... -> base`, reverses to commit order, and turns each
    /// layer's per-commit delta (`triple_additions` / `triple_removals`) into `ChangeEvent`s.
    /// Create/update carry the post-image `Representation`; a delete carries top-level
    /// provenance and no body. The cursor is the layer name — the same value `put` returns
    /// as the minted `Rev`. (See `NOTES.md` Q2: this is the "changefeed for free" test.)
    async fn changes(
        &self,
        page: Page,
        _filter: Option<&ListFilter>,
        _selector: Option<&Selector>,
    ) -> Result<BdpResult<Vec<ChangeEvent>>, BdpError> {
        let graph = match self.open_graph().await? {
            Some(g) => g,
            None => return Ok(empty_changes()),
        };
        let head = match graph.head().await.map_err(be)? {
            Some(h) => h,
            None => return Ok(empty_changes()),
        };

        // head -> root, then reverse into commit (oldest-first) order.
        let mut chain = vec![head];
        while let Some(parent) = chain.last().unwrap().parent().await.map_err(be)? {
            chain.push(parent);
        }
        chain.reverse();

        // Each layer's delta -> one ChangeEvent per subject it touched.
        let mut events: Vec<ChangeEvent> = Vec::new();
        let mut cursors: Vec<String> = Vec::new(); // parallel: each event's layer name
        let mut ordinal: u64 = 0;

        for i in 0..chain.len() {
            let layer = &chain[i];
            let parent = if i > 0 { Some(&chain[i - 1]) } else { None };
            let name = layer_name_to_rev(layer.name());

            // Subjects touched: additions catch create/update; removals catch delete.
            let mut touched = std::collections::BTreeSet::new();
            for t in layer.triple_additions().await.map_err(be)? {
                if let Some(s) = layer.id_subject(t.subject) {
                    touched.insert(s);
                }
            }
            for t in layer.triple_removals().await.map_err(be)? {
                if let Some(s) = layer.id_subject(t.subject) {
                    touched.insert(s);
                }
            }

            for subj in touched {
                let id = Id(Arc::from(subj.as_str()));
                let before = parent.map(|p| subject_present(p, &id)).unwrap_or(false);
                let after = subject_present(layer, &id);
                let op = match (before, after) {
                    (false, true) => ChangeOp::Create,
                    (true, true) => ChangeOp::Update,
                    (true, false) => ChangeOp::Delete,
                    (false, false) => continue, // touched but net-absent: nothing to report
                };

                ordinal += 1;
                let rev = Rev(Arc::from(name.as_str()));
                let subject = ResourceId::pinned(Scope::This, id.clone(), rev);
                let (content, top_prov, subject_kind) = if op == ChangeOp::Delete {
                    // Tombstone: provenance rides top-level, no post-image.
                    (None, Some(synth_provenance()), None)
                } else {
                    let rep = read_bead(layer, &id, &Scope::This)?
                        .ok_or_else(|| BdpError::Backend("changefeed post-image vanished".into()))?;
                    let kind = match &rep {
                        Representation::Bead { kind, .. } => Some(kind.clone()),
                        _ => None,
                    };
                    (Some(ChangeContent::Full { representation: rep }), None, kind)
                };

                events.push(ChangeEvent {
                    ordinal: Ordinal(ordinal),
                    // Embedded terminus-store layers carry no commit timestamp; the server
                    // adds one. Left empty here (NOTES.md Q2: revisions free, provenance not).
                    at: Timestamp(Arc::from("")),
                    subject,
                    subject_kind,
                    op,
                    content,
                    transaction: Transaction(Arc::from(name.as_str())), // one layer = one txn
                    cause: None,
                    caused_by: None,
                    provenance: top_prov,
                });
                cursors.push(name.clone());
            }
        }

        // ---- windowing: resume `after` a layer cursor, or `from` an ordinal, with `limit` ----
        let total = events.len();
        let start = match (&page.after, &page.from) {
            (Some(c), _) => {
                let want = std::str::from_utf8(&c.0).map_err(|_| BdpError::CursorExpired(c.clone()))?;
                match cursors.iter().rposition(|n| n == want) {
                    Some(pos) => pos + 1, // resume just past that layer's last event
                    None => return Err(BdpError::CursorExpired(c.clone())),
                }
            }
            (None, Some(o)) => events.iter().position(|e| e.ordinal.0 >= o.0).unwrap_or(total),
            (None, None) => 0,
        };
        let limit = page.limit.unwrap_or(100) as usize;
        let end = start.saturating_add(limit).min(total);
        let windowed = events[start..end].to_vec();
        let reached_head = end == total;

        // Resume token: last emitted layer name; if nothing emitted, echo the incoming
        // cursor (or the live head) so a re-resume is stable and yields nothing new.
        let last_cursor = if end > start {
            cursors[end - 1].clone()
        } else if let Some(c) = &page.after {
            std::str::from_utf8(&c.0).unwrap_or_default().to_string()
        } else {
            cursors.last().cloned().unwrap_or_default()
        };

        Ok(BdpResult::ok(windowed).with_protocol(ProtocolMeta {
            cursor: Some(Cursor(Bytes::from(last_cursor.into_bytes()))),
            head: Some(reached_head),
            ..Default::default()
        }))
    }
}

/// True iff `layer`'s materialized view has any triple for `id` (subject present).
fn subject_present(layer: &StoreLayer, id: &Id) -> bool {
    match layer.subject_id(&id.0) {
        Some(sid) => layer.triples_s(sid).next().is_some(),
        None => false,
    }
}

fn empty_changes() -> BdpResult<Vec<ChangeEvent>> {
    BdpResult::ok(Vec::new()).with_protocol(ProtocolMeta {
        head: Some(true),
        ..Default::default()
    })
}

// =================================================================================
// bead <-> triples
// =================================================================================

fn bead_to_triples(
    id: &Id,
    body: &CreateBody,
    created_at: &str,
) -> Result<Vec<ValueTriple>, BdpError> {
    let s = &id.0;
    let mut triples = vec![
        ValueTriple::new_string_value(s, P_CATEGORY, "bead"),
        ValueTriple::new_string_value(s, P_KIND, &body.kind.0),
        ValueTriple::new_node(s, P_TYPE, &body.r#type.id.0),
        ValueTriple::new_string_value(s, P_CREATED, created_at),
        ValueTriple::new_string_value(s, P_PROPS, &bytes_to_str(&body.properties.0)?),
        ValueTriple::new_string_value(s, P_META, &bytes_to_str(&body.metadata.0)?),
    ];

    // Decompose top-level ref-properties into real graph edges.
    for (key, target) in ref_properties(&body.properties.0)? {
        triples.push(ValueTriple::new_node(
            s,
            &format!("{PROP_EDGE_PREFIX}{key}"),
            &target,
        ));
    }
    Ok(triples)
}

/// Rebuild a `Representation::Bead` for subject `id` from `layer`. `None` if the
/// subject is absent from this layer.
fn read_bead(
    layer: &StoreLayer,
    id: &Id,
    scope: &Scope,
) -> Result<Option<Representation>, BdpError> {
    let sid = match layer.subject_id(&id.0) {
        Some(s) => s,
        None => return Ok(None),
    };

    let mut kind: Option<String> = None;
    let mut type_id: Option<String> = None;
    let mut created_at: Option<String> = None;
    let mut properties: Option<Bytes> = None;
    let mut metadata: Option<Bytes> = None;
    let mut saw_any = false;

    for idt in layer.triples_s(sid) {
        let vt = match layer.id_triple_to_string(&idt) {
            Some(v) => v,
            None => continue,
        };
        saw_any = true;
        match vt.predicate.as_str() {
            P_KIND => kind = obj_value(&vt.object),
            P_TYPE => type_id = obj_node(&vt.object),
            P_CREATED => created_at = obj_value(&vt.object),
            P_PROPS => properties = obj_value(&vt.object).map(Bytes::from),
            P_META => metadata = obj_value(&vt.object).map(Bytes::from),
            _ => {} // bdp:category, prop:* edges — not needed to reconstruct
        }
    }

    if !saw_any {
        return Ok(None);
    }

    let kind = kind.ok_or_else(|| BdpError::Backend("stored bead missing kind".into()))?;
    let type_id = type_id.ok_or_else(|| BdpError::Backend("stored bead missing type".into()))?;
    let created_at =
        created_at.ok_or_else(|| BdpError::Backend("stored bead missing createdAt".into()))?;
    let properties = properties.unwrap_or_default();
    let metadata = metadata.unwrap_or_default();

    let read_rev = Rev(Arc::from(layer_name_to_rev(layer.name())));
    Ok(Some(Representation::Bead {
        id: ResourceId::pinned(scope.clone(), id.clone(), read_rev),
        kind: Kind(Arc::from(kind)),
        // The spike stores only the type's id; its scope is approximated as `This`.
        r#type: ResourceId::head(Scope::This, Id(Arc::from(type_id))),
        created_at: Timestamp(Arc::from(created_at)),
        properties: RawJson(properties),
        metadata: RawJson(metadata),
        provenance: synth_provenance(),
    }))
}

fn read_created_at(layer: &StoreLayer, id: &Id) -> Result<Option<String>, BdpError> {
    let sid = match layer.subject_id(&id.0) {
        Some(s) => s,
        None => return Ok(None),
    };
    let pid = match layer.predicate_id(P_CREATED) {
        Some(p) => p,
        None => return Ok(None),
    };
    for idt in layer.triples_sp(sid, pid) {
        if let Some(vt) = layer.id_triple_to_string(&idt) {
            return Ok(obj_value(&vt.object));
        }
    }
    Ok(None)
}

fn synth_provenance() -> Provenance {
    // Spike: real provenance (principals, message) is not yet stored; the layer's
    // native commit metadata is the natural home for it (NOTES.md Q2).
    Provenance {
        principals: Vec::new(),
        inception: Inception::Create,
        committed_at: Timestamp(Arc::from("")),
        message: None,
        previous_revision: None,
    }
}

// ---- object extraction ----------------------------------------------------------

fn obj_value(o: &ObjectType) -> Option<String> {
    match o {
        ObjectType::Value(entry) => Some(typed_entry_to_string(entry)),
        ObjectType::Node(_) => None,
    }
}

fn obj_node(o: &ObjectType) -> Option<String> {
    match o {
        ObjectType::Node(s) => Some(s.clone()),
        ObjectType::Value(_) => None,
    }
}

fn typed_entry_to_string(entry: &TypedDictEntry) -> String {
    // We only ever store xsd:string values, so this is total for our data.
    entry.as_val::<String, String>()
}

// ---- ref-property extraction ----------------------------------------------------

/// Top-level ref-properties → `(k, referent-id)`. A ref value is a **bare** ResourceId
/// `{scope?, id, rev?}` on the wire (BDP §80 — no `{$ref}` wrapper).
///
/// Detection here is an *interim* structural proxy (`as_bare_ref`): the Type, not the value
/// shape, is the real authority on ref-ness — a bare `{id}` is indistinguishable from a
/// record that merely has an `id` field without consulting the declared property schema, and
/// that's fine by design. Post-§76 this one function swaps structural sniffing for a
/// schema lookup; keep ref-detection in this single spot so that stays a one-place change.
fn ref_properties(props: &Bytes) -> Result<Vec<(String, String)>, BdpError> {
    if props.is_empty() {
        return Ok(Vec::new());
    }
    let v: serde_json::Value =
        serde_json::from_slice(props).map_err(|e| BdpError::Unprocessable(format!("properties not JSON: {e}")))?;
    let obj = match v.as_object() {
        Some(o) => o,
        None => return Ok(Vec::new()),
    };
    let mut out = Vec::new();
    for (k, val) in obj {
        if let Some(id) = as_bare_ref(val) {
            out.push((k.clone(), id));
        }
    }
    Ok(out)
}

/// Interim structural proxy for "this property value is a bare ResourceId ref": an object
/// carrying a string `id` whose keys are all in {scope, id, rev}. Returns the referent id.
/// The edge target is the bare `id`; `scope`/`rev` are tolerated in the shape but not yet
/// modeled into the edge. Replaced by a declared-schema lookup post-§76 — do NOT re-add a
/// value-level marker to rescue sniffing (the §76/§80 divergence was exactly that).
fn as_bare_ref(val: &serde_json::Value) -> Option<String> {
    let obj = val.as_object()?;
    let id = obj.get("id")?.as_str()?;
    if obj.keys().all(|k| matches!(k.as_str(), "scope" | "id" | "rev")) {
        Some(id.to_string())
    } else {
        None
    }
}

fn bytes_to_str(b: &Bytes) -> Result<String, BdpError> {
    if b.is_empty() {
        return Ok(String::new());
    }
    std::str::from_utf8(b)
        .map(|s| s.to_string())
        .map_err(|e| BdpError::Unprocessable(format!("non-utf8 json blob: {e}")))
}

// ---- rev <-> layer name ---------------------------------------------------------

fn layer_name_to_rev(name: [u32; 5]) -> String {
    name.iter().map(|w| format!("{w:08x}")).collect()
}

fn rev_to_layer_name(rev: &str) -> Option<[u32; 5]> {
    if rev.len() != 40 {
        return None;
    }
    let mut out = [0u32; 5];
    for (i, slot) in out.iter_mut().enumerate() {
        *slot = u32::from_str_radix(&rev[i * 8..i * 8 + 8], 16).ok()?;
    }
    Some(out)
}

// ---- misc -----------------------------------------------------------------------

fn be(e: io::Error) -> BdpError {
    BdpError::Backend(e.to_string())
}

/// A valid RFC-3339 UTC timestamp, hand-rolled (no date dependency).
fn now_rfc3339() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let days = secs.div_euclid(86_400);
    let tod = secs.rem_euclid(86_400);
    let (h, m, s) = (tod / 3600, (tod % 3600) / 60, tod % 60);
    let (y, mo, d) = civil_from_days(days);
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{m:02}:{s:02}Z")
}

/// Howard Hinnant's days-from-civil, inverted. `z` = days since 1970-01-01.
fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}
