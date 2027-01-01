"""Check ordinary List verification against an external provisioning catalog.

Run with the bdp executable and the JSON output of the installation provisioner.
These synthetic responses check request order and refusal, not provider behavior.
"""
from collections import Counter
from copy import deepcopy
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
from threading import Thread
from urllib.parse import quote, unquote, urlsplit

binary, catalog = sys.argv[1:]
rows = json.loads(Path(catalog).read_bytes())
version = '0.2.3-rc.8.1.3'
stamp = '2026-01-01T00:00:00Z'
for row in rows.values():
    if row['type'] in ('Package', 'PackageDefinition'):
        row.update(createdAt=stamp, provenance=dict(
            inception='create', committedAt=stamp, principals=[],
            creation=dict(committedAt=stamp, principals=[])))
core = rows['sys/packages/core']['body']
model = rows['sys/packages/model']['body']
family = {key: row for key, row in rows.items()
          if row['body']['packageAuthority'] in (core['packageAuthority'], model['packageAuthority'])}
assert __debug__ and len(family) == 26
member = core['members']['list']['id']
invoke = core['members']['invoke']['id']
ops = '-/operations'
types = '-/types'
packages = '-/list?includeSystem=true&type=Package'
prefix = ['', '-/capabilities', ops, types, packages, packages + 'Definition']
caps = dict(scope=dict(revisionModel='versioned', idModel='permanent',
                       storageClasses=['durable'], provenance=True),
            intrinsics=dict(show={}, list={}, types={}, operations={}, call={}))


def requested(segment):
    return any(segment in map(unquote, urlsplit(path).path.split('/')) for path in gets)


def point(key):
    return key + '?revision=' + quote(family[key]['id']['rev'], safe='')


