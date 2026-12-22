"""Ordered post-grant failures using the unchanged external provider and loopback only."""
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import secrets
import subprocess
import sys
import tempfile
import threading
from urllib.parse import parse_qs

BDP = Path('target/debug/bdp').absolute()
FIXTURE = Path(__file__).with_name('authn-fixture.py').absolute()


class Service(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def reply(self, doc):
        data = json.dumps(doc).encode()
        self.send_response(200)
        self.send_header('Content-Length', str(len(data)))
        self.send_header('Content-Type', 'application/json')
        self.end_headers()
        self.wfile.write(data)

    def do_POST(self):
        s = self.server
        args = parse_qs(self.rfile.read(int(self.headers['Content-Length'])).decode())
        if self.path != '/token' or args.get('client_secret') != [s.workload]:
            return self.send_error(403)
        resource = args['resource'][0]
        s.grants.append(resource)
        if resource == s.middle:
            s.trigger()
        self.reply(dict(token_type='Bearer', access_token=s.token))

    def do_GET(self):
        s = self.server
        if self.path.endswith('/sys/capabilities'):
            s.reads.append(self.path)
            if self.headers.get('Authorization') != 'Bearer '+s.token:
                return self.send_error(401)
            if self.path == '/middle/sys/capabilities' and s.change == 'late-remove':
                s.remove()
            if self.path == '/middle/sys/capabilities' and s.change == 'late-pin':
                s.change = 'pin'
            scope = dict(revisionModel='unversioned', idModel='reusable', storageClasses=[])
            return self.reply(dict(id=dict(id='sys/capabilities'), type='capabilities',
                                   body=dict(scope=scope, basis=dict(call={}, operations={}))))
        if self.headers.get('Authorization'):
            return self.send_error(403)
        if self.path == '/middle/' and s.change == 'down':
            return self.send_error(503)
        scope = 'changed' if self.path == '/middle/' and s.change == 'pin' else self.path
        self.reply(dict(scopeId=scope))


def exercise(s, home, fault):
    base = f'http://127.0.0.1:{s.server_port}'
    urls = {name: base+'/'+name for name in ('first', 'middle', 'last')}
    s.token, s.workload = secrets.token_hex(32), secrets.token_hex(32)
    s.middle = urls['middle']
    s.trigger = lambda: None
    s.change, s.grants, s.reads = None, [], []
    env = dict(BDP_HOME=str(home), TEST_ISSUER=base)
    subprocess.run([sys.executable, FIXTURE, 'install', *urls.values()], env=env, check=True)
    catalog = home/'authn.json'
    entries = json.loads(catalog.read_text())
    for entry in entries:
        if entry['id'] == 'machine':
            entry['freshAccounts'] = True
    catalog.write_text(json.dumps(entries))
    store = home/'machine'
    (store/'workload').write_text(s.workload)

    def cli(*args, fail=False):
        p = subprocess.run([BDP, *args], env=env, capture_output=True, timeout=25, text=True)
        assert all(v not in p.stdout+p.stderr for v in (s.token, s.workload))
        assert (p.returncode > 0 if fail else p.returncode == 0), args
        return json.loads(p.stdout)

    for name, url in urls.items():
        cli('remote', 'add', name, url, '--json')
    login = ['remote', 'login', '--provider', 'machine', '--json']
    cli(*login, 'middle')
    registry = home/'remotes.json'
    previous = json.loads(registry.read_bytes())['bindings']['middle']
    original = set(store.iterdir())
    s.grants.clear()
    s.reads.clear()

    def change():
        s.change = fault
        if fault in ('remove', 'replace'):
            cli('remote', 'remove', 'middle', '--json')
            if fault == 'replace':
                cli('remote', 'add', 'middle', s.middle, '--json')

    s.remove = lambda: cli('remote', 'remove', 'middle', '--json')
    s.trigger = change
    rows = cli(*login, 'first', 'middle', 'first', 'last', fail=True)
    assert isinstance(rows, list), (fault, 'batch aborted')
    assert [r['name'] for r in rows] == list(urls)
    assert rows[0]['provider'] == rows[2]['provider'] == 'machine'
    assert set(rows[1]) == {'name', 'error'}
    assert rows[1]['error']['code'] == ('unavailable' if fault == 'down' else 'conflict')
    assert s.grants == list(urls.values())
    assert s.reads.count('/middle/sys/capabilities') == int(fault.startswith('late-'))
    assert original < set(store.iterdir()) and len(set(store.iterdir()) - original) == 2
    bindings = json.loads(registry.read_bytes())['bindings']
    s.change = None
    if fault in ('remove', 'replace', 'late-remove'):
        assert 'middle' not in bindings
    else:
        assert bindings['middle'] == previous
        cli('-R', 'middle', 'capabilities', '--output-mode', 'json')
    for name in ('first', 'last'):
        cli('-R', name, 'capabilities', '--output-mode', 'json')
    print('PASS ordered outcomes, cleanup and retained bindings', fault)


if __name__ == '__main__':
    os.umask(0o077)
    with ThreadingHTTPServer(('127.0.0.1', 0), Service) as server:
        threading.Thread(target=server.serve_forever, daemon=True).start()
        try:
            for fault in ('pin', 'remove', 'replace', 'down', 'late-remove', 'late-pin'):
                with tempfile.TemporaryDirectory() as tmp:
                    exercise(server, Path(tmp), fault)
        finally:
            server.shutdown()
