"""Exercise ordinary saved journal reads against a declaring HTTP service."""
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
import os
import subprocess
import sys
import tempfile
from threading import Thread
from urllib.parse import quote

VERSION = '0.2.3-rc.8.1.3'
SCALAR = dict(kind='scalar', of='bool')
CAPS = dict(scope=dict(revisionModel='versioned', idModel='permanent',
                       storageClasses=['durable'], provenance=True),
            intrinsics=dict(show={}, list={}, types={}, operations={},
                            revisions={}, changes={'sse': True}),
            requestMetadata=[dict(name='Project', type=SCALAR, required=True)],
            replyMetadata=[dict(name='Result', type=SCALAR, required=True)])
ROW = dict(id=dict(id='a', rev='r'), type='Note', body={'count': 1})
EVENT = dict(kind='created', subject=ROW['id'], representation=ROW, transaction='tx',
             lastInTransaction=True, epoch='one', ordinal=3, at='2026-01-02T00:00:00Z')
FEED = '-/changes?limit=1'


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        path = self.path.removeprefix(mount)
        trace.append(path)
        context = path not in ('', '-/capabilities')
        fields = self.headers.get_all('BDP-Meta-Project')
        other = self.headers.get_all('BDP-Request-Metadata')
        assert fields == (['false'] if context else None)
        assert other == (['{"other":0}'] if context else None)
        media = 'application/json'
        self.send_response(200)
        self.send_header('BDP-Version', VERSION)
        if not (bad is True and path in (NEXT, FEED)):
            self.send_header('BDP-Meta-Result', 'true')
        if not path:
            value = dict(version=VERSION, about='journal')
        elif path == '-/capabilities':
            value = CAPS
        elif path == FIRST:
            dest = '/different/' if bad == 'drift' else mount
            successor = f'<{dest}{NEXT}>; rel="next"'
            other_link = '<other,a>; title="a, b; rel=next"; rel=alternate'
            link = {
                'joined': other_link + ', ' + successor,
                'title': f'<{dest}{NEXT}>; title="a; rel=alternate"; rel="next"',
                'anchor': successor + '; anchor="/elsewhere/"',
                'escape': f'<{dest}{NEXT}>; rel=n\\ext',
                'multiple': successor + ', ' + successor,
                'ambiguous': successor + '; rel=alternate',
                'broken': successor + '; title="unfinished',
                'foreign': other_link + ', <https://example.invalid/' + NEXT + '>; rel=next',
            }.get(bad, successor)
            if bad == 'spelling':
                link = f'<{href}>; rel="next"'
            self.send_header('Link', link)
            if bad == 'split':
                self.send_header('Link', successor)
            value = [ROW]
        elif path == NEXT:
            value = [dict(ROW, id=dict(ROW['id'], rev='s'))]
        else:
            assert path == FEED
            self.send_header('BDP-Change-Epoch', 'one')
            media = 'text/event-stream' if follow else 'application/jsonl'
            value = EVENT
        data = json.dumps(value).encode() + b'\n'
        if lines and path in (FIRST, NEXT):
            media = 'application/jsonl'
            data = json.dumps(value[0]).encode() + b'  \n'
            if path == NEXT:
                if bad == 'cut':
                    data = data[:-1]
                elif bad == 'duplicate':
                    data = data.replace(b'"rev":', b'"rev":"x","rev":')
                elif bad == 'repeat':
                    data = json.dumps(ROW).encode() + b'\n'
                elif bad == 'overflow':
                    data += data
                elif bad == 'empty':
                    data = b''
                elif bad == 'media':
                    media = 'application/json'
        if media == 'text/event-stream':
            data = b'id: one:3\ndata: ' + data + b'\n'
        assert self.headers.get_all('Accept') == ['application/jsonl' if bad == 'media' and path == NEXT else media]
        self.send_header('Content-Type', media)
        self.send_header('Content-Length', str(len(data)))
        self.end_headers()
        self.wfile.write(data)


def spelling_cases(origin):
    query = '?after=r%2B1&limit=1'
    suffix = '/-/revisions'
    for resource, spelling, valid in [
        ('a+b', 'a%2Bb', True), ('a+b', 'a+b', True), ('a+b', 'a%2bb', True), ('a+b', '%61+b', True),
        ('a b', 'a%20b', True), ('a%2Bb', 'a%252Bb', True), ('a/b', '%61/b', True),
        ('a+b', 'a%20b', False), ('a b', 'a+b', False), ('a+b', 'a%252Bb', False),
        ('a%2Bb', 'a%2Bb', False), ('a/b', 'a%2Fb', False),
        ('a+b', 'x/../a+b', False), ('a+b', '%2e/a+b', False),
        ('a+b', 'x/%2E%2e/a+b', False), ('a+b', 'a%zzb', False),
    ]:
        yield resource, origin + mount + spelling + suffix + query, valid
    for link in [
        '/wrong/a+b' + suffix + query, mount + 'a+b/-/%72evisions' + query,
        mount + 'a+b' + suffix + '?after=r&limit=2',
        mount + 'a+b' + suffix + '?after=r',
        mount + 'a+b' + suffix + '?after=r&limit=1&after=s',
        mount + 'a+b' + suffix + '?after=r&limit=1&other=x',
        mount + 'a+b' + suffix + query + '#fragment',
        origin.replace('http://', 'http://user@') + mount + 'a+b' + suffix + query,
        origin.replace('http:', 'https:') + mount + 'a+b' + suffix + query,
    ]:
        yield 'a+b', link, False


