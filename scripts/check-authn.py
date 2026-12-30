"""Run with python3 -B scripts/check-authn.py [--postgres]. No network outside loopback."""
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import pty
import runpy
import secrets
import select
import signal
import shutil
import time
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

    def do_POST(self):
        self.server.writes.append(self.path)
        self.rfile.read(int(self.headers['Content-Length']))
        self.send_error(401)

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
        try:
            self.wfile.write(data)
        except ConnectionError:
            pass


def exercise(root, base, s=None, service_token=None):
    home, state = root/'home', root/'state'
    home.mkdir()
    state.mkdir()
    env = dict(BDP_HOME=str(home), PATH=os.environ['PATH'], BD_PRIVATE='bad', BEADS_PRIVATE='bad')
    env.update(AWS_PROFILE='test-profile', FOO_PROFILE='ordinary', GT_ROOT='bad',
               DOLT_REMOTE_USER='bad', DOLT_REMOTE_PASSWORD='bad', OTHER_PRIVATE='bad')
    tokens = set()
    catalog = []
    mounts = ['', '/v-bdp', '/middle', '/unnamed', '/Mount/'] if s else ['']
    if s:
        s.allowed = {m: set() for m in mounts}
        s.reads, s.remove, s.forbid, s.scope = [], None, False, None
    for account, mode in [('work', ''), ('other', 'get-only'), ('bad', ''), ('rotate', 'rotate'),
                          ('big', 'oversize'), ('human', 'interactive')]:
        config = dict(account=account, state=str(state), mode=mode)
        if account == 'work':
            config['check_env'] = 'true'
        if account == 'other':
            config['client_secret_env'] = 'OTHER_PRIVATE'
        catalog.append(dict(id=account, helper=str(HELPER), resources=[base+m for m in mounts], config=config))
        for m in mounts:
            token = secrets.token_hex(32)
            if account not in ('bad', 'rotate'):
                if s:
                    s.allowed.setdefault(m.rstrip('/'), set()).add('Bearer '+token)
                else:
                    token = service_token
            tokens.add(token)
            slot(state, account, base+m).write_text(token)
    catalog.append(dict(catalog[0], id='same'))
    catalog.append(dict(catalog[0], id='conflict', config=dict(catalog[0]['config'], extra='different')))
    # Both root spellings reach the same HTTP routes but have different
    # helper resources, even with identical account and configuration.
    root_file = slot(state, 'work', base+'/')
    root_token = secrets.token_hex(32) if s else service_token
    tokens.add(root_token)
    root_file.write_text(root_token)
    if s:
        s.allowed[''].add('Bearer '+root_token)
    catalog.append(dict(catalog[0], id='root', resources=[base+'/']))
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
        reads = len(s.reads) if s else 0
        failure = login('one', account, fail=True)
        if account == 'bad':
            assert failure['error']['code'] == 'rejected'
            if s:
                assert len(s.reads) == reads+1
        assert before == registry.read_bytes()
        read('one')
    assert all(t not in registry.read_text() for t in tokens)
    who = cli('remote', 'whoami', 'one', 'two', '--json')
    assert [row['providerReportedSubject'] for row in who] == ['work', 'other']
    assert all(row['state'] == 'unknown' for row in who)
    file = slot(state, 'work', base)
    token = file.read_text()
    file.with_suffix('.rewrite').touch()
    count = len(events.read_text().splitlines())
    assert login('shared', 'same')['helperLogin'] == 'reused'
    assert events.read_text().splitlines()[count:] == ['get '+file.name]
    before = registry.read_bytes()
    log = events.read_bytes()
    assert login('shared', 'conflict', fail=True)['error']['code'] == 'conflict'
    assert events.read_bytes() == log
    file.with_suffix('.deny').touch()
    p = subprocess.run([BDP, 'remote', 'login', 'shared', '--provider', 'work', '--json'],
                       env=env, capture_output=True, text=True, timeout=20)
    assert p.returncode and 'remote logout one' in json.loads(p.stdout)[0]['error']['message']
    assert 'check profile' in p.stderr and 'sign in again' in p.stderr
    assert 'TRAILER' not in p.stderr and len(p.stderr)<4400 and '\x1b' not in p.stderr and '\u202e' not in p.stderr
    file.with_suffix('.deny').unlink()
    if s:
        s.forbid = True
        login('shared', 'work', fail=True)
        s.forbid = False
    assert before == registry.read_bytes() and file.read_text() == token
    read('shared')
    read('one')
    file.with_suffix('.rewrite').unlink()
    rows = cli('remote', 'logout', 'shared', 'one', '--json')
    assert all(row['aliases'] == ['one', 'shared'] and row['helperLogout'] == 'completed' for row in rows)
    assert events.read_text().count('logout ') == 1
    assert cli('remote', 'whoami', 'shared', '--json')[0]['state'] == 'signedOut'
    assert not cli('remote', 'logout', 'shared', '--json', fail=True)[0]['removed']
    file.write_text(token)
    read('one', fail=True)
    assert cli('remote', 'login', 'one', '--json')[0]['provider'] == 'work'
    read('one')
    cli('remote', 'add', 'explicit', base+'/')
    def eligible(alias):
        return {r['id'] for r in cli('remote', 'providers', alias, '--json') if r['eligible']}
    assert eligible('explicit') == {'root'} and 'root' not in eligible('one')
    assert cli('remote', 'show', 'one', '--json')['uri'] == base
    assert cli('remote', 'show', 'explicit', '--json')['uri'] == base+'/'
    assert login('explicit', 'root')['helperLogin'] == 'completed'
    assert events.read_text().splitlines()[-2:] == ['login '+root_file.name, 'get '+root_file.name]
    read('one')
    assert events.read_text().splitlines()[-1] == 'get '+file.name
    read('explicit')
    assert events.read_text().splitlines()[-1] == 'get '+root_file.name
    assert cli('remote', 'logout', 'explicit', '--json')[0]['aliases'] == ['explicit']
    assert not root_file.exists() and file.read_text() == token
    read('explicit', fail=True)
    read('one')
    login('shared', 'human', interactive=True)
    read('shared')
    assert cli('remote', 'logout', 'two', '--json')[0]['helperLogout'] == 'unsupported'
    read('two', fail=True)
    assert slot(state, 'other', base).exists()
    # Work on a disposable executable so no checkout or installed helper is modified.
    exe = root/'upgrade-helper'
    shutil.copyfile(HELPER, exe)
    exe.chmod(0o700)
    catalog.append(dict(catalog[0], id='upgrade', helper=str(exe),
                        config=dict(account='upgraded', state=str(state))))
    (home/'authn.json').write_text(json.dumps(catalog))
    upgraded = slot(state, 'upgraded', base)
    upgraded.write_text(token)
    for name in ('old', 'sibling'):
        cli('remote', 'add', name, base)
        login(name, 'upgrade')
    def replace_helper():
        with exe.open('a') as script:
            script.write('\n# synthetic replacement\n')
    def legacy():
        data = json.loads(registry.read_text())
        record = data['bindings']['old']
        record.pop('configuration')
        record.pop('executable')
        registry.write_text(json.dumps(data))
    replace_helper()
    prior = events.read_bytes()
    read('old', fail=True)
    cli('remote', 'login', 'old', '--json', fail=True)
    assert events.read_bytes() == prior
    upgraded.with_suffix('.rewrite').touch()
    upgraded.with_suffix('.deny').touch()
    old_registry = registry.read_bytes()
    login('old', 'upgrade', fail=True)
    assert old_registry == registry.read_bytes()
    upgraded.with_suffix('.deny').unlink()
    assert login('old', 'upgrade')['helperLogin'] == 'reused'
    read('old')
    read('sibling', fail=True)
    assert cli('remote', 'login', 'old', '--json')[0]['helperLogin'] == 'reused'
    assert upgraded.read_text() == token
    upgraded.with_suffix('.rewrite').unlink()
    row = cli('remote', 'logout', 'old', '--json')[0]
    assert row['aliases'] == ['old', 'sibling'] and row['helperLogout'] == 'completed'
    assert not upgraded.exists()
    upgraded.write_text(token)
    assert login('old', 'upgrade')['helperLogin'] == 'completed'
    legacy()
    read('old')
    assert login('old', 'upgrade')['helperLogin'] == 'reused'
    legacy()
    replace_helper()
    prior = events.read_bytes()
    assert login('old', 'upgrade', fail=True)['error']['code'] == 'conflict'
    row = cli('remote', 'logout', 'old', '--json')[0]
    assert row['removed'] and row['helperLogout'] == 'skippedUntrusted'
    assert events.read_bytes() == prior and upgraded.exists()
    cli('remote', 'login', 'old', '--json', fail=True)
    assert login('old', 'upgrade')['helperLogin'] == 'completed'
    read('old')
    print('PASS helper upgrade, failed reapproval, shared logout and legacy recovery')
    if not s:
        cli('-R', 'one', 'list', '--limit', '1')
        print('PASS PostgreSQL service, protected replacement and account isolation')
        return
    # Only explicitly selected unnamed accounts participate in URL logout.
    cli('connect', base+'/unnamed', '--protocol', 'bdp')
    env['BDP_NO_PERSONAL_REMOTES'] = 'yes'
    prior = events.read_bytes()
    cli('remote','login',base,'--provider','work','--json',fail=True)
    assert events.read_bytes() == prior
    assert cli('remote','login',base+'/unnamed','--provider','work','--json')[0]['bound']
    prior = events.read_bytes()
    for endpoint in [base, base+'/unnamed/']:
        row = cli('remote','whoami',endpoint,'--json')[0]
        assert type(row['unboundLogins']) is int and row['unboundLogins'] == 0 and row['loginState'] == 'signedOut'
        row = cli('remote','logout',endpoint,'--json',fail=True)[0]
        assert type(row['alsoRemoved']) is int and row['alsoRemoved'] == 0 and row['removed'] is False
    for bad in [base+'/unnamed?', base+'/unnamed#',base.replace('://','://bad@')]:
        cli('remote','logout',bad,'--json',fail=True)
    cli('remote','logout',base+'/unnamed','one','--json',fail=True)
    assert events.read_bytes() == prior
    for verb in ['whoami','logout','login']:
        cli('remote',verb,'--json',fail=True)
    assert events.read_bytes() == prior
    assert cli('remote','whoami',base+'/unnamed','--json')[0]['name']==base+'/unnamed'
    assert cli('remote','logout',base+'/unnamed','--json')[0]['removed']
    before = events.read_bytes()
    repeat = cli('remote','logout',base+'/unnamed','--json')[0]
    assert repeat['removed'] is False and repeat['alsoRemoved'] == 0
    assert events.read_bytes() == before
    del env['BDP_NO_PERSONAL_REMOTES']
    cli('disconnect')
    # A disconnected exact URL can recover. Neither a sibling nor a
    # failed protected check can redirect or publish the selection.
    url = base + '/unnamed'
    before = events.read_bytes()
    reads = len(s.reads)
    read(url, fail=True)
    cli('remote', 'login', url + '/', '--provider', 'work', fail=True)
    assert len(s.reads) == reads and events.read_bytes() == before
    # This fixture deletes its account on logout. Supply a new disposable
    # session for each explicit attempt, as an interactive helper would.
    def fresh_session():
        value = secrets.token_hex(32)
        tokens.add(value)
        s.allowed['/unnamed'].add('Bearer '+value)
        slot(state, 'work', url).write_text(value)
    fresh_session()
    s.forbid = True
    try:
        login(url, 'work', fail=True)
    finally:
        s.forbid = False
    assert cli('remote','whoami',url,'--json')[0]['loginState'] == 'signedOut'
    assert len(s.reads) == reads+1 and not slot(state, 'work', url).exists()
    fresh_session()
    assert login(url, 'work')['bound']
    read(url)
    assert s.reads[-1] == '/unnamed'
    assert cli('remote','logout',url,'--json')[0]['removed']
    read('one')
    cli('remote', 'add', 'slash', base.upper()+'/Mount/')
    assert login('slash', 'work')['bound']
    assert events.read_text().splitlines()[-1] == 'get '+slot(state, 'work', base+'/Mount/').name
    read('slash')
    cli('remote', 'add', 'mounted', base+'/v-bdp')
    login('mounted', 'work')
    read('mounted')
    cli('remote', 'logout', 'one')
    read('one', fail=True)
    read('mounted')
    assert not slot(state, 'work', base).exists()
    assert slot(state, 'work', base+'/v-bdp').exists()
    s.writes = []
    prior = len(events.read_text().splitlines())
    cli('-R', 'mounted', 'call', 'sys/packages/test/mutate', fail=True)
    assert len(s.writes) == 1 and len(events.read_text().splitlines()) == prior+1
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
    prior = len(events.read_text().splitlines())
    login('one', 'rotate')
    assert [line.split()[0] for line in events.read_text().splitlines()[prior:]] == ['login','get','refresh']
    assert len(s.reads) == count+2 and events.read_text().splitlines()[-1].startswith('refresh ')
    slot(state, 'rotate', base).write_text(fresh)
    read('one')
    cli('remote', 'add', 'middle', base+'/middle')
    login('middle', 'work')
    # Three independent accounts. Interrupt while verifying the middle
    # protected read, then during its noninteractive get and logout.
    for op in ['login', 'whoami', 'logout']:
        middle = slot(state, 'work', base+'/middle')
        blocked = state/'blocked'
        release = threading.Event()
        if op == 'login':
            def stop():
                blocked.touch()
                release.wait(10)
            s.remove = stop
        else:
            block = middle.with_suffix('.block-'+('get' if op=='whoami' else 'logout'))
            block.touch()
        before = json.loads(registry.read_bytes())['bindings']['shared']
        prior = len(events.read_text().splitlines())
        master, slave = pty.openpty()
        with subprocess.Popen([BDP, 'remote', op, 'mounted', 'middle', 'shared', '--json'],
                              env=env, stdin=slave, stdout=subprocess.PIPE, stderr=slave) as proc:
            for _ in range(500):
                if blocked.exists() or proc.poll() is not None:
                    break
                time.sleep(.01)
            assert blocked.exists(), op
            proc.send_signal(signal.SIGINT)
            out = proc.communicate(timeout=4)[0]
            release.set()
            assert proc.returncode
        os.close(slave)
        os.close(master)
        rows = json.loads(out)
        assert [r['name'] for r in rows] == ['mounted','middle','shared']
        assert 'error' not in rows[0] and [r['error']['code'] for r in rows[1:]] == ['cancelled']*2
        if op == 'whoami':
            assert all(row['state'] == 'unavailable' for row in rows[1:])
        if op == 'logout':
            assert not rows[1]['removed'] and rows[1]['aliases'] == []
            assert not json.loads(registry.read_bytes())['bindings']['middle'].get('signed_out', False)
            assert not rows[2]['removed'] and rows[2]['aliases'] == rows[2]['directories'] == []
            assert rows[2]['revocation'] == 'notRequested'
        assert json.loads(registry.read_bytes())['bindings']['shared'] == before
        assert len(events.read_text().splitlines()) == prior+2
        blocked.unlink()
        s.remove = None
        if op != 'login':
            block.unlink()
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
        server = subprocess.Popen([BDP, '--store', scope, 'serve', '--rc7', '--bind', '127.0.0.1:0',
                                   '--bearer-file', secret], env={'BDP_HOME':str(root/'server-home')}, stderr=subprocess.PIPE)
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
