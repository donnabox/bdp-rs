# Git repositories

Open a local repository at its root. The scope indexes the committed tree
and first-parent history of HEAD once, at startup. It never checks out files.
Stage and working tree edits stay private. Restart to pick up a new commit.
Only serve repositories whose entire committed history may be read by the
audience, including deleted files. The example binds to loopback.

```sh
bdp serve --store "rust:git:$PWD" --bind 127.0.0.1:47400
# In a second shell
export BDP_REMOTE=http://127.0.0.1:47400
bdp reflect
bdp show sys/packages/git/File
bdp list -n 5
bdp show files/README.md
bdp versions files/README.md
```

## File

```lumen!
module git {
  type File = {
    path: string,
    object: string,
    mode: string,
    size?: integer,
    available?: bool,
    encoding?: string,
    content?: string,
    pathEncoding?: string,
  }
}
```

A BDP ID is `files/` followed by the UTF-8 repository-relative path.
A non-UTF-8 path uses `bytes/` followed by unpadded base64url and sets
`pathEncoding` to `base64url`. This separation keeps `sys/` available for
the service catalog. The mode is Git's six-digit octal spelling. The
object is the blob hash, or the gitlink commit for a submodule. Gitlinks
have no inline content. In a partial clone a missing blob reports `available: false`
with no size or content. Reads never fetch from a remote. Symlink content is the link text. The service
never follows a link or runs a checkout filter. Content is UTF-8 when
valid and standard base64 otherwise. Size counts original bytes.

## Identity and history

Each path revision names the full commit hash that changed that entry.
An unrelated commit does not mint a revision. A merge contributes its
net change relative to the first parent. Renames retire one path and
introduce another. Deletion produces a pinned tombstone with a null
body. An unpinned deleted path is absent and may be reused. History
runs oldest first and includes tombstones. Keep the indexed objects
available locally while serving. A shallow clone has only local history.

The read-only scope advertises get, list and revisions. The HTTP binding
projects show, list, count and versions through reflection. A historical
read uses the ID and rev returned by versions.

```sh
bdp call sys/packages/stdlib/show --arg-json 'refs=[{"id":"files/README.md","rev":"FULL_COMMIT_HASH"}]'
```

The server indexes path changes in memory and reads full blobs on demand
through one local Git batch process. List responses can include large
amounts of content. Use a small repository for a first trial.
