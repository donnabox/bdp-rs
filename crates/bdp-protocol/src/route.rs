//! Routing for the BDP HTTP binding, v0.2.3 (core.lumen Appendix D.1).
//!
//! THE SPIKE'S RECOMMENDATION WAS REJECTED, and this file is the rewrite. The earlier prototype
//! compared a `:verb` custom-method suffix against a `/verb` sub-path and recommended `:verb`,
//! because a sub-path verb is ambiguous with a resource id (`GET /export` could be `get` of a
//! resource whose id is `export`). 0.2.3 rules for neither: actions ride an explicit ACTION FENCE,
//! a bare `-` segment separating the resource id (left) from the action (right). The spec's reasons
//! are better than the spike's: an id is a free, slash-bearing string, a `:` carries URL-reference
//! scheme ambiguity, and real-world ids already contain colons.
//!
//! The three parts of the URL space:
//!   * an ID SPACE — a resource is `/{id}`, `{id}` a free string that may contain `/`.
//!   * NOUN ROOTS — `/sys/*` are in-band system RESOURCES (get-addressable beads: `/sys/changes`,
//!     `/sys/capabilities`, `/sys/aliases/*`); `/bdp/*` are the protocol's own fixed routes.
//!   * the ACTION FENCE `/-/` — `/{id}/-/revisions`, `/{opPath}/-/call`,
//!     `/{asyncResultId}/-/cancel`, and the changefeed primitives `/{channel}/-/pull`,
//!     `/{channel}/-/push` (gastownhall/bdp#649 moved these off the bare `/{channel}` onto the
//!     fence); at the scope root the left side is empty, giving `/-/enumerate`, `/-/create`, `/-/export`,
//!     `/-/import`.
//!
//! The PARSE RULE is normative and this module implements it exactly: match the fence on the RAW
//! path (PRE-decode) as the LAST `/-/`, then validate the right side against a CLOSED, fence-free
//! action set — an unknown action is a 404, never a resource read. Because the match is pre-decode,
//! a percent-encoded `%2D` segment can never forge a fence; an id segment that is a bare `-` is
//! therefore unrepresentable, and a write minting one is refused (see [`id_segment_is_bare_fence`]).

/// A resolved route.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Route {
    // ---- discovery floor (fixed, well-known paths a client MAY hardcode) ----
    ServiceDescriptor, // GET /
    Capabilities,      // GET /sys/capabilities
    OpenApi,           // GET /bdp/openapi

    // ---- the ID space ----
    Get(String),       // GET    /{id}
    Put(String),       // PUT    /{id}
    Patch(String),     // PATCH  /{id}
    Delete(String),    // DELETE /{id}
    Revisions(String), // GET    /{id}/-/revisions

    // ---- the changefeed channel ----
    /// `GET /sys/changes` — a `get` of the changefeed's own descriptor bead (`rep<Channel>`). The
    /// bare channel path is the RESOURCE, not its feed (gastownhall/bdp#649).
    ChangefeedDescriptor,
    /// `GET /{channel}/-/pull`. Carries the channel so an absent one 404s and a RETIRED one 410s
    /// (the 2026-11-26 channel ruling), which only resolving the id can tell apart.
    Pull(String),
    Push, // POST /sys/changes/-/push

    // ---- scope-level actions (empty left side of the fence) ----
    Create, // POST /-/create
    List,   // GET  /-/enumerate
    Export, // GET  /-/export
    Import, // POST /-/import

    // ---- operations ----
    Call(String),   // POST /{opPath}/-/call
    Cancel(String), // POST /{asyncResultId}/-/cancel

    // ---- the OPTIONAL advertised body-form spill (D.3/D.4) ----
    /// `POST /{id}/-/{put|patch|delete}` — an over-budget guard spilled into an `Envelope`.
    SpillWrite { id: String, op: SpillOp },
    /// `POST /-/enumerate` / `POST /{id}/-/show` — an over-budget read re-sent as a body-form.
    SpillList,
    SpillGet(String),

    /// The path matched no route. The caller answers 404 — including for an unknown action to the
    /// right of the fence, which must NOT fall back to reading a resource by that name.
    Unroutable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpillOp {
    Put,
    Patch,
    Delete,
}

