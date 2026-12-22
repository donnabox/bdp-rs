"""Disposable PostgreSQL and OAuth integration test. Run with the fixture venv."""
import http.client
from authn_issuer import Issuer, PrivateServer
import json
import os
from pathlib import Path
import secrets
import subprocess
import sys
import tempfile
import threading
from urllib.parse import urlsplit

BDP = Path('target/debug/bdp').absolute()
FIXTURE = Path(__file__).with_name('authn-fixture.py').absolute()


def exercise(root, dsn, issuer):
    issuer.token = secrets.token_hex(32)
    issuer.workload = secrets.token_urlsafe()
    issuer.grants = []
    issuer.issuer = 'http://127.0.0.1:%d' % issuer.server_port
    secret = root/'token'
    secret.write_text(issuer.token)
    env = dict(BDP_HOME=str(root/'home'), TEST_ISSUER=issuer.issuer)
    rejected = secrets.token_hex(32)
    def cli(*args, fail=False, data=None):
        p = subprocess.run([BDP, *args], capture_output=True, env=env, text=True, input=data, timeout=20)
        for value in (issuer.token, issuer.workload, rejected):
            assert value not in p.stdout + p.stderr
        assert bool(p.returncode) == fail, (args, p.returncode, p.stderr)
        return p.stdout
    server = subprocess.Popen([BDP, '--scope', 'rust:pg:'+dsn, 'serve', '--rc7',
                               '--bind', '127.0.0.1:0', '--bearer-file', secret], stderr=subprocess.PIPE)
    try:
        line = server.stderr.readline().decode()
        assert 'serving BDP' in line, line
        url = issuer.resource = line.split()[4]
        subprocess.run([sys.executable, FIXTURE, 'install', url], env=env, check=True)
        # The disposable bearer provider creates a unique file for each login.
        catalog = root/'home/authn.json'
        entries = json.loads(catalog.read_text())
        entries[0]['freshAccounts'] = True
        catalog.write_text(json.dumps(entries))
        (root/'home/machine/workload').write_text(issuer.workload)
        cli('--scope', url, 'capabilities', fail=True)
        for values in [['wrong'], [issuer.token, 'wrong'], ['wrong', issuer.token]]:
            c = http.client.HTTPConnection('127.0.0.1', urlsplit(url).port, timeout=5)
            c.putrequest('GET', '/sys/capabilities')
            for value in values:
                c.putheader('Authorization', 'Bearer '+value)
            c.endheaders()
            response = c.getresponse()
            assert response.status == 401 and issuer.token.encode() not in response.read()
            c.close()
        cli('remote', 'add', 'other', url)
        for alias, provider, flag in [('human', 'bearer', '--with-token'), ('web', 'oauth', '--browser'),
                                      ('code', 'oauth', '--device'), ('bot', 'machine', None)]:
            cli('remote', 'add', alias, url)
            cli('remote', 'login', alias, '--provider', provider, *([flag] if flag else []),
                data=issuer.token if alias == 'human' else None)
            cli('-R', alias, 'capabilities', '--output-mode', 'json')
            cli('-R', alias, 'list', '--limit', '1', '--output-mode', 'json')
            cli('-R', 'other', 'list', fail=True)
            cli('remote', 'whoami', alias)
            print(alias, 'authenticated read and isolation passed', flush=True)
        registry = root/'home/remotes.json'
        before = registry.read_bytes()
        accounts = set((root/'home/bearer').iterdir())
        for name in ('other', 'human'):
            rows = json.loads(cli('remote', 'login', name, '--provider', 'bearer',
                                  '--with-token', '--json', fail=True, data=rejected))
            assert rows[0]['name'] == name and 'error' in rows[0]
            assert registry.read_bytes() == before
            assert set((root/'home/bearer').iterdir()) == accounts
            cli('-R', 'human', 'capabilities')
            cli('-R', 'other', 'capabilities', fail=True)
        cli('remote', 'login', 'human', '--provider', 'bearer', '--with-token', data=issuer.token)
        assert registry.read_bytes() != before
        cli('-R', 'human', 'capabilities')
        print('service refused initial and replacement logins, accepted valid replacement')
        assert len(issuer.grants) == 3
        issuer.deny = True
        for alias, method in [('web', ['--browser']), ('code', ['--device']), ('bot', [])]:
            cli('remote', 'login', alias, *method, fail=True)
            cli('-R', alias, 'capabilities')
        assert len(issuer.grants) == 3
        issuer.deny = False
        print('denied browser, device and machine replacement preserved previous accounts')
        cli('show', '//web/sys/capabilities', '//code/sys/capabilities', '--output-mode', 'json')
        cli('remote', 'logout', 'web')
        cli('-R', 'web', 'list', fail=True)
        cli('-R', 'code', 'list', '--limit', '1')
        cli('remote', 'login', 'other', '--token-env', 'EXAMPLE', fail=True)
        cli('remote', 'login', '--all', '--with-token', fail=True)
        # A URL does not borrow the named login, even at the same endpoint.
        cli('remote', 'default', 'other')
        cli('connect', 'human')
        cli('capabilities')
        cli('connect', url, fail=True)
        cli('capabilities')
        cli('disconnect')
        cli('capabilities', fail=True)
        cli('connect', url)
        cli('connect', 'human', fail=True)
        cli('capabilities', fail=True)
        cli('remote', 'login', '--provider', 'bearer', '--with-token', data=issuer.token)
        cli('capabilities')
        connected = registry.read_bytes()
        cli('remote', 'login', '--provider', 'bearer', '--with-token', fail=True, data=rejected)
        assert registry.read_bytes() == connected
        cli('capabilities')
        cli('remote', 'logout')
        cli('capabilities', fail=True)
        cli('disconnect')
        cli('connect', 'human')
        cli('capabilities')
        cli('disconnect')
        cli('remote', 'default', '--clear')
        print('named and anonymous connections, conflicts and fallback passed', flush=True)
        # Removing a name does not invoke logout, even with --force.
        credentials = set((root/'home/bearer').iterdir())
        assert len(credentials) == 2 and accounts < credentials
        cli('remote', 'default', 'human')
        cli('remote', 'remove', 'human', fail=True)
        cli('remote', 'remove', 'human', '--force')
        assert set((root/'home/bearer').iterdir()) == credentials
        cli('remote', 'add', 'human', url)
        cli('-R', 'human', 'capabilities', fail=True)
        # A connection generation and a name at the same URL never share a login.
        connection = root/'home/connection.json'
        connection.write_text(json.dumps(dict(store='remote:'+url, connectedAt='one')))
        cli('remote', 'login', '--provider', 'bearer', '--with-token', data=issuer.token)
        cli('capabilities', '--output-mode', 'json')
        cli('-R', 'human', 'capabilities', fail=True)
        cli('connect', 'human')
        cli('capabilities', fail=True)
        cli('disconnect')
        cli('capabilities')
        connection.write_text(json.dumps(dict(store='remote:'+url, connectedAt='two')))
        cli('capabilities', fail=True)
        assert json.loads(cli('remote', 'whoami', '--json')) == [{'state': 'unknown'}]
        # A tampered installation fails before input, including on re-use.
        catalog = root/'home/authn.json'
        good = catalog.read_text()
        entries = json.loads(good)
        entries[0]['sha256'] = '0' * 64
        catalog.write_text(json.dumps(entries))
        cli('remote', 'login', 'human', '--provider', 'bearer', '--with-token', data=issuer.token, fail=True)
        assert len(list((root/'home/bearer').iterdir())) == 3
        catalog.write_text(good)
        cli('remote', 'logout', 'code', '--revoke', fail=True)
        cli('-R', 'code', 'list', fail=True)
        cli('-R', 'bot', 'list', '--limit', '1')
        print('removal, unnamed connection, provider pin and revocation refusal passed')
        for file in (root/'home/remotes.json', root/'home/authn.json'):
            assert issuer.token not in file.read_text()
        assert 't' in subprocess.check_output(['psql', '-XAt', dsn, '-c',
            "select to_regclass('public.bdp_personal_remotes') is null"], text=True)
        print('mixed, logout, refusals and registry isolation passed')
    finally:
        server.terminate()
        server.wait(timeout=10)


if __name__ == '__main__':
    os.umask(0o077)
    with tempfile.TemporaryDirectory(dir='/tmp') as tmp, PrivateServer(('127.0.0.1', 0), Issuer) as issuer:
        root = Path(tmp)
        data = root/'data'
        subprocess.run(['initdb', '-D', data, '--no-locale', '-E', 'UTF8', '-A', 'trust'], check=True)
        subprocess.run(['pg_ctl', '-D', data, '-l', root/'log', '-o', f"-k {root} -h ''", '-w', 'start'], check=True)
        try:
            threading.Thread(target=issuer.serve_forever, daemon=True).start()
            exercise(root, f'host={root} dbname=postgres user={os.environ["USER"]}', issuer)
        finally:
            issuer.shutdown()
            subprocess.run(['pg_ctl', '-D', data, '-m', 'fast', '-w', 'stop'], check=True)
