"""Check one controlled, sequential development Export against client bytes.

Independent inputs must include listener scope, run UUID, and every expected
origin-form path/query in order. This checks application evidence, not raw
HTTP framing. Discard the entire trial on server evidence writer errors.
"""
import hashlib
import json
import uuid
from urllib.parse import urlsplit


def digest(data):
    return hashlib.sha256(data).hexdigest()


def verify(data, scope, run, targets, stdout):
    def require(ok):
        if not ok:
            raise ValueError("invalid export evidence")

    def unique(items):
        row = dict(items)
        require(len(row) == len(items))
        return row

    require(data.endswith(b"\n") and str(uuid.UUID(run)) == run)
    rows = [json.loads(line, object_pairs_hook=unique) for line in data.split(b"\n")[:-1]]
    require(targets and stdout and len(rows) == 1 + 4 * len(targets))

    require(targets[-1] == urlsplit(scope).path + "-/export?history=false")
    require(len(set(targets)) == len(targets))

    def event(index, attempt, step, **fields):
        actual = rows[index]
        expected = dict(run=run, attempt=attempt, step=step, **fields)
        require(type(actual) is dict and actual.keys() == expected.keys())
        for key, value in expected.items():
            require(type(actual[key]) is type(value) and actual[key] == value)

    event(0, 0, "open", scope=scope)
    for n, target in enumerate(targets, 1):
        require(target.startswith("/"))
        event(4*n-3, n, "accept")
        event(4*n-2, n, "request", get=True, origin=True, version=True, host=True,
              accept=True, empty=True, target=digest(target.encode("ascii")))
        response = rows[4*n-1]
        require(type(response) is dict)
        size = response.get("bytes")
        require(type(size) is int and size > 0)
        extra = {}
        if n == len(targets):
            require(size == len(stdout))
            extra = dict(export=digest(stdout), length=len(stdout))
        event(4*n-1, n, "prepared", status=200, bytes=size, **extra)
        event(4*n, n, "finish", complete=True)


if __name__ == "__main__":
    scope = "http://127.0.0.1:3000/t/"
    run = str(uuid.uuid4())
    target = "/t/-/export?history=false"
    body = b"test"
    fields = [
        dict(attempt=0, step="open", scope=scope),
        dict(step="accept"),
        dict(step="request", get=True, origin=True, version=True, host=True, accept=True,
             empty=True, target=digest(target.encode())),
        dict(step="prepared", status=200, bytes=4, length=4, export=digest(body)),
        dict(step="finish", complete=True),
    ]
    lines = [json.dumps({"attempt": 1, "run": run, **item}).encode() + b"\n" for item in fields]
    good = b"".join(lines)
    verify(good, scope, run, [target], body)
    for bad in [
        good[:-1], good + lines[1], good + b"".join(lines[1:]), b"".join(lines[:-1]),
        good.replace(b'"get": true', b'"get": true, "get": true'),
        good.replace(b'"get": true', b'"get": 1'),
        good.replace(b'"attempt": 1', b'"attempt": true'),
        good.replace(b'"status": 200', b'"status": 200.0'),
        good.replace(b'"complete": true', b'"complete": false'),
        good.replace(digest(body).encode(), digest(b"else").encode()),
    ]:
        try:
            verify(bad, scope, run, [target], body)
        except ValueError:
            continue
        raise AssertionError("accepted malformed trial")
