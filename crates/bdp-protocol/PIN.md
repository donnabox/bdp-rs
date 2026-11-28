# Spec pin — bdp-protocol builds against this exact SHA

> **THIS DOCUMENT NO LONGER DESCRIBES THE CODE, measured 2026-11-28. Recorded, not resolved: the
> pin policy is an explicit decision and not mine to take.**
>
> Three incompatible pin claims existed in this crate at once:
>
> | where | value | date |
> |---|---|---|
> | this document | `b555931c`, branch `spec/nolinks` | 2026-11-13 |
> | 11 source headers, a migration and `Cargo.toml` | `aa439827` | 2026-11-23 |
> | what the code actually implements | `ea2495c6`, `ae703386` (PR #460) | 2026-11-26/27 |
>
> The oldest claim is the one asserting "do not track the tip". The hand-written `aa439827` headers
> have been removed rather than re-pinned — re-pinning resets the clock on the same defect, and
> `bdp-rs` is a separate repository from the spec with no drift gate, so nothing here can derive the
> current ref. Provenance now lives at each site as a sha, a PR and a normative line.
>
> Also: "Blessed by Donna" below is UNSOURCED. The fleet commits under one shared account, so an
> author field reads her name for anyone's work; there is no PR, commit or quotation behind that
> phrase. It stays recorded as what the document claimed, not as evidence.
>
> What needs deciding: whether this crate pins at all, and if so to what. Until then the per-site
> citations are the honest answer and this document is history.

**DELIBERATE PIN (do not track the tip).** Re-pin only on an explicit decision.

- Spec: `gastownhall/bdp` @ branch `spec/nolinks`, commit **`b555931c5dd3c81e5a349c815001e851f41ac4b2`**
  ("spec(nolinks): scrub Lumenisms from eval/patch/Expression; add precision principle",
  2026-11-13). Blessed by Donna.
- Local clone of that repo: `/Users/dbox/repos/bdp-spec-mat` (origin
  `github.com/gastownhall/bdp.git`). Read the authoritative text with
  `git -C /Users/dbox/repos/bdp-spec-mat show b555931c:specs/bdp.lumen`.
- Sister line (opaque to us here): `donnabox/lumen` @ `spec/nolinks` — the expression
  language behind `eval` (advertised capability, not base).

## Authoritative wire source = the inline `/// openapi` markers in `specs/bdp.lumen`

NOT `specs/openapi/bdp-v0.1.openapi.json` — that artifact is **stale** (still has `Link`s,
uses all-POST bead endpoints `createBead`/`updateBead`/`deleteBead`, bead-centric pathItems).
It contradicts the nolinks RESTful markers. We build to the markers; the JSON disagreement is
logged in `NOTES.md`.

## Re-pin protocol
If Donna moves the pin: update the SHA above, re-read the markers, and re-run the friction
audit in `NOTES.md` against the new text.
