# Proposal: a distinguished `limit-exceeded` error (absent vs over-limit)

> **SUPERSEDED IN PART, 2026-11-27 (ae703386, PR #460).** This document's membership test is "a
> REJECTION the client fixes by **adjusting** the request" (§1, §5), and on that wording it put the
> advertised-false family — an unadvertised selector, an out-of-vocabulary `list` condition kind, an
> unoffered import mode, a write guard advertised off — at `422 limit-exceeded`. The spec's test is
> **shrinking**, written into D.8 as an explicit MEMBERSHIP TEST by `ea2495c6` (2026-11-26) and
> carried at core.lumen:688, :1552, :2082, :2103-2106. `ae703386` (2026-11-27) then resolved which
> of the two 400-adjacent codes applies, on the fixability axis: an un-offered PRIMITIVE is
> `405 capability-not-supported`; an advertised-false OPTION on an offered primitive is
> `400 invalid-parameter`, because no smaller request succeeds. Two commits, two halves — citing
> `ae703386` for the 422 half is wrong, and this document said so for an hour before Connie
> measured it (`git show ae703386 | grep -c 422` is 0).
>
> What SURVIVES: the case for a distinguished code rather than `501`/`not_implemented` (§2), which
> is the argument this document actually makes and which both commits adopted. What is SUPERSEDED: the
> status and code for that family, and §7's rejection of `400` as "too generic" — written 10 days
> before the clause that gave `invalid-parameter` its own dedicated code and reaction.
>
> Every advertised-false site in this workspace now answers `400 invalid-parameter`. `422` keeps its
> variant and wire mapping for a genuine numeric bound, and has no emitter here (all backends
> advertise `max_batch`/`max_limit`/`window` as `None`).

**For:** Lydia (spec wording). **Status:** **APPROVED by Donna**; rollout timing deferred to Shelly
(fleet manager). The core change (the `BdpError` variant + bdp-protocol wire) is **implemented and
held on branch `cleanroom-protocol`** for a coordinated integration wave (see §6) — it's a breaking
`BdpError` change, held so it doesn't collide with in-flight work. Raised from the bdp-protocol spike
(pin b555931c); nothing here touches the sealed spec or the pin.

## 1. The problem Donna's ruling exposes

Donna ruled conformance semantics: **advertised ⟹ implemented** — a scope answers `not_implemented`
only for a capability it does **not** advertise; and an unsupported primitive must answer
`not_implemented` *specifically*. That tightening exposes a conflation: today `not_implemented` is
made to cover two cases a client must react to **differently**:

- **(a) ABSENT** — the op/capability isn't supported by this scope at all (not advertised). Client
  reaction: *fall back / don't retry this op.*
- **(b) LIMITS EXCEEDED** — the op **is** advertised, but this specific request exceeds that
  capability's advertised limits. Client reaction: *the op exists — adjust the request and retry.*

Conflating them loses the client's decision. (b) examples, all against an **advertised** op:
- a `resolve`/`apply` batch past the advertised `maxBatch` / `maxWrites`;
- a `list` condition kind not in the advertised `conditions` set;
- a `selector` supplied when the advertised cap is `selector:false`;
- a `list` `limit` past the advertised `maxLimit`.

## 2. Recommendation

A **new `BdpError` variant**, not a new `BdpResult` flag.

Rationale — the two cases live in different places *by design*, and should:
- **ABSENT stays a soft envelope flag** (`BdpResult.not_implemented` → HTTP `501`). It is a
  *capability statement* ("I don't do this"), not a failure; it composes and returns a neutral
  result.
- **OVER-LIMIT is a request REJECTION** — the request was understood but refused because it exceeds
  an advertised bound. That is semantically an error (the client sent a too-large / too-rich
  request), so `Err(BdpError::…)` is its home, and it carries a distinct, non-`501` status.

A client then distinguishes the two by the normal `Ok(not_implemented)` vs `Err` split it already
uses, plus a distinct status/code — no new place to look for the common "it didn't run" path.

## 3. Shape (trait side — `bdp-primitives`)

```rust
pub enum BdpError {
    // … existing variants …
    /// The op IS advertised, but this request exceeds that capability's advertised limits.
    /// A REJECTION the client can fix by adjusting the request — distinct from `not_implemented`
    /// (absent) and from `Unprocessable` (semantically malformed, not over-bound).
    LimitExceeded {
        capability: String, // the advertised op, e.g. "apply", "list", "resolve"
        limit: String,      // which bound, e.g. "maxWrites", "conditions", "selector", "maxLimit"
        detail: String,     // human reason, e.g. "120 > 100", "condition kind `containsAny` not advertised"
    },
}
```

Minimal fallback if the structured form is unwanted: `LimitExceeded(String)`, mirroring
`Unprocessable(String)`. The structured form is preferred because it lets a client (or a UI, or a
retry wrapper) see *which* limit to adjust without parsing prose.

## 4. Wire mapping (protocol side — `bdp-protocol`)

| case | `BdpError` / result | HTTP status | problem `code` |
|------|---------------------|-------------|----------------|
| absent | `BdpResult.not_implemented` | `501` | `not-implemented` |
| over-limit | `BdpError::LimitExceeded{..}` | **`422`** | **`limit-exceeded`** |
| (existing) semantic error | `BdpError::Unprocessable` | `422` | `unprocessable` |

- The **real discriminator is the problem `code`** — the spec already keys same-status cases by
  code (e.g. `410` carries both `erased` and `cursor-expired`). `limit-exceeded` is distinct from
  the generic `unprocessable` at the same `422`.
- **Explicitly NOT `501`.** The whole point is that the op exists; `501` would tell the client to
  fall back when it should adjust and retry.
- The structured fields map into the RFC 9457 Problem body as extension members
  (`capability`, `limit`), with `detail` as the standard human field.
- *Optional finer grain, deferred:* a byte-size limit could warrant `413 Content Too Large`. We
  recommend leading with a **single status (`422`)** for a simple client model; `413` can be a
  later refinement if the spec wants size-limits called out separately.

## 5. The conformance rule it encodes

- A scope MUST answer `not_implemented` **only** for a capability it does not advertise.
- A within-limits refusal of an **advertised** op is a **hard FAIL** — it must succeed or return a
  real error, and must NEVER be `not_implemented`/`501`.
- An over-limit request against an advertised op is **legal to refuse**, but MUST carry
  `limit-exceeded` (`422`), never `not_implemented`.

Draft normative wording for Lydia:

> A scope MUST answer `not_implemented` only for a capability it does not advertise. A request that
> an advertised capability cannot satisfy **because it exceeds that capability's advertised limits**
> MUST be refused with `limit-exceeded` (HTTP `422`, problem code `limit-exceeded`), never
> `not_implemented`. A request **within** advertised limits MUST NOT be refused with either
> `not_implemented` or `limit-exceeded`.

## 6. Cost & coordination (why it is not yet implemented)

`BdpError` is a plain (exhaustively-matched) enum, so adding a variant touches every backend's error
mapping and the wire `WireProblem::from_error` — a coordinated breaking change, like the earlier
write-return trim. It also asks each backend to **start producing** `LimitExceeded` when a request
exceeds its advertised caps (a behavior change, since each backend knows its own limits). So:

1. **Donna ruled: APPROVED** (shape = `BdpError` variant; wire = `422` + `limit-exceeded`; the
   hard-fail rule). ✅
2. **DONE (held):** Portia landed the core change — `BdpError::LimitExceeded` + the bdp-protocol wire
   (`WireProblem` `limit-exceeded`/422 with `capability`/`limit` extension members, client decode) +
   tests, on `cleanroom-protocol`. Non-breaking for the backends (they only construct `BdpError`),
   so the whole workspace compiles; it's "breaking" only in that each backend must now learn to
   *emit* it.
3. **Shelly integrates** the doc + code in ONE wave (after dolly's dolt increment-1 lands and
   Connie's finding-4 re-run confirms), then runs the backend wave: pg/fs/terminus/dolt emit
   `LimitExceeded` where they have real advertised limits (e.g. pg's unadvertised `List` conditions,
   `apply` past `maxWrites`), and Connie slots the absent-vs-over-limit distinction into her seam.

## 7. Alternatives considered

- **A `BdpResult` discriminator (flag) instead of an error.** Rejected: over-limit is a rejection of
  a specific request, not a capability statement; modeling it as a soft flag alongside
  `not_implemented` blurs exactly the line Donna wants drawn.
- **Reuse `422`/`Unprocessable` with no new code.** Rejected: it re-conflates — a client can't tell
  "malformed" from "too big for the advertised bound."
- **`400` / `413` as the status.** `400` is too generic to key reactions on; `413` fits only
  size-based limits. A dedicated `code` at `422` covers all limit kinds uniformly (with `413` left
  as an optional later refinement).
