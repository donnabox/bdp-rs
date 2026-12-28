"""Process regression for ordinary serve. Requires PostgreSQL 17 tools on PATH."""
import json
import os
from pathlib import Path
import socket
import subprocess as sp
import sys
import tempfile
import time
from http.client import HTTPConnection
from urllib.request import Request, ProxyHandler, build_opener

BDP = Path(sys.argv[1]).resolve(strict=True)
SQL = Path(__file__).resolve().parents[1] / 'crates/bdp-postgres/provision-kernel.sql'
WIRE = '0.2.3-rc.8.1.1'
http = build_opener(ProxyHandler({}))


def vary(headers):
    names = {name.strip().lower() for line in headers.get_all('Vary', [])
             for name in line.split(',')}
    assert {'accept', 'bdp-version'} <= names


def version_refusals(addr, path):
    for values, status, code in [(['0.2.3'], 406, 'unsupported-version'),
                                 ([''], 400, 'invalid-parameter'),
                                 ([WIRE, WIRE], 400, 'invalid-parameter')]:
        conn = HTTPConnection(addr, timeout=5)
        try:
            conn.putrequest('GET', path)
            conn.putheader('Accept', 'application/json')
            for value in values:
                conn.putheader('BDP-Version', value)
            conn.endheaders()
            reply = conn.getresponse()
            assert reply.status == status
            vary(reply.headers)
            assert reply.headers.get_content_type() == 'application/problem+json'
            body = json.load(reply)
            assert body['code'] == code and body['status'] == status and body['retry'] == 'never'
            assert not {'result', 'fault', 'callId', 'cause'} & body.keys()
        finally:
            conn.close()


def run(*args):
    return sp.check_output(args, text=True, stdin=sp.DEVNULL)


