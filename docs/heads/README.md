# BDP heads over external issue trackers

A **head** is a BDP scope that fronts an external system, tunnelling that system's operations
through the BDP protocol. The beads `rust:v0` head (crate `bdp-v0`, docs under `docs/bridge/`)
is the first one: it speaks BDP over bd's v0 HTTP surface.

This directory holds the **initial surface definitions** for two more heads:

| head | external contract | scope scheme (proposed) | crate (Shelly's to create) |
|---|---|---|---|
| [`github-issues/`](github-issues/issues.lumen.md) | GitHub REST Issues API (`2022-11-28`) | `rust:github:<owner>/<repo>` | `bdp-github` |
| [`jira-issues/`](jira-issues/issues.lumen.md) | Jira Cloud REST API v3 | `rust:jira:<site>[/<project>]` | `bdp-jira` |

## What these files are

Each `issues.lumen.md` is a **literate `.lumen.md`** surface written in the induced style of
`docs/bridge/induced-v0/issues.lumen`: it models **only the protocol surface** the head exposes
(representations, operations, their parameters and outcomes), named with the **external
contract's own names**, never our internal pack names. It does **not** describe how the head
stores or caches anything.

They are **initial, hand-authored drafts** — the as-built *oracle* for each head, following the
same *induced → enhanced → idealized* method the v0 bridge uses. They are deliberately a
STARTING POINT: the core issue surface (the hello-world slice plus CRUD and comments), not the
whole contract. Each file's final section lists what is deferred and what to verify against the
live API.

## Ownership

**Shelly owns and implements both heads.** These drafts are Rachel's bootstrap so implementation
can start immediately; placement, file split, naming and the crate layout are Shelly's to
finalize.

## The mechanical path to a complete surface

Both GitHub and Jira publish OpenAPI descriptions. Once the hand-authored oracle here is agreed,
the rest of each surface can be **induced mechanically** from the vendor OpenAPI with
`scripts/openapi-to-lumen.py` (the reverse translator), then cross-checked against this oracle —
exactly the v0 method (`docs/bridge/06-openapi-to-lumen-brief.md`). The hand-authored file stays
the comparison oracle; do not hand-edit it to match a raw induction.