all_failures = []
for mount in ('/', '/v-bdp/'):
    with HTTPServer(('127.0.0.1', 0), Handler) as server, tempfile.TemporaryDirectory() as home:
        FIRST, NEXT = 'a/-/revisions?limit=1', 'a/-/revisions?after=r&limit=1'
        ROW['id']['id'] = 'a'
        thread = Thread(target=server.serve_forever)
        thread.start()
        trace, bad, follow, lines = [], False, False, False
        try:
            def run(*args):
                return subprocess.run([sys.argv[1], *args], capture_output=True, timeout=12,
                                      env=dict(PATH=os.environ['PATH'], BDP_HOME=home))
            assert run('connect', f'http://127.0.0.1:{server.server_port}{mount}').returncode == 0
            meta = ['--request-metadata', '{"Project":false,"other":0}']
            for cmd in (['revisions', 'a'], ['changes'], ['changes', '--follow']):
                follow = '--follow' in cmd
                paths = [FIRST, NEXT] if cmd[0] == 'revisions' else [FEED]
                for bad, extra, code in [(False, meta, 0), (True, meta, 5), (False, [], 1)]:
                    trace.clear()
                    args = cmd + ['--limit', '1']
                    got = run(*(extra + args if follow else args + extra))
                    print(mount, cmd, code, got.returncode, trace, flush=True)
                    assert got.returncode == code, got.stderr
                    assert trace == ['', '-/capabilities'] + (paths if extra else [])
                    assert bool(got.stdout) == (code == 0)
            bad = 'drift'
            trace.clear()
            got = run('revisions', 'a', '--limit', '1', *meta)
            print(mount, bad, got.returncode, trace)
            assert got.returncode == 5 and not got.stdout and trace == ['', '-/capabilities', FIRST]
            for lines in (False, True):
                for bad in ('joined', 'title', 'anchor', 'escape', 'multiple', 'ambiguous', 'broken', 'foreign', 'split'):
                    trace.clear()
                    fmt = ['--output-format', 'jsonl'] if lines else []
                    got = run('revisions', 'a', '--limit', '1', *meta, *fmt)
                    print(mount, f"127.0.0.1:{server.server_port}", lines, bad, got.returncode, trace, flush=True)
                    valid = bad in ('joined', 'title')
                    assert trace == ['', '-/capabilities', FIRST] + ([NEXT] if valid else [])
                    assert got.returncode == (0 if valid else 5), got.stderr
                    if valid:
                        rows = [json.loads(row) for row in got.stdout.splitlines()] if lines else json.loads(got.stdout)
                        assert [row['id']['rev'] for row in rows] == ['r', 's']
                    else:
                        assert not got.stdout
            lines = True
            expected = b''.join(json.dumps(dict(ROW, id=dict(id='a', rev=pin))).encode() + b'  \n'
                                for pin in ('r', 's'))
            for bad in (False, True, 'drift', 'cut', 'duplicate', 'repeat', 'overflow', 'empty', 'media'):
                trace.clear()
                fmt = ['--output-format', 'jsonl']
                cmd = ['revisions', 'a', '--limit', '1', *meta]
                got = run(*(fmt + cmd if mount == '/' else cmd + fmt))
                print(mount, 'lines', bad, got.returncode, trace, flush=True)
                assert got.returncode == (5 if bad else 0), got.stderr
                assert got.stdout == (b'' if bad else expected)
                assert trace == ['', '-/capabilities', FIRST] + ([] if bad == 'drift' else [NEXT])
            origin = f'http://127.0.0.1:{server.server_port}'
            bad = 'spelling'
            for resource, href, valid in spelling_cases(origin):
                ROW['id']['id'] = resource
                FIRST = quote(resource) + '/-/revisions?limit=1'
                NEXT = href.removeprefix(origin + mount)
                for lines in (False, True):
                    trace.clear()
                    fmt = 'jsonl' if lines else 'json'
                    got = run('revisions', resource, '--limit', '1', *meta, '--output-format', fmt)
                    print(mount, origin, resource, href, fmt, got.returncode, trace, flush=True)
                    expected = ['', '-/capabilities', FIRST] + ([NEXT] if valid else [])
                    if got.returncode != (0 if valid else 5) or trace != expected:
                        all_failures.append((mount, resource, href, fmt, got.returncode, trace.copy()))
                    elif valid:
                        rows = [json.loads(row) for row in got.stdout.splitlines()] if lines else json.loads(got.stdout)
                        assert [row['id'] for row in rows] == [dict(id=resource, rev=r) for r in ('r', 's')]
                    else:
                        assert not got.stdout
            # The same opaque cursor cannot be replayed under another spelling.
            ROW['id']['id'] = 'a+b'
            FIRST = 'a%2Bb/-/revisions?limit=1&after=r%2B1'
            NEXT = 'a+b/-/revisions?after=r+1&limit=1'
            href = origin + mount + NEXT
            for lines in (False, True):
                trace.clear()
                got = run('revisions', 'a+b', '--limit', '1', '--after', 'r+1', *meta,
                          '--output-format', 'jsonl' if lines else 'json')
                print(mount, origin, 'cycle', lines, got.returncode, trace, flush=True)
                assert got.returncode == 5 and not got.stdout and trace == ['', '-/capabilities', FIRST]
        finally:
            server.shutdown()
            thread.join()

assert not all_failures, all_failures
