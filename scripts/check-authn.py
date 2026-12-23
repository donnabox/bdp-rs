"""Run with python3 -B scripts/check-authn.py [--postgres]. No network outside loopback."""
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import pty
import runpy
import secrets
import select
import subprocess
import sys
import tempfile
import threading

BDP = Path(os.getenv('BDP_TEST_BINARY', 'target/debug/bdp')).resolve()
HELPER = Path(__file__).with_name('authn-fixture.py').resolve()
slot = runpy.run_path(str(HELPER))['slot']


class Service(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        s = self.server
        auth = self.headers.get('Authorization')
        if self.path.endswith('/sys/capabilities'):
            key = self.path.removesuffix('/sys/capabilities')
            s.reads.append(key)
            if key == '/middle' and s.remove:
                s.remove()
            if s.forbid:
                return self.send_error(403)
            if auth not in s.allowed.get(key, set()):
                self.send_response(401)
                self.send_header('WWW-Authenticate', 'Basic realm="private"')
                self.send_header('WWW-Authenticate', 'Bearer realm="local", error="invalid_token", ignored="no"')
                self.end_headers()
                return
            scope = dict(revisionModel='unversioned', idModel='reusable', storageClasses=[])
            doc = dict(id=dict(id='sys/capabilities'), type='capabilities',
                       body=dict(scope=scope, basis=dict(call={}, operations={})))
        else:
            assert auth is None
            if self.path == '/v-bdp/':
                return self.send_error(404)
            doc = dict(scopeId=s.scope or self.path)
        data = json.dumps(doc).encode()
        self.send_response(200)
        self.send_header('Content-Length', str(len(data)))
        self.send_header('Content-Type', 'application/json')
        self.end_headers()
        self.wfile.write(data)


def exercise(root, base, s=None, service_token=None):
    home, state = root/'home', root/'state'
    home.mkdir()
    state.mkdir()
    env = dict(BDP_HOME=str(home), PATH=os.environ['PATH'], BD_PRIVATE='bad', BEADS_PRIVATE='bad')
    tokens = set()
    catalog = []
    mounts = ['', '/v-bdp', '/middle'] if s else ['']
    if s:
        s.allowed = {m: set() for m in mounts}
        s.reads, s.remove, s.forbid, s.scope = [], None, False, None
    for account, mode in [('work', ''), ('other', 'get-only'), ('bad', ''), ('rotate', 'rotate'),
                          ('big', 'oversize'), ('human', 'interactive')]:
        config = dict(account=account, state=str(state), mode=mode)
        catalog.append(dict(id=account, helper=str(HELPER), resources=[base+m for m in mounts], config=config))
        for m in mounts:
            token = secrets.token_hex(32)
            if account not in ('bad', 'rotate'):
                if s:
                    s.allowed[m].add('Bearer '+token)
                else:
                    token = service_token
            tokens.add(token)
            slot(state, account, base+m).write_text(token)
    (home/'authn.json').write_text(json.dumps(catalog))

    def cli(*args, fail=False, interactive=False):
        if interactive:
            master, slave = pty.openpty()
            with subprocess.Popen([BDP, *args], env=env, stdin=slave, stdout=subprocess.PIPE, stderr=slave) as p:
                prompt = b''
                while b'Approve disposable login?' not in prompt:
                    assert select.select([master], [], [], 4)[0], 'missing prompt'
                    prompt += os.read(master, 4096)
                os.write(master, b'yes\n')
                out = p.communicate(timeout=15)[0].decode()
                os.close(slave)
                os.close(master)
        else:
            p = subprocess.run([BDP, *args], env=env, capture_output=True, timeout=20, text=True)
            out = p.stdout
            assert all(t not in p.stderr for t in tokens)
        assert all(t not in out for t in tokens)
        assert (p.returncode > 0 if fail else p.returncode == 0), args
        if '--json' in args:
            return json.loads(out)

    def login(alias, account, **kw):
        return cli('remote', 'login', alias, '--provider', account, '--json', **kw)[0]

    def read(alias, **kw):
        cli('-R', alias, 'capabilities', **kw)

    events = state/'events'
    for name in ['one', 'two', 'anon', 'shared']:
        cli('remote', 'add', name, base)
    assert len(cli('remote', 'providers', 'one', '--json')) == len(catalog)
    err = cli('remote', 'login', 'one', '--json', fail=True)['error']
    assert err['code'] == 'ambiguous' and '--provider' in err['message'] and 'work' in err['message']
    assert not events.exists()
    assert login('one', 'work')['bound']
    assert len(events.read_text().splitlines()) == 2
    assert login('two', 'other')['helperLogin'] == 'unsupported'
    read('one')
    read('two')
    read('anon', fail=True)
    registry = home/'remotes.json'
    before = registry.read_bytes()
    for account in ['bad', 'big']:
        login('one', account, fail=True)
        assert before == registry.read_bytes()
        read('one')
    assert all(t not in registry.read_text() for t in tokens)
    who = cli('remote', 'whoami', 'one', 'two', '--json')
    assert [row['providerReportedSubject'] for row in who] == ['work', 'other']
    assert all(row['state'] == 'unknown' for row in who)
    login('shared', 'work')
    file = slot(state, 'work', base)
    token = file.read_text()
    rows = cli('remote', 'logout', 'shared', 'one', '--json')
    assert all(row['aliases'] == ['one', 'shared'] and row['helperLogout'] == 'completed' for row in rows)
    assert events.read_text().count('logout ') == 1
    assert cli('remote', 'whoami', 'shared', '--json')[0]['state'] == 'signedOut'
    assert not cli('remote', 'logout', 'shared', '--json', fail=True)[0]['removed']
    file.write_text(token)
    read('one', fail=True)
    assert cli('remote', 'login', 'one', '--json')[0]['provider'] == 'work'
    read('one')
    login('shared', 'human', interactive=True)
    read('shared')
    assert cli('remote', 'logout', 'two', '--json')[0]['helperLogout'] == 'unsupported'
    read('two', fail=True)
    assert slot(state, 'other', base).exists()
    if not s:
        cli('-R', 'one', 'list', '--limit', '1')
        print('PASS PostgreSQL service, protected replacement and account isolation')
        return
    cli('remote', 'add', 'mounted', base+'/v-bdp')
    login('mounted', 'work')
    read('mounted')
    cli('remote', 'logout', 'one')
    read('one', fail=True)
    read('mounted')
    assert not slot(state, 'work', base).exists()
    assert slot(state, 'work', base+'/v-bdp').exists()
    s.scope = 'replaced'
    read('shared', fail=True)
    s.scope = None
    s.forbid = True
    count = len(events.read_text().splitlines())
    read('mounted', fail=True)
    assert len(events.read_text().splitlines()) == count+1
    s.forbid = False
    fresh = secrets.token_hex(32)
    tokens.add(fresh)
    slot(state, 'rotate', base).with_suffix('.next').write_text(fresh)
    s.allowed[''].add('Bearer '+fresh)
    count = len(s.reads)
    login('one', 'rotate')
    assert len(s.reads) == count+2 and events.read_text().splitlines()[-1].startswith('refresh ')
    read('one')
    cli('remote', 'add', 'middle', base+'/middle')
    s.remove = lambda: cli('remote', 'remove', 'middle')
    rows = cli('remote', 'login', 'one', 'middle', 'shared', '--provider', 'other', '--json', fail=True)
    assert [r['name'] for r in rows] == ['one', 'middle', 'shared']
    assert rows[0]['bound'] and rows[1]['error']['code'] == 'conflict' and rows[2]['bound']
    print('PASS helper actions, PTY, accounts, mounts, replacement, oversize, sharing, refresh, 403 and ordered conflicts')


def postgres(root):
    data = root/'data'
    subprocess.run(['initdb', '-D', data, '--no-locale', '-E', 'UTF8', '-A', 'trust'], check=True)
    subprocess.run(['pg_ctl', '-D', data, '-l', root/'log', '-o', f"-k {root} -h ''", '-w', 'start'], check=True)
    try:
        token = secrets.token_hex(32)
        secret = root/'secret'
        secret.write_text(token)
        scope = f'rust:pg:host={root} dbname=postgres user={os.environ["USER"]}'
        server = subprocess.Popen([BDP, '--scope', scope, 'serve', '--rc7', '--bind', '127.0.0.1:0',
                                   '--bearer-file', secret], stderr=subprocess.PIPE)
        try:
            line = server.stderr.readline().decode()
            assert 'serving BDP' in line
            exercise(root, line.split()[4], service_token=token)
        finally:
            server.terminate()
            server.wait(timeout=10)
    finally:
        subprocess.run(['pg_ctl', '-D', data, '-m', 'fast', '-w', 'stop'], check=True)


if __name__ == '__main__':
    os.umask(0o077)
    with tempfile.TemporaryDirectory(dir='/tmp') as tmp, ThreadingHTTPServer(('127.0.0.1', 0), Service) as server:
        threading.Thread(target=server.serve_forever, daemon=True).start()
        try:
            exercise(Path(tmp), f'http://127.0.0.1:{server.server_port}', server)
        finally:
            server.shutdown()
    if '--postgres' in sys.argv:
        with tempfile.TemporaryDirectory(dir='/tmp') as tmp:
            postgres(Path(tmp))