/// The fence: a bare `-` path segment.
const FENCE: &str = "/-/";

/// The one changefeed channel this binding serves. `pull`/`push` on the fence are the channel
/// primitives, and `{channel}` is the resource on the LEFT of the fence; this binding has exactly
/// one such channel, so a fenced `pull`/`push` on any other left side is unroutable (404), not a
/// pull of this feed under a different name. Shared with the bare `/sys/changes` descriptor arm so
/// the channel's resource and its feed name the same id.
pub(crate) const CHANGEFEED_CHANNEL: &str = "sys/changes";

/// The CLOSED action set to the right of the fence. Fence-free by construction, and closed so an
/// unrecognized action 404s instead of being read as part of an id.
const ACTIONS: &[&str] = &[
    "revisions", "call", "cancel", "create", "enumerate", "export", "import", "show", "put", "patch",
    "delete", "pull", "push",
];

/// Parse `(method, raw_path)` into a route. `raw_path` is the request target's path component
/// BEFORE percent-decoding, with no query string — the fence match is normatively pre-decode, so
/// passing an already-decoded path here would let `%2D` forge a fence.
pub fn parse(method: &str, raw_path: &str) -> Route {
    // 1) The fence, matched on the RAW path as the LAST `/-/`.
    if let Some(at) = raw_path.rfind(FENCE) {
        let (left_raw, action) = (&raw_path[..at], &raw_path[at + FENCE.len()..]);
        // A fence-free, closed action set: anything else is a 404, never a resource read.
        if !ACTIONS.contains(&action) {
            return Route::Unroutable;
        }
        let left = crate::http::pct_decode(left_raw.trim_start_matches('/'));
        return parse_action(method, &left, action);
    }

    // 2) No fence: a noun root or the id space.
    let decoded = crate::http::pct_decode(raw_path);
    let p = decoded.trim_start_matches('/');

    if p.is_empty() {
        // `GET /` is the service descriptor. The scope root takes no other method: creating is
        // `POST /-/create`, enumerating is `GET /-/enumerate`.
        return if method == "GET" { Route::ServiceDescriptor } else { Route::Unroutable };
    }

    match (method, p) {
        // The `/sys` and `/bdp` noun roots, which are reserved first path segments.
        ("GET", "sys/capabilities") => return Route::Capabilities,
        ("GET", "bdp/openapi") => return Route::OpenApi,
        _ => {}
    }
    // The bare changefeed path is a `get` of the channel's DESCRIPTOR (`rep<Channel>`), not its
    // feed: #649 moved pull/push onto the fence, which leaves `/{channel}` an ordinary id. The
    // binding answers it (the stores hold no descriptor), so it gets its own route. Any other
    // method falls through to the id space below like every other id under the reserved root.
    if p == CHANGEFEED_CHANNEL && method == "GET" {
        return Route::ChangefeedDescriptor;
    }
    // `/bdp/*` holds static artifacts only — nothing else under it is a resource.
    if p == "bdp" || p.starts_with("bdp/") {
        return Route::Unroutable;
    }

    // The id space. `{id}` is free and may contain `/`, so everything left is an id.
    match method {
        "GET" => Route::Get(p.to_string()),
        "PUT" => Route::Put(p.to_string()),
        "PATCH" => Route::Patch(p.to_string()),
        "DELETE" => Route::Delete(p.to_string()),
        _ => Route::Unroutable,
    }
}

