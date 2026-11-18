//! Revision / history conformance cases — the versioned end of the precision principle. These carry
//! `needs_versioned`, so an `Unversioned` scope (e.g. fs/git) relaxes out (reported as Skip) while a
//! versioned store (postgres, terminus) must honour: pinned write refs, a changing rev per write, and
//! pinned-rev `get` time-travel to a past revision.

use bdp_primitives::{Representation, ResourceId, Scope};
use serde_json::{json, Value};

use crate::caps::{CapKind::*, Requirements};
use crate::case::{Case, Ctx, Outcome};
use crate::subject::Subject;
use crate::BoxFut;

macro_rules! tri {
    ($e:expr) => {
        match $e {
            Ok(v) => v,
            Err(o) => return o,
        }
    };
}

fn need<T>(
    r: Result<bdp_primitives::BdpResult<T>, bdp_primitives::BdpError>,
    op: &str,
) -> Result<T, Outcome> {
    match r {
        Ok(br) if br.not_implemented => Err(Outcome::Fail(format!("{op}: advertised but returned not_implemented"))),
        Ok(br) => br.value.ok_or_else(|| Outcome::Fail(format!("{op}: ok but no value"))),
        Err(e) => Err(Outcome::Fail(format!("{op}: unexpected error {e:?}"))),
    }
}

fn props(rep: &Representation) -> Result<Value, Outcome> {
    match rep {
        Representation::Bead { properties, .. } => {
            serde_json::from_slice(properties.0.as_ref()).map_err(|e| Outcome::Fail(format!("bad json: {e}")))
        }
        _ => Err(Outcome::Fail("expected a Bead".into())),
    }
}

/// A versioned scope returns a PINNED write ref (rev = the minted revision).
fn write_returns_pinned_ref<'a>(s: &'a dyn Subject, ctx: &'a Ctx) -> BoxFut<'a, Outcome> {
    Box::pin(async move {
        let rid = ctx.rid("pin");
        let w = tri!(need(s.put(rid, ctx.body("issue", json!({"v": 1}), json!({}))).await, "put"));
        if w.rev.is_some() {
            Outcome::Pass
        } else {
            Outcome::Fail("versioned scope returned an UNPINNED write ref (rev=None)".into())
        }
    })
}

/// Each write mints a NEW revision — two puts to the same id yield different revs.
fn rev_changes_on_write<'a>(s: &'a dyn Subject, ctx: &'a Ctx) -> BoxFut<'a, Outcome> {
    Box::pin(async move {
        let rid = ctx.rid("bump");
        let w1 = tri!(need(s.put(rid.clone(), ctx.body("issue", json!({"v": 1}), json!({}))).await, "put#1"));
        let w2 = tri!(need(s.put(rid.clone(), ctx.body("issue", json!({"v": 2}), json!({}))).await, "put#2"));
        match (w1.rev, w2.rev) {
            (Some(r1), Some(r2)) if r1 != r2 => Outcome::Pass,
            (Some(_), Some(_)) => Outcome::Fail("a second write reused the same rev".into()),
            _ => Outcome::Fail("a versioned write returned no rev".into()),
        }
    })
}

/// Pinned-rev `get` time-travels: after overwriting a resource, a get pinned at the FIRST rev still
/// reads the old state, while a head get reads the new state.
fn pinned_get_time_travel<'a>(s: &'a dyn Subject, ctx: &'a Ctx) -> BoxFut<'a, Outcome> {
    Box::pin(async move {
        let rid = ctx.rid("tt");
        let w1 = tri!(need(s.put(rid.clone(), ctx.body("issue", json!({"v": "one"}), json!({}))).await, "put v1"));
        let rev1 = match w1.rev {
            Some(r) => r,
            None => return Outcome::Fail("versioned put returned no rev".into()),
        };
        tri!(need(s.put(rid.clone(), ctx.body("issue", json!({"v": "two"}), json!({}))).await, "put v2"));

        // head reads the new state
        let head = tri!(need(s.get(&rid, None).await, "get head"));
        tri!(eq(&tri!(props(&head)), &json!({"v": "two"}), "head state"));

        // pinned at rev1 reads the old state
        let pinned = ResourceId::pinned(Scope::This, rid.id.clone(), rev1);
        let old = tri!(need(s.get(&pinned, None).await, "get pinned@rev1"));
        tri!(eq(&tri!(props(&old)), &json!({"v": "one"}), "time-travelled state"));
        Outcome::Pass
    })
}

fn eq(got: &Value, want: &Value, what: &str) -> Result<(), Outcome> {
    if got == want {
        Ok(())
    } else {
        Err(Outcome::Fail(format!("{what}: expected {want}, got {got}")))
    }
}

pub fn cases() -> Vec<Case> {
    vec![
        Case {
            id: "revision/write-returns-pinned-ref",
            requires: Requirements::new(&[Put]).versioned(),
            run: write_returns_pinned_ref,
        },
        Case {
            id: "revision/rev-changes-on-write",
            requires: Requirements::new(&[Put]).versioned(),
            run: rev_changes_on_write,
        },
        Case {
            id: "revision/pinned-get-time-travel",
            requires: Requirements::new(&[Put, Get]).versioned(),
            run: pinned_get_time_travel,
        },
    ]
}
