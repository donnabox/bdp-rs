// The operation table for the `rust:github` head, HAND-AUTHORED from the surface oracle at
// `docs/heads/github-issues/issues.lumen.md` (§1–§3). It is NOT machine-generated: unlike
// `bdp-v0`, which renders its table from a vendored OpenAPI, this head does not vendor GitHub's
// `github/rest-api-description` — inducing the full surface mechanically is the oracle's §4
// deferral. So this file is the initial slice written by hand, and it moves when the oracle does.
//
// Eight operations, exactly the oracle's §2 callables. Each row carries its BDP mapping (`bdp`):
// the four CRUD operations back the `get`/`list`/`create`/`patch` primitives (and `delete`, which
// lowers to `updateIssue` with `state=closed`), and the four `Bdp::Call` rows are the only ones
// `call github/<operationId>` resolves. `{owner}` and `{repo}` in a path are filled from the
// scope, never from a caller argument; `{issue_number}` is the per-repo issue number.

use crate::{Bdp, Loc, Op, Param, Shape};

pub static OPERATIONS: &[Op] = &[
    Op {
        operation_id: "getIssue",
        method: "GET",
        path: "/repos/{owner}/{repo}/issues/{issue_number}",
        has_body: false,
        bdp: Bdp::Get,
        params: &[
            Param { name: "issue_number", loc: Loc::Path, shape: Shape::Scalar },
        ],
    },
    Op {
        operation_id: "listIssues",
        method: "GET",
        path: "/repos/{owner}/{repo}/issues",
        has_body: false,
        bdp: Bdp::List,
        params: &[
            Param { name: "state", loc: Loc::Query, shape: Shape::Scalar },
            Param { name: "labels", loc: Loc::Query, shape: Shape::Scalar },
            Param { name: "sort", loc: Loc::Query, shape: Shape::Scalar },
            Param { name: "direction", loc: Loc::Query, shape: Shape::Scalar },
            Param { name: "since", loc: Loc::Query, shape: Shape::Scalar },
            Param { name: "milestone", loc: Loc::Query, shape: Shape::Scalar },
            Param { name: "assignee", loc: Loc::Query, shape: Shape::Scalar },
            Param { name: "creator", loc: Loc::Query, shape: Shape::Scalar },
            Param { name: "per_page", loc: Loc::Query, shape: Shape::Scalar },
            Param { name: "page", loc: Loc::Query, shape: Shape::Scalar },
        ],
    },
    Op {
        operation_id: "createIssue",
        method: "POST",
        path: "/repos/{owner}/{repo}/issues",
        has_body: true,
        bdp: Bdp::Create,
        params: &[
            Param { name: "title", loc: Loc::Body, shape: Shape::Scalar },
            Param { name: "body", loc: Loc::Body, shape: Shape::Scalar },
            Param { name: "assignees", loc: Loc::Body, shape: Shape::Array },
            Param { name: "milestone", loc: Loc::Body, shape: Shape::Scalar },
            Param { name: "labels", loc: Loc::Body, shape: Shape::Array },
        ],
    },
    Op {
        operation_id: "updateIssue",
        method: "PATCH",
        path: "/repos/{owner}/{repo}/issues/{issue_number}",
        has_body: true,
        bdp: Bdp::Patch,
        params: &[
            Param { name: "issue_number", loc: Loc::Path, shape: Shape::Scalar },
            Param { name: "title", loc: Loc::Body, shape: Shape::Scalar },
            Param { name: "body", loc: Loc::Body, shape: Shape::Scalar },
            Param { name: "state", loc: Loc::Body, shape: Shape::Scalar },
            Param { name: "state_reason", loc: Loc::Body, shape: Shape::Scalar },
            Param { name: "assignees", loc: Loc::Body, shape: Shape::Array },
            Param { name: "milestone", loc: Loc::Body, shape: Shape::Scalar },
            Param { name: "labels", loc: Loc::Body, shape: Shape::Array },
        ],
    },
    Op {
        operation_id: "createComment",
        method: "POST",
        path: "/repos/{owner}/{repo}/issues/{issue_number}/comments",
        has_body: true,
        bdp: Bdp::Call,
        params: &[
            Param { name: "issue_number", loc: Loc::Path, shape: Shape::Scalar },
            Param { name: "body", loc: Loc::Body, shape: Shape::Scalar },
        ],
    },
    Op {
        operation_id: "listComments",
        method: "GET",
        path: "/repos/{owner}/{repo}/issues/{issue_number}/comments",
        has_body: false,
        bdp: Bdp::Call,
        params: &[
            Param { name: "issue_number", loc: Loc::Path, shape: Shape::Scalar },
            Param { name: "per_page", loc: Loc::Query, shape: Shape::Scalar },
            Param { name: "page", loc: Loc::Query, shape: Shape::Scalar },
        ],
    },
    Op {
        operation_id: "addLabels",
        method: "POST",
        path: "/repos/{owner}/{repo}/issues/{issue_number}/labels",
        has_body: true,
        bdp: Bdp::Call,
        params: &[
            Param { name: "issue_number", loc: Loc::Path, shape: Shape::Scalar },
            Param { name: "labels", loc: Loc::Body, shape: Shape::Array },
        ],
    },
    Op {
        operation_id: "lockIssue",
        method: "PUT",
        path: "/repos/{owner}/{repo}/issues/{issue_number}/lock",
        has_body: true,
        bdp: Bdp::Call,
        params: &[
            Param { name: "issue_number", loc: Loc::Path, shape: Shape::Scalar },
            Param { name: "lock_reason", loc: Loc::Body, shape: Shape::Scalar },
        ],
    },
];