fn parse_action(method: &str, left: &str, action: &str) -> Route {
    // Scope-level actions have an EMPTY left side (`/-/enumerate`).
    if left.is_empty() {
        return match (method, action) {
            ("POST", "create") => Route::Create,
            ("GET", "enumerate") => Route::List,
            ("POST", "enumerate") => Route::SpillList, // the advertised body-form read
            ("GET", "export") => Route::Export,
            ("POST", "import") => Route::Import,
            _ => Route::Unroutable,
        };
    }
    // The changefeed primitives ride the fence with the CHANNEL on the left (#649). `pull` carries
    // its channel to the server, which serves the changefeed and answers 404/410 for any other id
    // (it must resolve the id to tell absent from retired). `push` is not offered by this binding,
    // so it routes only for the changefeed, where it declines 405; elsewhere it is a 404.
    match (method, action) {
        ("GET", "pull") => return Route::Pull(left.to_string()),
        ("POST", "push") if left == CHANGEFEED_CHANNEL => return Route::Push,
        _ => {}
    }
    // Resource-level actions carry the id on the left.
    match (method, action) {
        ("GET", "revisions") => Route::Revisions(left.to_string()),
        ("POST", "call") => Route::Call(left.to_string()),
        ("POST", "cancel") => Route::Cancel(left.to_string()),
        // The OPTIONAL, advertised body-form spill for an over-budget guard or read.
        ("POST", "show") => Route::SpillGet(left.to_string()),
        ("POST", "put") => Route::SpillWrite { id: left.to_string(), op: SpillOp::Put },
        ("POST", "patch") => Route::SpillWrite { id: left.to_string(), op: SpillOp::Patch },
        ("POST", "delete") => Route::SpillWrite { id: left.to_string(), op: SpillOp::Delete },
        _ => Route::Unroutable,
    }
}

/// Does `id` contain a segment that is a bare `-`? Such an id cannot be addressed: a bare `-`
/// segment IS the fence, and the fence is matched pre-decode, so `%2D` would not round-trip as an
/// id either. A write minting one is refused rather than silently stored unreachable.
pub fn id_segment_is_bare_fence(id: &str) -> bool {
    id.split('/').any(|seg| seg == "-")
}