def exercise(root):
    home = root / 'home'
    home.mkdir(mode=0o700)
    config = home / 'server.json'
    conn = f'host={root} port=54836 dbname=postgres user=owner'

    def sql(*args):
        return run('psql', '-XqAt', conn, '-v', 'ON_ERROR_STOP=1', *args).strip()

    def snapshot():
        tables = ['resources', 'edges', 'bdp_call_frames', 'bdp_call_replay',
                  'bdp_installations', 'bdp_server_identity', 'bdp_change_epochs',
                  'bdp_page_windows', 'bdp_page_cuts', 'bdp_page_domains']
        # Compare only inside this process. Never print table data or keys.
        return sql('-c', "select relname,relfilenode from pg_class where "
                   "relnamespace='public'::regnamespace order by 1;" +
                   ''.join(f'select md5(row_to_json(t)::text) from {t} t order by 1;'
                           for t in tables))

    def serve(name, *, mount='', version=None, directory=home, extra=''):
        with socket.socket() as s:
            s.bind(('127.0.0.1', 0))
            addr = f'127.0.0.1:{s.getsockname()[1]}'
        url = f'http://{addr}{mount}/'
        args = [BDP, '--scope', 'rust:pg:' + conn + extra, 'serve',
                '--bind', addr, '--base-url', url]
        env = dict(PATH=os.environ['PATH'], HOME=str(root), BDP_HOME=str(directory))
        proc = sp.Popen(args, env=env, stdout=sp.PIPE, stderr=sp.PIPE)
        try:
            if version is None:
                assert proc.wait(timeout=5) != 0, name
            else:
                for _ in range(200):
                    if proc.poll() is not None:
                        raise RuntimeError(proc.stderr.read().decode())
                    try:
                        with socket.create_connection(('127.0.0.1', int(addr.split(':')[1])), .2):
                            break
                    except OSError:
                        time.sleep(.025)
                headers = {'Accept': 'application/json'}
                if version == WIRE:
                    headers['BDP-Version'] = WIRE
                with http.open(Request(url, headers=headers), timeout=5) as response:
                    assert json.load(response)['version'] == version
                    if version == WIRE:
                        assert response.headers.get_all('BDP-Version') == [WIRE]
                        vary(response.headers)
                if version == WIRE:
                    for suffix in ('capabilities', 'types', 'operations'):
                        with http.open(Request(url + '-/' + suffix, headers=headers), timeout=5) as response:
                            assert response.headers.get_all('BDP-Version') == [WIRE]
                            vary(response.headers)
                            body = json.load(response)
                            if suffix == 'capabilities':
                                with http.open(Request(url + '-/capabilities', headers={
                                        **headers, 'Accept': 'text/markdown'}), timeout=5) as md:
                                    vary(md.headers)
                                    assert md.headers.get_content_type() == 'text/markdown'
                                    assert md.headers.get_all('BDP-Version') == [WIRE]
                                    front, prose = md.read().decode().split('\n---\n', 1)
                                    assert front.startswith('---\n') and json.loads(front[4:]) == body
                                    assert prose.startswith('# Capabilities\n\n')
                                    assert 'history false' in prose and 'continuation false' in prose
                                    assert '- List\n' in prose and '- Revisions\n' in prose
                                    assert '- Import' not in prose and '- Call' not in prose
                                    assert 'SSE true' in prose and 'provenance true' in prose
                                assert 'list' in body['intrinsics'] and 'call' not in body['intrinsics']
                            else:
                                assert body == []
                    for suffix in ('', '-/capabilities', '-/types', '-/operations'):
                        version_refusals(addr, mount + '/' + suffix)
                    for command in (['connect', url], ['scope'], ['types'], ['operations'], ['list']):
                        out = sp.check_output([BDP, *command], env=env, timeout=10)
                        if command[0] in ('types', 'operations', 'list'):
                            assert json.loads(out) == []
                    for args in (['types'], ['operations'], ['revisions', 'a'], ['changes']):
                        result = sp.run([BDP, 'core', *args], env=env, timeout=10, capture_output=True)
                        assert result.returncode == 5 and not result.stdout, result.stderr
                        assert b'no visible Core member' in result.stderr, result.stderr
                    for name in ('list', 'types', 'operations'):
                        page = sp.check_output([BDP, '--output-format', 'page', name], env=env, timeout=10)
                        assert json.loads(page) == {'items': []}
                        source = sp.check_output([BDP, name, '--output-format=markdown'], env=env, timeout=10)
                        front, prose = source[4:].decode().split('\n---\n', 1)
                        if name == 'list':
                            assert json.loads(front) == {'items': []} and not prose
                        else:
                            assert json.loads(front) == []
                            assert prose == f'# {name.title()}\n\nNo visible {name}.\n'
                    assert sp.check_output([BDP, 'list', '--output-format', 'jsonl'], env=env, timeout=10) == b''
                    absent = sp.run([BDP, 'show', 'absent'], env=env, timeout=10, capture_output=True)
                    assert absent.returncode == 4 and json.loads(absent.stdout)['code'] == 'resource-not-found'
        finally:
            if proc.poll() is None:
                proc.terminate()
            proc.communicate(timeout=5)
        print('PASS', name)

    epoch = sql('-f', SQL)
    cfg = dict(socket=str(root), port=54836, database='postgres', role='owner', epoch=epoch)
    initial = snapshot()
    serve('no manifest')
    for name, data in [('wrong epoch', json.dumps(dict(cfg, epoch='wrong'))),
                       ('unknown', json.dumps(dict(cfg, extra=True))),
                       ('duplicate', '{"epoch":"a",' + json.dumps(cfg)[1:]),
                       ('bad JSON', '{'), ('wrong database', json.dumps(dict(cfg, database='other'))),
                       ('wrong port', json.dumps(dict(cfg, port=1))),
                       ('wrong role', json.dumps(dict(cfg, role='other')))]:
        config.write_text(data)
        config.chmod(0o600)
        serve(name)
        assert snapshot() == initial
    config.write_text(json.dumps(cfg))
    config.chmod(0o644)
    serve('unsafe permissions')
    config.chmod(0o600)
    serve('duplicate connection name', extra=' user=owner')
    serve('changed home', directory=root / 'other')
    for mount in ('', '/v-bdp'):
        serve(mount + '/kernel', mount=mount, version=WIRE)
        serve(mount + '/reopen', mount=mount, version=WIRE)
        assert snapshot() == initial
    config.rename(home / 'other.json')
    config.symlink_to('other.json')
    serve('symlink')
    config.unlink()
    serve('removed')
    assert snapshot() == initial
    sql('-c', 'create database old')
    conn = conn.replace('dbname=postgres', 'dbname=old')
    serve('legacy', version='0.2.3')


if __name__ == '__main__':
    if not __debug__ or ' 17.' not in run('initdb', '--version'):
        raise SystemExit('requires assertions and PostgreSQL 17')
    with tempfile.TemporaryDirectory(dir='/tmp') as tmp:
        root = Path(tmp).resolve()
        db = root / 'db'
        run('initdb', '-D', db, '-U', 'owner', '--auth-local=trust', '--auth-host=reject',
            '-E', 'UTF8', '--locale=C')
        run('pg_ctl', '-D', db, '-l', root / 'log', '-o', f"-h '' -p 54836 -k {root}", '-w', 'start')
        try:
            exercise(root)
        finally:
            run('pg_ctl', '-D', db, '-m', 'fast', '-w', 'stop')
            assert not (db / 'postmaster.pid').exists()
    print('PASS cleanup')
