# bd: `bd connect --protocol v0|bdp`

**Code:** donnabox/beads `bridge/integration` (off `upstream-main`), smallest possible payload · **Depends on:** 04 · **Unblocks:** hello-world

## Problem

`bd connect <url>` handshakes over v0 and writes `.beads/http_target.json` (`Target`:
`BaseURL`, `ExpectProjectID`, …) and `metadata.json` `backend: "http"` (`cmd/bd/connect.go`).
Nothing records which protocol to speak, so the store cannot pick 04's dispatcher.

## bd CLI shape

```bash
bd connect http://127.0.0.1:12345 --protocol bdp
bd connect http://127.0.0.1:54321              # --protocol v0, the default
```

## Change

1. `--protocol v0|bdp` (default `v0`) on `bd connect`. Old scripts and existing sidecars keep
   working: an absent value means `v0`.
2. `Target` gains `Protocol`, written to the sidecar and read back when the store opens.
   The store builds the wire client with 04's dispatcher when it says `bdp`.
3. The handshake runs over the chosen protocol (`call v0/getContext` for bdp), with the same
   api-version and project-pin checks.
4. `--json` output adds `"protocol"`. `--clear` is unchanged.
5. A connect that switches protocol on the same URL is not a re-pin. The project pin carries
   over as today.

## Acceptance

- `bd connect http://127.0.0.1:12345 --protocol bdp` succeeds against 01 + 02.
- `bd show <id>` then answers through `call`: `getContext` → `queryIssues` → `getIssue`
  (the corpus `gc-show-current` shape, to be confirmed on the first run).
- `bd create "Hello, world" --id <id>` creates the issue: `getContext` → `getSetting` ×2 →
  `getIssue` → `createIssue` (corpus `gc-create-full` shape, to be confirmed).
- `bd connect <url>` with no `--protocol` is byte-identical in behaviour to today.
