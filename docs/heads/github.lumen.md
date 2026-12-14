# GitHub Issues · one repository

A connection fixes the repository owner and name. GitHub allocates one
number sequence for issues and pull requests in that repository. That
number, rendered as a decimal string, is the BDP resource id. The numeric
`id` inside the body is GitHub's database id and serves a different purpose.

## Issue and PullRequest

The Issues REST endpoint returns both shapes. The presence of
`pull_request` selects the `github/PullRequest` BeadType, otherwise the row
is a `github/Issue`. Their instance paths are `github/pull-request` and
`github/issue`. Both records are open. The fields below are the shared
reading surface and the adapter preserves additional REST properties.

```lumen!
module github {
  type Issue = {
    id: integer,
    number: integer,
    title: string,
    state: string,
    body: string | null,
    html_url: string,
    created_at: string,
    updated_at: string,
  }

  type PullRequest = {
    id: integer,
    number: integer,
    title: string,
    state: string,
    body: string | null,
    html_url: string,
    created_at: string,
    updated_at: string,
    pull_request: { url: string },
  }

  fn getIssue(issue_number: integer) -> Issue | PullRequest
}
```

## getIssue

`bdp get-issue 885` invokes `sys/packages/github/getIssue` with a positive
integer. It reads `GET /repos/{owner}/{repo}/issues/{issue_number}` and
returns the REST body. A closed issue is still readable by number.
`bdp show 885` returns the same body inside a BDP resource.

## List and count

`GET /repos/{owner}/{repo}/issues` lists open rows. The adapter follows
the next page in the Link header. The binding composes `stdlib/list` and
`stdlib/count` over these rows. Counts include open pull requests.
A list limit bounds the output page and can still require several requests.

## Deferred / verify

The playground supports reads only. It has no mutation, history, or
comment operations. Verify the distinction between a closed issue and an
unknown number, and check the two BeadTypes against a mixed page.
