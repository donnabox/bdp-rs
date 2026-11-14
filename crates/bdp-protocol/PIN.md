# Spec pin — bdp-protocol builds against this exact SHA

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