class Fixture(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def answer(self, body, media='application/json', status=200):
        data = body if isinstance(body, bytes) else json.dumps(body).encode()
        if media == 'text/markdown':
            data = b'---\n' + data + b'\n---\n'
        self.send_response(status)
        self.send_header('Content-Type', media)
        self.send_header('Content-Length', str(len(data)))
        self.send_header('BDP-Version', version)
        if self.command == 'POST' and case == 'receipt':
            for value in fields:
                self.send_header('BDP-Meta-Result', value)
        elif self.command == 'GET' and 'replyMetadata' in caps and case == 'proof' and len(gets) == stop:
            for value in headers:
                self.send_header('BDP-Meta-Result', value)
        elif 'replyMetadata' in caps and not (case == 'get-missing' and self.path == mount + 'a'):
            self.send_header('BDP-Meta-Result', '1' if case == 'get-wrong' and self.path == mount + 'a' else 'true')
            if case == 'get-repeated' and self.path == mount + 'a':
                self.send_header('BDP-Meta-Result', 'true')
        if self.path == mount + '-/list' and case == 'intrinsic' and media == 'application/jsonl':
            relation = 'next' if payload == linked else 'alternate'
            self.send_header('Link', f'<{mount}-/pages/more>; rel="{relation}"')
        self.end_headers()
        self.wfile.write(data)

    def transfer(self):
        assert self.headers.get_all('BDP-Meta-Project') == ['false']
        assert not self.headers.get_all('BDP-Meta-Default')
        other, = self.headers.get_all('BDP-Request-Metadata')
        assert json.loads(other) == {'other': bag['other']}
        assert not self.headers.get_all('Authorization')
        assert gets[:8] == prefix + [types, ops]
        walk = gets[8:]
        assert Counter(walk) == Counter(list(family) + list(map(point, family)))
        for key in family:
            assert walk.index(key) < walk.index(point(key))

    def do_GET(self):
        path = self.path.removeprefix(mount)
        if path.startswith('-/export'):
            exports.append(path)
            self.transfer()
            assert self.headers.get_all('Accept') == ['application/jsonl']
            self.send_response(200)
            self.send_header('Content-Type', 'application/jsonl')
            self.send_header('Content-Length', str(len(backup)))
            self.send_header('BDP-Version', version)
            if case != 'missing-reply':
                self.send_header('BDP-Meta-Result', 'true')
            self.end_headers()
            self.wfile.write(backup)
            return
        gets.append(path)
        if case.startswith('special-') and self.headers.get('BDP-Request-Metadata'):
            targets.append(path)
            assert gets[:6] == prefix and len(gets) == 59
            assert Counter(gets[6:-1]) == Counter(list(family) + list(map(point, family)))
            assert json.loads(self.headers['BDP-Request-Metadata'])['probe'] is False
            assert path == expected_get
            if path == '-/changes?limit=1':
                self.send_response(200)
                self.send_header('BDP-Version', version)
                self.send_header('BDP-Change-Epoch', 'one')
                self.send_header('Content-Length', '0')
                self.send_header('Content-Type', 'application/jsonl')
                self.end_headers()
                return
            if path.startswith('a/-/revisions'):
                return self.answer([dict(id=dict(id='a', rev='r'), type='Note', body={})])
            return self.answer([])
        if 'replyMetadata' in caps and case.startswith('get-') and (path == 'a' or path.startswith('a?') or path == '-/list'):
            assert self.headers.get_all('BDP-Meta-Project') == ['false']
            assert not self.headers.get_all('BDP-Meta-Default')
            other, = self.headers.get_all('BDP-Request-Metadata')
            assert json.loads(other) == {'other': bag['other']}
            assert not self.headers.get_all('Authorization')
            targets.append(path)
            row = dict(id=dict(id='a', rev='r'), type='Note', body=False)
            if self.headers['Accept'] == 'text/markdown':
                front = {'$bdp': {'id': row['id']}, 'type': 'Note', 'count': 0}
                return self.answer(front, 'text/markdown')
            if 'select=' in path:
                del row['body']
            return self.answer([row] if path == '-/list' else row)
        assert not any(k.lower().startswith(('bdp-meta-', 'bdp-request-metadata', 'authorization'))
                       for k in self.headers)
        if path.startswith('-/list?body.') and case == 'intrinsic':
            return self.answer([])
        if path == '-/list' and case == 'intrinsic':
            assert self.headers.get_all('Accept') == [mime]
            return self.answer(payload, mime)
        if not path:
            return self.answer(dict(version=version, about='ordinary'))
        if path == '-/capabilities':
            return self.answer(caps)
        if path in (types, ops, packages, packages + 'Definition'):
            kinds = {ops: ('Operation',), types: ('BeadType', 'RelationshipType'),
                     packages: ('Package',), packages + 'Definition': ('PackageDefinition',)}
            group = deepcopy([v for v in rows.values() if v['type'] in kinds[path]])
            if path == ops and case in ('no-member', 'get-list', 'intrinsic'):
                group = []
            if path == ops and case.startswith('special-'):
                selected = next(r for r in group if r['id']['id'] == address)
                if case == 'special-hidden':
                    group.remove(selected)
                if case == 'special-duplicate':
                    other = deepcopy(selected)
                    other['id']['id'] = 'duplicate'
                    group.append(other)
                if case == 'special-shape':
                    selected['body']['safe'] = False
                if case == 'special-path':
                    selected.pop('metadata')
            if path == ops and case == 'no-path':
                next(r for r in group if r['id']['id'] == member).pop('metadata')
            if path == ops and (case == 'collision' or case == 'late-collision' and gets.count(ops) == 2):
                other = deepcopy(next(r for r in group if r['id']['id'] == member))
                other['id']['id'] = 'untrusted'
                other['body']['packageAuthority'] = 'urn:example:other'
                group.append(other)
            if path == ops and gets.count(ops) == 1:
                assert self.headers['Accept'] == 'application/json;bdp=page'
                if case == 'substitute':
                    next(r for r in group if r['id']['id'] == member)['id']['id'] = 'untrusted'
                return self.answer(dict(items=group), 'application/json;bdp=page')
            if path == ops and case in ('missing', 'show-missing'):
                group = [r for r in group if r['id']['id'] != invoke]
            if path == ops and case == 'drift':
                next(r for r in group if r['id']['id'] == member)['body']['limits']['selector'] = True
            return self.answer(group)
        if path == 'a':
            return self.answer(dict(id=dict(id='a', rev='r'), type='Note', body=False))
        row = deepcopy(rows[path.partition('?')[0]])
        if case == 'special-drift' and path == point(address):
            row['id']['rev'] = 'substituted'
        if (case in ('invoke', 'show-drift') and path == point(invoke)
                or case == 'list' and path == member
                or case == 'protected' and path == point('sys/packages/core')):
            row['id']['rev'] = 'changed'
        return self.answer(row)

    def do_POST(self):
        posts.append((self.path, tuple(gets)))
        if self.path.startswith(mount + '-/import'):
            self.transfer()
            assert self.headers.get_all('Content-Type') == ['application/jsonl']
            assert self.rfile.read(int(self.headers['Content-Length'])) == backup
            return self.answer(dict(conflicts=[], created=0, imported=6, skipped=0, unchanged=6, updated=0))
        request = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
        if case == 'proof':
            return self.answer(dict(callId='one', cause='one', metadata={'Result': False},
                                    outcome=dict(kind='success', value=[])))
        if case == 'receipt':
            assert request == dict(arguments={}, outputFormat=fmt)
            return self.answer(payload, mime, status)
        if case == 'delivery':
            assert request == dict(arguments={}, outputFormat=fmt)
            assert self.headers.get_all('Accept') == [mime]
            return self.answer(payload, mime)
        if case in ('context','expansion'):
            expected = dict(target=dict(id='a'), select=dict(expand=['parent'])) if case == 'expansion' else {}
            assert request['metadata'] == bag and request['metadata']['Project'] is False
            assert request['arguments'] == expected
            assert request['provenance'] == {'principals': [{'id': actor}]}
            assert self.headers.get_all('BDP-Meta-Project') == ['false']
            assert not self.headers.get_all('BDP-Meta-Default')
            assert not self.headers.get_all('BDP-Request-Metadata')
            assert not self.headers.get_all('Authorization')
        if case == 'addressed':
            assert request['arguments'] == {'limit': 1, 'includeSystem': False}
            assert request['outputFormat'] == 'json'
        value = dict(id=dict(id='a', rev='r'), type='Note', body=False) if case in ('core-show', 'expansion') else []
        self.answer(dict(callId='one', cause='one', outcome=dict(kind='success', value=value)))


for mount in ('/', '/v-bdp/'):
    with HTTPServer(('127.0.0.1', 0), Fixture) as server, tempfile.TemporaryDirectory() as home:
        base = f'http://127.0.0.1:{server.server_port}{mount}'
        worker = Thread(target=server.serve_forever, daemon=True)
        worker.start()
        gets, posts = [], []
        case = "connect"
        try:
            def run(*args):
                return subprocess.run([binary, *args], env=dict(PATH=os.environ['PATH'], BDP_HOME=home),
                                      capture_output=True, timeout=15)
            assert run('connect', base).returncode == 0
            # Specialized installed reads do not need Call. No bootstrap
            # may carry the requested metadata, even for the same index.
            offer = caps['intrinsics'].pop('call')
            caps['intrinsics'].update(revisions={}, changes={'sse': True})
            for name, args, expected_get in [
                ('types', [], types), ('operations', [], ops),
                ('revisions', ['a', '--limit', '1'], 'a/-/revisions?limit=1'),
                ('changes', ['--limit', '1'], '-/changes?limit=1'),
            ]:
                address = core['members'][name]['id']
                for case in ('special-ok', 'special-hidden', 'special-duplicate',
                             'special-path', 'special-shape', 'special-drift'):
                    targets = []
                    gets.clear()
                    posts.clear()
                    meta = ['--request-metadata', '{"probe":false}']
                    command = ['core', name, *args]
                    result = run(*(meta + command if mount == '/' else command + meta))
                    print(base, name, case, result.returncode, len(gets), targets, flush=True)
                    assert not posts
                    if case == 'special-ok':
                        assert result.returncode == 0 and targets == [expected_get], result.stderr
                        assert len(gets) == 59
                    else:
                        assert result.returncode == 5 and not targets and not result.stdout, result.stderr
                        if case in ('special-hidden', 'special-duplicate', 'special-path'):
                            assert gets == prefix[:3]
            caps['intrinsics']['call'] = offer
            del caps['intrinsics']['revisions'], caps['intrinsics']['changes']
            for case in ('list-ok', 'show', 'duplicate', 'substitute', 'missing',
                         'drift', 'invoke', 'list', 'protected'):
                gets.clear()
                posts.clear()
                argv = {'show': ['show', 'a'],
                        'duplicate': ['list', '--include-system', '--include-system']}.get(case, ['list'])
                result = run(*argv)
                print(mount, case, result.returncode, len(gets), len(posts), flush=True)
                assert gets[:6] == prefix
                if case in ('show', 'list-ok'):
                    assert result.returncode == 0, result.stderr
                    if case == 'show':
                        assert not posts and gets[-1] == 'a'
                        walk = gets[6:-1]
                    else:
                        # Snapshot the GET prefix at POST arrival. No late
                        # read can satisfy a pre-dispatch proof.
                        assert posts == [(mount + member + '/-/call', tuple(gets))]
                        assert gets[6:8] == [types, ops]
                        walk = gets[8:]
                    assert Counter(walk) == Counter(list(family) + list(map(point, family)))
                    for key in family:
                        assert walk.index(key) < walk.index(point(key))
                else:
                    assert result.returncode == (1 if case == 'duplicate' else 5), result.stderr
                    assert not posts and not result.stdout and not requested('untrusted')
                    if case in ('duplicate', 'substitute'):
                        assert gets == prefix
                    else:
                        assert gets[6:8] == [types, ops]
            for case in ('core-list', 'core-show', 'no-member', 'no-path', 'collision', 'late-collision',
                         'show-missing', 'show-drift'):
                gets.clear()
                posts.clear()
                show = case == 'core-show' or case.startswith('show-')
                result = run('core', 'show', 'a@r') if show else run('core', 'list')
                print(mount, case, result.returncode, len(gets), len(posts), flush=True)
                assert not requested('a') and not requested('untrusted')
                assert all(path in (packages, packages + 'Definition')
                           or unquote(urlsplit(path).path).split('/')[-2:] != ['-', 'list']
                           for path in gets)
                if case.startswith('core-'):
                    assert result.returncode == 0, result.stderr
                    address = core['members']['show']['id'] if show else member
                    assert posts == [(mount + address + '/-/call', tuple(gets))]
                    assert gets[:8] == prefix + [types, ops]
                    assert Counter(gets[8:]) == Counter(list(family) + list(map(point, family)))
                else:
                    assert result.returncode == (1 if case == 'no-member' else 5) and not result.stdout and not posts
                    if show:
                        assert gets[:8] == prefix + [types, ops]
                        assert case != 'show-drift' or gets[-1] == point(invoke)
                    else:
                        assert gets == (prefix + [types, ops] if case == 'late-collision' else prefix[:3])
            for case, operand, flags, code in [
                    ('addressed', member, ['--arg-json', 'limit=1', '--arg-json', 'includeSystem=false'], 0),
                    ('substitute', member, [], 5), ('drift', member, [], 5),
                    ('self', invoke, [], 5), ('unknown', 'untrusted', [], 5),
                    ('dash', 'a/-', [], 1), ('pin', 'a@rev', [], 1),
                    ('bad-json', member, ['--arg-json', 'limit=bad'], 1),
                    ('repeat', member, ['--arg-json', 'limit=1', '--arg', 'limit=2'], 1)]:
                gets.clear()
                posts.clear()
                result = run('call', operand, *flags)
                print(mount, 'call', case, result.returncode, len(gets), len(posts), flush=True)
                assert result.returncode == code, result.stderr
                if code == 0:
                    assert posts == [(mount + member + '/-/call', tuple(gets))]
                    assert gets[:8] == prefix + [types, ops]
                    assert Counter(gets[8:]) == Counter(list(family) + list(map(point, family)))
                else:
                    assert not posts and not result.stdout and not requested('untrusted')
                    if code == 1:
                        assert not gets
            case = 'list-limits'
            for flag in [
                    'sort=[{"field":["body","title"]}]',
                    'where=[{"kind":"compare","field":["body","title"],"op":"eq","value":"a"}]']:
                gets.clear()
                posts.clear()
                result = run('call', member, '--arg-json', flag)
                print(mount, case, flag, result.returncode, len(gets), len(posts), flush=True)
                assert result.returncode == 1 and not result.stdout and not posts
                assert gets == prefix
            bead = next(row['body'] for row in rows.values()
                        if row['type'] == 'BeadType' and row['id']['id'] not in family)
            for case in ('null', 'false', '[]', '0', '"text"'):
                gets.clear()
                posts.clear()
                result = run('create', '--type', bead['memberName'], '--authority',
                             bead['packageAuthority'], '--body', case)
                print(mount, 'invalid-body', case, result.returncode, len(gets), len(posts), flush=True)
                assert result.returncode == 1 and not result.stdout and not posts
            case = 'context'
            actor = 'urn:example:writer'
            bag = {'Project': False, 'other': [None, 0, 'π']}
            meta = ['--request-metadata', json.dumps(bag)]
            who = ['--actor-id', actor]
            scalar = dict(kind='scalar', of='bool')
            caps['requestMetadata'] = [dict(name='Project', type=scalar, required=True,
                                            metadata={'extern.cli': {'flag':'project-view'}}),
                                       dict(name='Default', type=scalar, default=True)]
            hinted = ['--project-view=false', '--request-metadata', json.dumps({'other': bag['other']})]
            for argv, code in [(meta + ['list'] + who, 0),
                               (hinted + ['list'] + who, 0),
                               (['core','list'] + hinted + who, 0),
                               (['call',member] + who + hinted, 0),
                               (['list','--project-view=false'] + meta, 1),
                               (['call', member] + who + meta, 0),
                               (['core', 'list'] + meta + who, 0),
                               (['list'] + who, 1),
                               (['call', member] + meta + ['--actor-id', 'relative'], 1),
                               (['list', '--request-metadata', '{"Project":0}'], 1)]:
                gets.clear()
                posts.clear()
                result = run(*argv)
                print(mount, case, argv[0], result.returncode, len(gets), len(posts), flush=True)
                assert result.returncode == code, result.stderr
                if code == 0:
                    assert posts == [(mount + member + '/-/call', tuple(gets))]
                else:
                    assert not result.stdout and not posts
            case = 'expansion'
            show = ['show', 'a', '--expand', 'parent']
            for extra, code in [([], 1), (meta + who, 0)]:
                gets.clear()
                posts.clear()
                result = run(*show, *extra)
                print(mount, case, result.returncode, len(gets), len(posts), flush=True)
                assert result.returncode == code, result.stderr
                address = core['members']['show']['id']
                if code == 0:
                    assert posts == [(mount + address + '/-/call', tuple(gets))]
                else:
                    assert not posts and not result.stdout
            gets.clear()
            posts.clear()
            result = run('show', 'a', *who)
            assert result.returncode == 1 and not result.stdout and not posts and not requested('a')
            caps['replyMetadata'] = [dict(name='Result', type=scalar, required=True)]
            for case, argv, code in [
                ('get-show', meta + ['show', 'a'], 0),
                ('get-selected', ['show', 'a@r', '--include', '/id'] + meta, 0),
                ('get-list', ['list'] + meta, 0),
                ('get-markdown', meta + ['show', 'a', '--output-format', 'markdown'], 0),
                ('get-repeated', ['show', 'a', '--output-format', 'markdown'] + meta, 5),
                ('get-wrong', ['show', 'a'] + meta, 5),
                ('get-missing', ['show', 'a'] + meta, 5),
                ('get-required', ['show', 'a'], 1),
                ('get-principal', ['show', 'a'] + meta + who, 1),
            ]:
                targets = []
                gets.clear()
                posts.clear()
                result = run(*argv)
                print(mount, case, result.returncode, targets, flush=True)
                assert result.returncode == code and not posts, result.stderr
                assert len(targets) == (0 if code == 1 else 1)
                assert bool(result.stdout) == (code == 0)
            protected = [v for v in rows.values() if v['type'] in ('Package', 'PackageDefinition')]
            assert len(protected) == 6
            start = dict(kind='export-begin', scope=base, cursor='opaque')
            end = dict(kind='export-end', count=6)
            backup = b''.join(json.dumps(r).encode() + b'\n' for r in [start, *protected, end])
            file = Path(home) / 'current'
            caps['intrinsics']['export'] = dict(history=False)
            caps['intrinsics']['import'] = dict(history=False, atomic=True, maxBytes=10000000)
            for route in ([], ['core']):
                for case, cmd, code in [
                    ('download', meta + route + ['export'], 0),
                    ('whole', meta + route + ['export', '--data-only=false'], 0),
                    ('partial', meta + route + ['export', '--data-only'], 1),
                    ('partial', meta + route + ['export', '--data-only=true', '--history'], 1),
                    ('download', hinted + route + ['export'], 0),
                    ('upload', route + ['import', '--file', str(file), '--conflict', 'fail'] + hinted, 0),
                    ('missing-reply', route + ['export'] + meta, 5),
                    ('required', route + ['export'], 1),
                    ('upload', route + ['import', '--file', str(file), '--conflict', 'fail'] + meta, 0),
                    ('broken', meta + route + ['import', '--file', str(file), '--conflict', 'fail'], 5),
                    ('required', route + ['import', '--file', str(file), '--conflict', 'fail'], 1),
                ]:
                    gets.clear()
                    posts.clear()
                    exports = []
                    file.write_bytes(backup.rsplit(b'\n', 2)[0] + b'\n' if case == 'broken' else backup)
                    result = run(*cmd)
                    print(mount, route, case, result.returncode, len(gets), len(posts), exports, flush=True)
                    assert result.returncode == code, result.stderr
                    expected_exports = ['-/export'] if case in ('download', 'missing-reply') else []
                    if case == 'whole':
                        expected_exports = ['-/export?dataOnly=false']
                    assert exports == expected_exports
                    if case == 'upload':
                        assert posts == [(mount + '-/import?conflict=fail', tuple(gets))]
                        count = json.loads(result.stdout)['unchanged']
                        assert type(count) is int and count == 6
                    else:
                        assert not posts
                        assert result.stdout == (backup if case in ('download', 'whole') else b'')
                    if case in ('broken', 'required', 'partial'):
                        assert gets == prefix
            del caps['intrinsics']['export'], caps['intrinsics']['import']
            del caps['replyMetadata']
            del caps['requestMetadata']
            row = b'{"id":{"id":"a","rev":"r"},"type":"Note","body":false}'
            page = b'{"items":[' + row + b']}'
            # Package and definition listing, final index checks and both
            # point walks must stop as soon as required evidence is invalid.
            case = 'proof'
            caps['replyMetadata'] = [dict(name='Result', type=scalar, required=True)]
            for argv, stop, headers in [
                (['list'], 5, []), (['list'], 6, ['0']),
                (['list'], 7, ['false', 'true']), (['list'], 8, []),
                (['list'], 9, ['0']), (['list'], 60, []),
                (['show', 'a'], 7, []), (['show', 'a'], 58, ['true', 'true']),
            ]:
                gets.clear()
                posts.clear()
                result = run(*argv)
                print(mount, case, argv, stop, result.returncode, len(gets), len(posts), flush=True)
                assert result.returncode == 5 and not result.stdout and not posts
                assert len(gets) == stop and not requested('a')
            case = 'receipt'
            problem = dict(type='urn:example:bad', status=400, code='invalid-parameter', title='bad', retry='never')
            for fields, code in [([], 5), (['1'], 5), (['false', 'true'], 5), (['false'], 0)]:
                fmt, mime, payload, status = 'page', 'application/json;bdp=page', page, 200
                gets.clear()
                posts.clear()
                result = run('list', '--output-format', fmt)
                print(mount, 'page fields', fields, result.returncode, flush=True)
                assert posts == [(mount + member + '/-/call', tuple(gets))]
                assert result.returncode == code, result.stderr
                assert result.stdout == (b'' if code else page + b'\n')
            # An HTTP field cannot discharge a whole or terminal Reply obligation.
            fields = ['true']
            for metadata, valid in [(None, False), ({'Result': 0}, False),
                                    ({'Result': False, 'extra': 0}, True)]:
                for fmt, kind in [('json', 'success'), ('page', 'canceled'), ('json', 'fault'),
                                  ('jsonl', 'fault'), ('sse', 'fault')]:
                    outcome = dict(kind=kind)
                    if kind == 'success':
                        outcome['value'] = []
                    if kind == 'fault':
                        outcome['problem'] = problem
                    reply = dict(callId='one', cause='one', outcome=outcome)
                    if metadata is not None:
                        reply['metadata'] = metadata
                    if fmt in ('jsonl', 'sse'):
                        reply['$bdp'] = 'urn:bdp:stream:error'
                    payload = json.dumps(reply).encode()
                    mime, status = 'application/json', 400 if kind == 'fault' else 200
                    if fmt == 'jsonl':
                        mime, status = 'application/jsonl', 200
                        payload = row + b'\n' + payload + b'\n'
                    if fmt == 'sse':
                        mime, status = 'text/event-stream', 200
                        payload = b'data: ' + row + b'\n\nevent: failure\ndata: ' + payload + b'\n\n'
                    gets.clear()
                    posts.clear()
                    result = run('list', '--output-format', fmt)
                    print(mount, 'reply', metadata, fmt, kind, result.returncode, flush=True)
                    assert posts == [(mount + member + '/-/call', tuple(gets))]
                    code = (4 if kind == 'fault' else 0) if valid else 5
                    assert result.returncode == code, result.stderr
                    assert result.stdout == (payload + (b'' if payload.endswith(b'\n') else b'\n') if valid else b'')
            # A bare Problem is not a Reply.
            fields = []
            fmt, mime, payload, status = 'json', 'application/problem+json', problem, 400
            gets.clear()
            posts.clear()
            result = run('list', '--output-format', fmt)
            assert posts == [(mount + member + '/-/call', tuple(gets))]
            assert result.returncode == 4 and json.loads(result.stdout) == problem
            del caps['replyMetadata']
            case = 'delivery'
            for fmt, mime, payload, code in [
                ('page', 'application/json;bdp=page', page, 0),
                ('page', 'application/json;bdp=page', b'{"items":[],"next":"https://other/x"}', 5),
                ('jsonl', 'application/jsonl', row + b'\n', 0),
                ('jsonl', 'application/jsonl', b'', 0),
                ('jsonl', 'application/jsonl', row + b'\n{', 5),
                ('sse', 'text/event-stream', b'data: ' + row + b'\n\n', 0),
                ('sse', 'text/event-stream', b'', 0),
                ('sse', 'text/event-stream', b'data: ' + row + b'\n', 5),
            ]:
                for args in [('core', 'list', '--output-format', fmt),
                             ('--output-format', fmt, 'call', member),
                             ('call', member, '--output-format', fmt)]:
                    gets.clear()
                    posts.clear()
                    result = run(*args)
                    print(mount, case, args, len(payload), result.returncode, flush=True)
                    assert result.returncode == code, result.stderr
                    assert posts == [(mount + member + '/-/call', tuple(gets))]
                    assert gets[:8] == prefix + [types, ops]
                    assert Counter(gets[8:]) == Counter(list(family) + list(map(point, family)))
                    assert result.stdout == (b'' if code else payload + (b'\n' if fmt == 'page' else b''))
            for fmt in ('page', 'jsonl', 'sse'):
                gets.clear()
                posts.clear()
                result = run('call', core['members']['show']['id'], '--arg-json',
                             'target={"id":"a"}', '--output-format', fmt)
                assert result.returncode == 1 and not result.stdout and not posts and not requested('a')
            for argv in [('list', '--output-format', 'bad'), ('show', 'a', '--output-format', 'sse')]:
                gets.clear()
                posts.clear()
                result = run(*argv)
                assert result.returncode == 1 and not result.stdout and not posts and not requested('a')
            # This installed List expressly disables selection. The intrinsic
            # List has no selection argument, even when Show can project.
            assert rows[member]['body']['limits']['selector'] is False
            for case, command, expected in [
                ('control', ['list'], prefix),
                ('control', ['core', 'list'], prefix),
                ('intrinsic', ['list'], prefix[:3]),
            ]:
                for key in ('title:desc', '"{""field"":[""id"",""id""]}"'):
                    gets.clear()
                    posts.clear()
                    result = run(*command, '--sort', key)
                    assert result.returncode == 1 and not result.stdout, result.stderr
                    assert b'List sorting unavailable' in result.stderr
                    assert not posts and gets == expected, gets
                for flags in (['--select', '{"include":[]}'], ['--include', '/metadata'],
                              ['--omit', '/body'], ['--expand', 'parent']):
                    gets.clear()
                    posts.clear()
                    result = run(*command, *flags)
                    print(mount, case, command, flags, result.returncode, flush=True)
                    assert result.returncode == 1 and not result.stdout, result.stderr
                    diagnostic = b'--select' if flags[0] == '--select' else b'List selection unavailable'
                    assert diagnostic in result.stderr
                    assert not posts and gets == expected, gets
                for flag in ['count > 42', 'count = 43 OR count = 44', 'not count = 43']:
                    gets.clear()
                    posts.clear()
                    result = run(*command, '--where', flag)
                    assert result.returncode == 1 and not result.stdout, result.stderr
                    assert not posts and gets == expected, gets
            case = 'intrinsic'
            for args, query in [
                (['count = 43'], 'body.count=43'),
                (['count = "43"'], 'body.count=%2243%22'),
                (['title = "A and B"', 'active = false and count = null'],
                 'body.title=%22A%20and%20B%22&body.active=false&body.count=null'),
            ]:
                gets.clear()
                posts.clear()
                result = run('list', *(arg for expr in args for arg in ('--where', expr)))
                assert result.returncode == 0 and json.loads(result.stdout) == [], result
                assert not posts and gets == prefix[:3] + ['-/list?' + query], gets
            case = 'intrinsic'
            machine = 'application/json;bdp=page'
            lines = 'application/jsonl'
            linked = row + b' \n'
            for fmt, mime, payload, code in [
                ('page', machine, page, 0),
                ('page', machine, b'{"items":[],"items":[]}', 5),
                ('page', machine, b'{"items":[' + row + b'],"next":"https://other/x"}', 5),
                ('page', machine, b'{"items":[],"next":"' + base.encode() + b'-/pages/t"}', 5),
                ('jsonl', lines, row + b'\n', 0),
                ('jsonl', lines, b'', 0),
                ('jsonl', lines, linked, 5),
                ('jsonl', lines, row + b'\n' + row + b'\n', 5),
                ('jsonl', lines, row + b'\n{', 5),
                ('jsonl', lines, row.replace(b'"a"', b'"sys/a"') + b'\n', 5),
                ('sse', '', b'', 1),
            ]:
                gets.clear()
                posts.clear()
                result = run('--output-format', fmt, 'list')
                print(mount, case, fmt, len(payload), result.returncode, flush=True)
                assert result.returncode == code, result.stderr
                assert not posts and gets == prefix[:3] + ([] if code == 1 else ['-/list'])
                assert result.stdout == (b'' if code else payload + (b'\n' if fmt == 'page' else b''))
        finally:
            server.shutdown()
            worker.join()
