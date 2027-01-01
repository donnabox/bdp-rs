"""Owner regression with independent documents, digests and a valid Create request."""
from contextlib import contextmanager
from http.client import HTTPConnection
import json
import select
import os
from pathlib import Path
import shutil
from urllib.parse import quote
import socket
import subprocess as sp
import sys
import tempfile

BDP, provision, source, extension, digest, sample = sys.argv[1:]
wire = '0.2.3-rc.8.1.3'
request = json.loads(Path(sample).read_bytes())


def exercise(root, mount):
    home = root / 'home'
    home.mkdir(mode=0o700)
    docs = home / 'installation'
    docs.mkdir(mode=0o700)
    for name in ('model.md', 'core.md', 'extension.md'):
        shutil.copyfile(Path(source) / name, docs / name)
        (docs / name).chmod(0o600)
    conn = f'host={root} port=54836 dbname=postgres user=owner'
    psql = ['psql', '-XqAt', conn, '-v', 'ON_ERROR_STOP=1']

    def sql(statement):
        return sp.check_output(psql + ['-c', statement], text=True).strip()

    def state():
        return sql(''.join(f'select md5(row_to_json(t)::text) from {name} t order by 1;'
                           for name in ('resources', 'edges', 'bdp_call_frames', 'bdp_call_replay',
                                        'bdp_change_epochs', 'bdp_installations', 'bdp_server_identity')))

    args = [provision, docs, extension]
    catalog = json.loads(sp.check_output(args))
    assert sp.run(args + ['0' * 64], capture_output=True).returncode != 0
    script = sp.check_output(args + [digest])
    assert script.count(b'commit;') == 1
    # EOF after all rows have been staged, before final commit.
    sp.run(psql, input=script.split(b'commit;')[0], check=True)
    assert sql("select count(*) from pg_class where relnamespace='public'::regnamespace") == '0'
    epoch = sp.check_output(psql, input=script).decode().strip()
    pins = {k: v['id']['rev'] for k, v in catalog.items()
            if v['type'] in ('Package', 'PackageDefinition')}
    assert len(pins) == 6 and len(catalog) == 29
    assert json.loads(sql("select json_object_agg(id,rev) from resources")) == pins
    saved = state()
    assert sp.run(psql, input=script, capture_output=True).returncode != 0
    assert saved == state()
    descriptor = dict(extensionSha256=extension, catalogSha256=digest)
    cfg = dict(socket=str(root), port=54836, database='postgres', role='owner', epoch=epoch)
    manifest = home / 'server.json'
    env = dict(PATH=os.environ['PATH'], HOME=str(root), BDP_HOME=str(home))

    @contextmanager
    def server(settings, refuse=False):
        manifest.write_text(json.dumps(settings))
        manifest.chmod(0o600)
        with socket.socket() as listener:
            listener.bind(('127.0.0.1', 0))
            addr = f'127.0.0.1:{listener.getsockname()[1]}'
        url = f'http://{addr}{mount}/'
        command = [BDP, 'serve', '--store', 'rust:pg:' + conn, '--bind', addr, '--base-url', url]
        proc = sp.Popen(command, env=env, stdout=sp.PIPE, stderr=sp.PIPE)
        try:
            if refuse:
                assert proc.wait(timeout=5) != 0
                assert state() == saved
            else:
                assert select.select([proc.stdout], [], [], 10)[0]
                assert proc.stdout.readline().decode().strip() == url
            yield addr
        finally:
            if proc.poll() is None:
                proc.terminate()
            proc.communicate(timeout=5)

    for settings in (cfg, dict(cfg, installation=None),
                     dict(cfg, installation=dict(descriptor, extensionSha256='0' * 64)),
                     dict(cfg, installation=dict(descriptor, catalogSha256='0' * 64))):
        with server(settings, True):
            pass
    cfg['installation'] = descriptor
    # Matching documents alone cannot authorize a different database binding.
    sql("update bdp_installations set digest=repeat('0',64)")
    saved = state()
    with server(cfg, True):
        pass
    assert len(digest) == 64 and all(c in '0123456789abcdef' for c in digest)
    sql(f"update bdp_installations set digest='{digest}'")
    saved = state()
    for path in docs.iterdir():
        data = path.read_bytes()
        path.write_bytes(data + b' ')
        with server(cfg, True):
            pass
        path.write_bytes(data)

    def query(path, body=None, status=200):
        client = HTTPConnection(addr, timeout=5)
        try:
            headers = {'Accept': 'application/json', 'BDP-Version': wire}
            if body is not None:
                headers['Content-Type'] = 'application/json'
            client.request('GET' if body is None else 'POST', mount + '/' + path,
                           None if body is None else json.dumps(body), headers)
            response = client.getresponse()
            doc = json.load(response)
            assert response.status == status and response.headers['BDP-Version'] == wire
            if body is None:
                return doc
            assert doc['callId'] and doc['cause']
            return doc['outcome']
        finally:
            client.close()

    def read(url, accept):
        base = f'http://{addr}{mount}/'
        assert url.startswith(base)
        client = HTTPConnection(addr, timeout=5)
        try:
            client.request('GET', url[len('http://' + addr):],
                           headers={'Accept': accept, 'BDP-Version': wire})
            response = client.getresponse()
            assert response.status == 200 and response.headers['BDP-Version'] == wire
            return response.read().decode()
        finally:
            client.close()

    def inventory(name, rows):
        base = f'http://{addr}{mount}/'

        def markdown(url):
            text = read(url, 'text/markdown')
            front, prose = text[4:].split('\n---\n', 1)
            doc = json.loads(front)
            members = doc if isinstance(doc, list) else doc['items']
            assert prose.startswith(f'# {name.title()}\n\n') and '?revision=' not in prose
            for row in members:
                link = base + quote(row['id']['id'], safe='/')
                assert prose.count('](' + link + ')') == 1
                assert json.loads(read(link, 'application/json')) == row
            return doc

        url = base + '-/' + name
        assert [json.loads(line) for line in read(url, 'application/jsonl').splitlines()] == rows
        assert markdown(url) == rows
        first = url + '?bdp-page-size=1'
        page = json.loads(read(first, 'application/json;bdp=page'))
        assert page['items'] == rows[:1]
        assert markdown(first)['items'] == rows[:1]
        for expected in rows[1:]:
            page = markdown(page['next'])
            assert page['items'] == [expected]
        assert 'next' not in page

    def protected():
        points = {}
        for name, pin in pins.items():
            current = query(name)
            assert current['id'] == catalog[name]['id']
            assert current['body'] == catalog[name]['body']
            assert current == query(name + '?revision=' + pin)
            points[name] = current
        return points

    def reads(commit=False):
        client = dict(env, BDP_HOME=str(root / 'client'))
        def run(*args, exit_code=0):
            result = sp.run([BDP, *args], env=client, capture_output=True, timeout=15)
            assert result.returncode == exit_code, (args, result)
            return result.stdout

        run('connect', f'http://{addr}{mount}/')
        for verb in ('list', 'show', 'create', 'update', 'delete', 'export', 'import'):
            description = catalog['sys/packages/core/' + verb]['body']['about']
            assert description.encode() in run('core', verb, '--help')
        before = state()
        assert not run('--requested-by=probe','scope',exit_code=1)
        assert not run('update',live['id']['id'],'--requested-by=probe','--set-property','count=7',exit_code=1)
        assert '--requested-by' not in run('scope','--help').decode()
        assert json.loads(run('scope','--request-metadata','{"attribution":"probe"}'))['capabilities']
        for prefix in [(), ('core',)]:
            for args in [('list', '--where', 'count = 43'), ('show', 'a', '--select', '{}'),
                         ('list', '--select', '{}'), ('export', '--data-only'),
                         ('export', '--data-only=false', '--data-only=false'),
                         ('export', '--history', '--data-only'), ('export', '--data-only', '--history')]:
                assert not run(*prefix, *args, exit_code=1)
            assert b'no token' in run(*prefix, 'delete', '--help')
            assert b'--where is unavailable' in run(*prefix, 'list', '--help')
            whole = run(*prefix, 'export', '--data-only=false')
            assert json.loads(whole.splitlines()[0])['kind'] == 'export-begin'
        assert state() == before
        print('no service flags', mount or '/', addr, 'PASS', flush=True)
        key = live['id']['id']
        scan = '-/list?orderById=true'
        assert query(scan + '&limit=1') == [live]
        assert query(scan + '&afterId=' + quote(key, safe='')) == []
        assert query(scan + '&afterId=0&limit=0') == ([live] if key > '0' else [])
        for bad in ['orderById=false','orderById=true&orderById=true','afterId=a',
                    'orderById=true&afterId=a&afterId=b','orderById=true&afterId=a%2F..']:
            assert query('-/list?' + bad, status=400)['code'] == 'invalid-parameter'
        for prefix in [(), ('core',)]:
            assert not run(*prefix, 'list', '--scan', '--after-id', key, exit_code=1)
            assert not run(*prefix, 'list', '--after-id', key, exit_code=1)
            assert json.loads(run(*prefix,'list','--limit','1001'))['outcome']['value']==[live]
        old = key + '@' + created['id']['rev']
        assert json.loads(run('show', '--target', old)) == created
        identity = {'id': created['id'], 'type': created['type']}
        assert json.loads(run('show', old, '--include', '/id')) == identity
        omitted = json.loads(run('show', old, '--omit', '/body'))
        assert 'body' not in omitted and omitted['id'] == created['id']
        selected = json.loads(run('show', old, '--include', '/body', '--omit', '/metadata'))
        assert selected == dict(identity, body=created['body'])
        source = run('show', old, '--include', '/id', '--output-format', 'markdown')
        assert b'bodyOmitted' in source and created['id']['rev'].encode() in source
        for argv in [('list', '--include', '/body'), ('show', old, '--include', 'invalid'),
                     ('show', old, '--select', '{"omit":[],"omit":[]}')]:
            assert not run(*argv, exit_code=1)
        rows = run('--output-format', 'json', 'show', old, key, old)
        assert [json.loads(r) for r in rows.splitlines()] == [created, live, created]
        result = json.loads(run('list', '--limit', '1', '--output-format', 'json'))
        assert result['callId'] and result['cause'] and result['outcome']['value'] == [live]
        assert len(json.loads(run('list', '--include-system', '--limit', '2'))['outcome']['value']) == 2
        for args in [('show', key, '--target', old), ('show', key, 'bad@'),
                     ('list', '--include-system', '--include-system')]:
            assert not run(*args, exit_code=1)
        # Explicit literal Call uses the original operand and wire object.
        show = ('call', 'sys/packages/core/show', '--arg-json', 'target=' + json.dumps(created['id']))
        result = json.loads(run(*show))
        assert result['callId'] and result['cause'] and result['outcome']['value'] == created
        assert not run(*show, '--arg', 'target=ignored', exit_code=1)
        assert state() == stable
        # limit controls the history window, not the total walk.
        walk = json.loads(run('revisions', key, '--limit', '1'))
        assert walk == [created, live]
        assert not run('revisions', old, exit_code=1)
        assert not run('changes', '--after', '1', exit_code=1)
        assert not run('changes', '--limit', '0', exit_code=1)
        changes = list(map(json.loads, run('changes').splitlines()))
        assert len(changes) == 8 and changes[-1]['subject'] == live['id']
        previous = changes[-2]
        position = ['--epoch', previous['epoch'], '--after', str(previous['ordinal']), '--limit', '1']
        assert json.loads(run('--output-format', 'jsonl', 'changes', *position)) == changes[-1]
        event = run('changes', '--follow', *position)
        assert event.startswith(f"id: {previous['epoch']}:{changes[-1]['ordinal']}\n".encode())
        assert json.loads(event.split(b'data: ', 1)[1]) == changes[-1]
        assert not run('changes', '--epoch', previous['epoch'], '--after', str(changes[-1]['ordinal']))
        if commit:
            backup = root / 'current.jsonl'
            for args in [('export',), ('core', 'export', '--history=false', '--output-format', 'jsonl')]:
                raw = run(*args)
                rows = list(map(json.loads, raw.splitlines()))
                assert rows[0]['scope'] == f'http://{addr}{mount}/'
                assert rows[0]['changeEpoch'] == changes[-1]['epoch']
                assert rows[0]['changeOrdinal'] == changes[-1]['ordinal']
                assert raw.endswith(b'\n') and rows[-1]['count'] == 7 and len(rows) == 9
                assert live in rows and state() == stable
            backup.write_bytes(raw.rsplit(b'\n', 2)[0] + b'\n')
            args = ('import', '--file', str(backup), '--conflict', 'fail')
            assert not run(*args, exit_code=5) and state() == stable
            backup.write_bytes(raw)
            for cmd in [('core', *args, '--dry-run=true'), args]:
                report = json.loads(run(*cmd))
                assert report['unchanged'] == report['imported'] == 7 and state() == stable
            assert not run('export', '--history=true', exit_code=1)
            assert not run(*args, '--conflict=skip', exit_code=1)
        revision = live['id']['rev']
        for args in [('delete', key), ('core', 'delete', '--target', key, '--dry-run=true',
                                       '--if-revision', revision)]:
            reply = json.loads(run(*args))
            value = reply['outcome']['value']
            assert reply['callId'] and reply['cause']
            assert value['dryRun'] and value['affected'] == [{'id': key}]
            assert state() == stable
        for args in [('delete', old), ('delete', key, '--target', key),
                     ('delete', key, '--if-revision', revision, '--if-revision=' + revision),
                     ('delete', key, '--dry-run=false', '--dry-run=true')]:
            assert not run(*args, exit_code=1)
        assert not run('delete', key, '--if-affected', 'opaque', '--dry-run=false', exit_code=1)
        assert not run('delete', key, '--precondition', '[]', '--dry-run=false', exit_code=5)
        stale = json.loads(run('delete', key, '--if-revision', created['id']['rev'],
                               '--dry-run=false', exit_code=4))
        problem = stale['outcome']['problem']
        assert problem['status'] == 412 and problem['code'] == 'revision-mismatch'
        assert problem['retry'] == 'after-state-change' and state() == stable
        if commit:
            done = json.loads(run('core', 'delete', key, '--if-revision=' + revision, '--dry-run=false'))
            value = done['outcome']['value']
            assert not value['dryRun'] and value['affected'][0]['rev'] != revision
            assert state() != stable
            for prefix in [(), ('core',)]:
                problem = json.loads(run(*prefix, 'show', key, exit_code=4))
                assert problem['status'] == 410 and problem['code'] == 'resource-retired'
            assert json.loads(run('show', old)) == created
            history = json.loads(run('revisions', key, '-n', '1'))
            assert history[:-1] == walk and history[-1]['retired'] and history[-1]['body'] is None
            assert history[-1]['id'] == value['affected'][0]

    with server(cfg) as addr:
        before = protected()
        caps = query('-/capabilities')
        assert caps['intrinsics']['call'] == {}
        text = read(f'http://{addr}{mount}/-/capabilities', 'text/markdown')
        front, prose = text.split('\n---\n', 1)
        assert front.startswith('---\n') and json.loads(front[4:]) == caps
        assert '- Call\n' in prose and '- Import' in prose
        assert 'history false' in prose and 'atomic true' in prose
        assert f"maximum bytes {caps['intrinsics']['import']['maxBytes']}" in prose
        assert f"up to {caps['pages']['maxPageSize']} items" in prose
        assert f"at least {caps['pages']['minLifetimeSeconds']} seconds" in prose
        for name, kinds in [('types', ('BeadType', 'RelationshipType')), ('operations', ('Operation',))]:
            rows = query('-/' + name)
            assert len(rows) == len({r['id']['id'] for r in rows})
            assert {r['id']['id']: r for r in rows} == {k: v for k, v in catalog.items() if v['type'] in kinds}
            if name == 'operations':
                assert len(rows) == 12
                for row in rows:
                    assert row['body']['about']
                    assert query(row['id']['id']) == row
            inventory(name, rows)
        created = query('sys/packages/core/create/-/call', request)['value']
        change = created['body'].copy()
        key = next(k for k,v in change.items() if isinstance(v,(str,int)))
        change[key] += ' edited' if isinstance(change[key], str) else 1
        edit = {'arguments': {'target': {'id': created['id']['id']}, 'ifRevision': created['id']['rev'],
                              'body': {'kind': 'replace', 'value': change}}}
        live = query('sys/packages/core/update/-/call', edit)['value']
        assert live['body'] == change and live['id']['rev'] != created['id']['rev']
        stable = state()
        fault = query('sys/packages/core/update/-/call', edit, 412)['problem']
        assert fault['code'] == 'revision-mismatch' and fault['retry'] == 'after-state-change'
        assert state() == stable
        reads()
    with server(cfg) as addr:
        assert before == protected()
        assert query(quote(live['id']['id'])) == live and stable == state()
        reads(commit=True)
        assert before == protected()
    sql("update resources set metadata='{}' where id='sys/packages/core'")
    saved = state()
    with server(cfg, True):
        pass
    print('PASS', mount + '/', 'rollback, refusal, protected set, inventories, guards, reopen')


if __name__ == '__main__':
    if not __debug__ or ' 17.' not in sp.check_output(['initdb', '--version'], text=True):
        raise SystemExit('requires assertions and PostgreSQL 17')
    for prefix in ('', '/v-bdp'):
        with tempfile.TemporaryDirectory(dir='/tmp') as tmp:
            root = Path(tmp).resolve()
            db = root / 'db'
            sp.check_output(['initdb', '-D', db, '-U', 'owner', '--auth-local=trust',
                             '--auth-host=reject', '-E', 'UTF8', '--locale=C'])
            sp.check_output(['pg_ctl', '-D', db, '-l', root / 'log', '-o',
                             f"-h '' -p 54836 -k {root}", '-w', 'start'])
            try:
                exercise(root, prefix)
            finally:
                sp.check_output(['pg_ctl', '-D', db, '-m', 'fast', '-w', 'stop'])
                assert not (db / 'postmaster.pid').exists()
        assert not root.exists()