/// Build the request target for a resource id, percent-encoding each segment but KEEPING the `/`
/// separators — `{id}` is a slash-bearing string, so its slashes are path structure.
pub fn id_target(id: &str) -> String {
    let encoded: Vec<String> = id.split('/').map(crate::http::pct_encode).collect();
    format!("/{}", encoded.join("/"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_fence_carries_actions_at_both_levels() {
        assert_eq!(parse("POST", "/-/create"), Route::Create);
        assert_eq!(parse("GET", "/-/enumerate"), Route::List);
        // `list` is retired, so the old action names nothing.
        assert_eq!(parse("GET", "/-/list"), Route::Unroutable);
        assert_eq!(parse("GET", "/-/export"), Route::Export);
        assert_eq!(parse("POST", "/-/import"), Route::Import);
        assert_eq!(parse("GET", "/note-1/-/revisions"), Route::Revisions("note-1".into()));
        assert_eq!(parse("POST", "/ops/rollup/-/call"), Route::Call("ops/rollup".into()));
        assert_eq!(parse("POST", "/async-7/-/cancel"), Route::Cancel("async-7".into()));
    }

    #[test]
    fn an_id_may_contain_slashes_and_the_verbs_name() {
        // The ambiguity that killed the sub-path convention is gone: `export` is a reachable id,
        // because an action only ever appears to the RIGHT of the fence.
        assert_eq!(parse("GET", "/export"), Route::Get("export".into()));
        assert_eq!(parse("GET", "/list"), Route::Get("list".into()));
        assert_eq!(parse("GET", "/issue/task/42"), Route::Get("issue/task/42".into()));
        assert_eq!(parse("DELETE", "/a/b/c"), Route::Delete("a/b/c".into()));
        // ...and an id containing a colon is unremarkable, which `:verb` could not promise.
        assert_eq!(parse("GET", "/urn:x:1"), Route::Get("urn:x:1".into()));
    }

    #[test]
    fn the_last_fence_wins_so_an_id_may_contain_one_in_encoded_form() {
        // LAST `/-/`: an id whose own text contains the action-looking tail still routes by the
        // final fence.
        assert_eq!(
            parse("GET", "/a/-/revisions/-/revisions"),
            Route::Revisions("a/-/revisions".into())
        );
    }

    #[test]
    fn an_unknown_action_is_a_404_never_a_resource_read() {
        // The closed action set is what stops `/{id}/-/whatever` from degrading into a `get`.
        assert_eq!(parse("GET", "/note-1/-/bogus"), Route::Unroutable);
        assert_eq!(parse("GET", "/-/bogus"), Route::Unroutable);
        // Right action, wrong method: also unroutable, not a fallback read.
        assert_eq!(parse("DELETE", "/-/enumerate"), Route::Unroutable);
        assert_eq!(parse("PUT", "/note-1/-/revisions"), Route::Unroutable);
    }

    #[test]
    fn pct_encoded_hyphen_cannot_forge_the_fence() {
        // The fence is matched PRE-decode, so `%2D` is just a character in an id — it never becomes
        // a fence. (Were the match post-decode, this would route as `Revisions("a")`.)
        assert_eq!(parse("GET", "/a/%2D/revisions"), Route::Get("a/-/revisions".into()));
        // And a bare `-` segment in an id is refused at the write, since it is unaddressable.
        assert!(id_segment_is_bare_fence("a/-/b"));
        assert!(id_segment_is_bare_fence("-"));
        assert!(!id_segment_is_bare_fence("a/-b/c"));
        assert!(!id_segment_is_bare_fence("note-1"));
    }

    #[test]
    fn the_changefeed_rides_the_fence_and_its_bare_path_is_the_descriptor() {
        // #649 moved pull/push onto the fence with the CHANNEL on the left.
        assert_eq!(parse("GET", "/sys/changes/-/pull"), Route::Pull("sys/changes".into()));
        assert_eq!(parse("POST", "/sys/changes/-/push"), Route::Push);
        // The bare channel path is the channel RESOURCE: GET reads its descriptor, and POST is
        // no route at all (there is no `POST /{id}`).
        assert_eq!(parse("GET", "/sys/changes"), Route::ChangefeedDescriptor);
        assert_eq!(parse("POST", "/sys/changes"), Route::Unroutable);
        // pull carries ANY channel to the server, which resolves it (absent 404, retired 410) and
        // never reads this feed under a different name; push is closed to the changefeed.
        assert_eq!(parse("GET", "/other/-/pull"), Route::Pull("other".into()));
        assert_eq!(parse("POST", "/other/-/push"), Route::Unroutable);
        // Wrong direction on the fence is unroutable, not a fallback.
        assert_eq!(parse("POST", "/sys/changes/-/pull"), Route::Unroutable);
        assert_eq!(parse("GET", "/sys/changes/-/push"), Route::Unroutable);
        // Empty left side: there is no scope-level pull/push.
        assert_eq!(parse("GET", "/-/pull"), Route::Unroutable);
        assert_eq!(parse("POST", "/-/push"), Route::Unroutable);
    }

    #[test]
    fn discovery_paths_are_fixed_and_load_bearing() {
        assert_eq!(parse("GET", "/"), Route::ServiceDescriptor);
        assert_eq!(parse("GET", "/sys/capabilities"), Route::Capabilities);
        assert_eq!(parse("GET", "/bdp/openapi"), Route::OpenApi);
        // The changefeed is a `/sys` RESOURCE: a bare GET reads its descriptor; its feed is on the
        // fence (`/sys/changes/-/pull`).
        assert_eq!(parse("GET", "/sys/changes"), Route::ChangefeedDescriptor);
        // `/bdp/*` is static artifacts only.
        assert_eq!(parse("GET", "/bdp/anything-else"), Route::Unroutable);
        // A `/sys` bead that is not a well-known route is still an ordinary resource read.
        assert_eq!(parse("GET", "/sys/aliases/nickname"), Route::Get("sys/aliases/nickname".into()));
    }

    #[test]
    fn the_body_form_spill_rides_the_fence_too() {
        assert_eq!(
            parse("POST", "/note-1/-/put"),
            Route::SpillWrite { id: "note-1".into(), op: SpillOp::Put }
        );
        assert_eq!(
            parse("POST", "/note-1/-/delete"),
            Route::SpillWrite { id: "note-1".into(), op: SpillOp::Delete }
        );
        assert_eq!(parse("POST", "/note-1/-/show"), Route::SpillGet("note-1".into()));
        assert_eq!(parse("POST", "/-/enumerate"), Route::SpillList);
    }

    #[test]
    fn id_target_encodes_segments_but_keeps_the_structure() {
        assert_eq!(id_target("issue/task/42"), "/issue/task/42");
        assert_eq!(id_target("urn:x:1"), "/urn%3Ax%3A1");
        assert_eq!(id_target("with space"), "/with%20space");
        // Round-trips through the parser.
        assert_eq!(parse("GET", &id_target("a b/c:d")), Route::Get("a b/c:d".into()));
    }
}
