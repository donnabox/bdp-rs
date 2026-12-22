"""Offline registration and first-use trust with no live services."""
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import subprocess
import tempfile
import threading

BDP = Path('target/debug/bdp').absolute()


class Service(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        s = self.server
        s.events.append((self.path, 'Authorization' in self.headers))
        if self.path == '/team/':
            s.entered.set()
            if not s.resume.wait(10):
                return self.send_error(503)
            if not s.descriptor:
                return self.send_error(503)
            doc = s.descriptor
        elif self.path == '/team/sys/capabilities':
            scope = dict(revisionModel='unversioned', idModel='reusable', storageClasses=[])
            doc = dict(id=dict(id='sys/capabilities'), type='capabilities',
                       body=dict(scope=scope, basis=dict(call={}, operations={})))
        elif self.path == '/team/-/operations':
            doc = [dict(id=dict(id='sys/packages/core/show'), type='operation',
                        body=dict(memberName='show', packageAuthority=dict(
                            scope='uri', id='https://pkg.gastownhall.dev/core')))]
        elif self.path == '/team/folder/doc?revision=missing':
            return self.send_error(404)
        elif self.path.startswith('/team/folder/doc'):
            doc = dict(id=dict(id='folder/doc', rev='r1'), body=dict(title='pinned'))
        else:
            return self.send_error(404)
        data = json.dumps(doc).encode()
        self.send_response(200)
        self.send_header('Content-Type', 'application/json')
        self.send_header('Content-Length', str(len(data)))
        self.end_headers()
        self.wfile.write(data)


def exercise(server, home):
    env = dict(BDP_HOME=home)
    url = f'http://127.0.0.1:{server.server_port}/team'
    server.events = []
    server.entered = threading.Event()
    server.resume = threading.Event()
    server.resume.set()
    server.descriptor = None

    def cli(*args, fail=False):
        p = subprocess.run([BDP, *args, '--output-mode', 'json'], env=env, timeout=8,
                           capture_output=True)
        if fail:
            assert p.returncode > 0, args
            return
        assert p.returncode == 0, args
        return json.loads(p.stdout)

    add = ['remote', 'add', 'West', url]
    show = ['remote', 'show', 'West']
    read = ['-R', 'West', 'capabilities']
    initial = cli(*add)
    assert all(k not in initial for k in ['scope', 'projectId', 'protocol'])
    assert cli(*show) == initial and cli('remote', 'list') == [initial]
    assert not server.events
    cli(*read, fail=True)
    assert cli(*show) == initial
    good = dict(scopeId='scope-A', projectId='project-A')
    server.descriptor = good
    cli(*read)
    pinned = cli(*show)
    assert pinned['scope'] == 'scope-A' and pinned['projectId'] == 'project-A'
    assert pinned['protocol'] == 'bdp'
    for changed in [dict(good, scopeId='other'), dict(good, projectId='other'),
                    dict(scopeId='scope-A'), dict(projectId='project-A'), None]:
        server.events.clear()
        server.descriptor = changed
        cli(*read, fail=True)
        assert server.events == [('/team/', False)] and cli(*show) == pinned
    print('PASS offline add/list/show, failed discovery, first-use pins, changed and missing identities')
    server.descriptor = good
    path = '//West/folder/doc'
    assert cli('show', path+'@r1')['body']['title'] == 'pinned'
    for rev in ['missing', 'mismatch']:
        server.events.clear()
        cli('show', path+'@'+rev, fail=True)
        assert [event for event in server.events if 'folder/doc' in event[0]] == [
            ('/team/folder/doc?revision='+rev, False)]
    print('PASS exact pinned GET, missing version and response mismatch without head retry')
    cli('remote', 'remove', 'West')
    cli(*add)
    server.descriptor = good
    server.entered.clear()
    server.resume.clear()
    with subprocess.Popen([BDP, *read], env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE) as child:
        try:
            assert server.entered.wait(5)
            cli('remote', 'remove', 'West')
            cli(*add)
        finally:
            server.resume.set()
        child.communicate(timeout=8)
        assert child.returncode > 0 and cli(*show) == initial
    print('PASS concurrent removal and same-name, same-URL replacement')


if __name__ == '__main__':
    os.umask(0o077)
    with tempfile.TemporaryDirectory() as root, ThreadingHTTPServer(('127.0.0.1', 0), Service) as server:
        threading.Thread(target=server.serve_forever, daemon=True).start()
        try:
            exercise(server, root)
        finally:
            server.shutdown()
