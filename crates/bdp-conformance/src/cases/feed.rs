//! Reading the changefeed through whichever surface the subject advertises.
//!
//! ONE FEED, TWO ADVERTISED NAMES. rc2 closed `CoreCapabilities` to eleven fields and `changes` is
//! not among them, because reading `/sys/changes` IS `pull` (core.lumen#pull: "Read a Channel — the
//! changefeed (well-known `/sys/changes`) or a declared stream"). So the wire advertises the feed as
//! `pull` while the trait keeps `Changes` — a mapping, like `if_match` serializing as `ifRevision`,
//! not a vocabulary unification. A Direct subject therefore advertises `Changes` and a
//! protocol-wrapped one advertises `Pull`, and the same feed is readable either way.
//!
//! WHY THIS MODULE EXISTS RATHER THAN A SECOND SET OF CASES. Three behavioural changefeed cases
//! gated on `[Changes, …]`. After the remap they went from 9 PASS to 3 pass + 6 skip — eighteen
//! rows left the exercised register while the suite still read `0 fail`, because a case that stops
//! ASKING cannot fail. Duplicating the cases per surface would double the authoring and let the two
//! copies drift; gating on `Changes` OR `Pull` and reading through whichever is advertised keeps one
//! assertion and one obligation.

use bdp_primitives::{ChangeOp, Id, Page, ResourceId, Scope, CHANGEFEED_ID};

use crate::caps::{CapKind, CapSet};
use crate::case::Outcome;
use crate::subject::Subject;

/// The three facts the behavioural changefeed cases assert on, normalized across both surfaces.
///
/// NOT A `ChangeEvent`. `bdp_primitives::ChangeEvent` carries no `Deserialize`, and the `pull` path
/// hands back opaque `RawJson`, so there is nothing to decode into. These are exactly the fields
/// the three cases read and no more — widening it would invite assertions one of the two paths
/// cannot support.
pub(crate) struct FeedEvent {
    pub id: Id,
    pub op: ChangeOp,
    pub ordinal: u64,
}

/// Read the changefeed, choosing the surface from what the subject ADVERTISES.
///
/// `Changes` is preferred where advertised, because it is typed: the trait returns `ChangeEvent`
/// and nothing has to be parsed. The `pull` path exists for subjects that advertise only the wire
/// name.
pub(crate) async fn read_changefeed(s: &dyn Subject) -> Result<Vec<FeedEvent>, Outcome> {
    let caps = CapSet::from_caps(&s.capabilities(), &s.scope_capabilities());

    if caps.has(CapKind::Changes) {
        return match s.changes(Page::default(), None, None).await {
            Ok(br) if br.not_implemented => {
                Err(Outcome::Fail("changes: advertised but returned not_implemented".into()))
            }
            Ok(br) => match br.value {
                Some(evs) => Ok(evs
                    .iter()
                    .map(|e| FeedEvent {
                        id: e.subject.id.clone(),
                        op: e.op,
                        ordinal: e.ordinal.0,
                    })
                    .collect()),
                None => Err(Outcome::Fail("changes: ok but no value".into())),
            },
            Err(e) => Err(Outcome::Fail(format!("changes faulted: {e:?}"))),
        };
    }

    if !caps.has(CapKind::Pull) {
        return Err(Outcome::Fail(
            "read_changefeed called on a subject advertising neither Changes nor Pull; the case \
             should have been gated off by `any_of`"
                .into(),
        ));
    }

    let channel = ResourceId::head(Scope::This, Id(CHANGEFEED_ID.into()));
    let raw = match s.pull(&channel, Page::default(), None, None).await {
        Ok(br) if br.not_implemented => {
            return Err(Outcome::Fail(
                "pull: advertised but returned not_implemented for the changefeed".into(),
            ))
        }
        Ok(br) => match br.value {
            Some(v) => v,
            None => return Err(Outcome::Fail("pull: ok but no value".into())),
        },
        Err(e) => return Err(Outcome::Fail(format!("pull of the changefeed faulted: {e:?}"))),
    };

    // THE FIELD NAMES AND THE `op` SPELLINGS ARE READ FROM `bdp-protocol`'s `WireChangeEvent` and
    // its `op_to_str`, NOT GUESSED: `ordinal`, `subject.id`, and `created`/`updated`/`deleted`.
    // Three times today a hand-written wire shape cost a run, and each failure presented as a
    // defect in the thing under test rather than in the JSON.
    //
    // THE COUPLING IS REAL AND IS WHY AN UNKNOWN `op` FAILS LOUDLY. Those spellings live in another
    // crate under a single-writer line, so this cannot share the function. If they change, the
    // branch below reports the raw string instead of quietly classifying it as "not a create" — a
    // silent default here would turn a wire change into a passing case that asserts nothing.
    let mut out = Vec::with_capacity(raw.len());
    for (i, item) in raw.iter().enumerate() {
        let v: serde_json::Value = serde_json::from_slice(item.0.as_ref())
            .map_err(|e| Outcome::Fail(format!("pull item {i} is not JSON: {e}")))?;
        let ordinal = v
            .get("ordinal")
            .and_then(|o| o.as_u64())
            .ok_or_else(|| Outcome::Fail(format!("pull item {i} has no numeric `ordinal`: {v}")))?;
        let id = v
            .get("subject")
            .and_then(|s| s.get("id"))
            .and_then(|i| i.as_str())
            .ok_or_else(|| Outcome::Fail(format!("pull item {i} has no `subject.id`: {v}")))?;
        let op_str = v
            .get("op")
            .and_then(|o| o.as_str())
            .ok_or_else(|| Outcome::Fail(format!("pull item {i} has no `op`: {v}")))?;
        let op = match op_str {
            "created" => ChangeOp::Create,
            "updated" => ChangeOp::Update,
            "deleted" => ChangeOp::Delete,
            other => {
                return Err(Outcome::Fail(format!(
                    "pull item {i} carries op `{other}`, which is none of created/updated/deleted. \
                     Those spellings come from `bdp-protocol`'s `op_to_str`; if they changed, this \
                     reader must change with them rather than treating an unknown op as a non-write"
                )))
            }
        };
        out.push(FeedEvent { id: Id(id.into()), op, ordinal });
    }
    Ok(out)
}
