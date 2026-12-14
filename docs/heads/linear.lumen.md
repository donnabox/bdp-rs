# Linear · one team

A Linear connection selects one team. The service resolves its name or key
to a team UUID once, then uses that UUID for every page and checks it again
on every lookup. An issue from another team looks missing.

## Issue

`linear/Issue` is the BeadType. Its instances have type `linear/issue`. The
resource id is the immutable issue UUID. Use the shorter `identifier` for
display and for interactive lookups. If an issue moves, the identifier
can change. The body keeps Linear's field names, including the distinction
between an unassigned issue and an assignee with a name.

```lumen!
module linear {
  type Issue = {
    id: string,
    identifier: string,
    title: string,
    description: string | null,
    url: string,
    createdAt: string,
    updatedAt: string,
    priority: number,
    state: { name: string },
    assignee: { name: string } | null,
    team: { id: string },
  }

  fn issue(id: string) -> Issue
}
```

## issue

`bdp issue BDP-1` calls the Operation at `sys/packages/linear/issue`.
The single positional argument is Linear's GraphQL `issue(id: ...)` input,
either a UUID or an identifier. The result is the selected issue body.
Use `bdp show BDP-1` for the BDP resource envelope and missing-reference list.

## List and count

The service reads `team(id: ...).issues(first: ..., after: ...)` in pages of
at most 50. It follows `pageInfo.endCursor` while `hasNextPage` is true.
The binding composes `stdlib/list` and `stdlib/count` over these pages.
`bdp count --group-by state.name` groups by workflow state. A list limit
bounds the returned page, while the binding can still scan the whole team.

## Deferred / verify

This read-only projection has no revision history or write guards.
Check pagination with a team of more than 50 issues and check that moving
an issue out of the team makes both forms of lookup fail.
