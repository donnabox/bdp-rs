"""Disposable loopback-only authn test child. Never use real credentials."""
import hashlib
import json
import os
from pathlib import Path
import secrets
import shlex
import sys
from urllib.parse import urlsplit

SIGNATURES = {
    'describe': (['resource'], 'Offer'),
    'login': (['resource', 'input', 'issuer?', 'previousAccount?'], 'LoginStep'),
    'authorize': (['target', 'method', 'proofUri', 'rejection?'], 'Authorization'),
    'identity': (['target'], 'Identity'),
    'logout': (['target', 'revoke?'], 'LogoutResult'),
    'continueLogin': (['flow'], 'LoginStep'),
    'cancelLogin': (['flow'], 'Receipt'),
}


def install(resources):
    root = Path(os.environ['BDP_HOME'])
    root.mkdir(mode=0o700, exist_ok=True)
    assert root.is_absolute() and not root.stat().st_mode & 0o077
    assert all(urlsplit(r).hostname == '127.0.0.1' for r in resources)
    exe = sys.executable
    script = str(Path(__file__).resolve())
    def digest(path):
        return hashlib.sha256(Path(path).read_bytes()).hexdigest()
    catalog = []
    for name, methods, transport in [('bearer', ['provision'], 'pipe'),
                                      ('oauth', ['browser', 'device'], 'stdio'),
                                      ('machine', ['machine'], 'pipe')]:
        issuer = None if name == 'bearer' else os.getenv('TEST_ISSUER')
        if name != 'bearer' and not issuer:
            continue
        store = root / name
        store.mkdir(mode=0o700)
        args = [exe, '-I', script, str(store), json.dumps(resources), json.dumps(methods), issuer or '']
        catalog.append(dict(id=name, methods=methods, resources=resources, issuer=issuer,
                            endpoint=transport+':'+shlex.join(args), sha256=digest(exe),
                            files={script: digest(script)}))
    with (root / 'authn.json').open('x') as f:
        json.dump(catalog, f)


def oauth(method, resource):
    """Synthetic user agent, issuer and callback on loopback. No browser UI."""
    import base64
    import http.client
    import time
    from urllib.parse import urlencode, parse_qs
    from http.server import BaseHTTPRequestHandler, HTTPServer
    import threading
    assert urlsplit(issuer).hostname == '127.0.0.1'

    def request(path, **fields):
        c = http.client.HTTPConnection('127.0.0.1', urlsplit(issuer).port, timeout=5)
        c.request('POST', path, urlencode(fields), {'Content-Type': 'application/x-www-form-urlencoded'})
        return json.loads(c.getresponse().read())

    params = dict(client_id='test', resource=resource)
    if method == 'browser':
        state = secrets.token_urlsafe()
        verifier = secrets.token_urlsafe(48)
        challenge = base64.urlsafe_b64encode(hashlib.sha256(verifier.encode()).digest()).decode().rstrip('=')

        class Callback(BaseHTTPRequestHandler):
            def log_message(self, *args):
                pass

            def do_GET(self):
                query = parse_qs(urlsplit(self.path).query)
                assert query['state'] == [state] and query['iss'] == [issuer]
                self.server.code = query['code'][0]
                self.send_response(200)
                self.end_headers()

        with HTTPServer(('127.0.0.1', 0), Callback) as callback:
            redirect = 'http://127.0.0.1:%d/callback' % callback.server_port
            callback.timeout = 5
            thread = threading.Thread(target=callback.handle_request)
            thread.start()
            c = http.client.HTTPConnection('127.0.0.1', urlsplit(issuer).port, timeout=5)
            c.request('GET', '/authorize?' + urlencode(dict(params, redirect_uri=redirect, state=state,
                      response_type='code', code_challenge_method='S256', code_challenge=challenge)))
            response = c.getresponse()
            location = response.getheader('Location')
            assert response.status == 302 and location.startswith(redirect+'?')
            c = http.client.HTTPConnection('127.0.0.1', callback.server_port, timeout=5)
            c.request('GET', '/callback?' + urlsplit(location).query)
            assert c.getresponse().status == 200
            thread.join()
            params.update(grant_type='authorization_code', redirect_uri=redirect,
                          code_verifier=verifier, code=callback.code)
    elif method == 'device':
        device = request('/device', **params)
        params.update(grant_type='urn:ietf:params:oauth:grant-type:device_code', device_code=device['device_code'])
        time.sleep(device['interval'])
        assert request('/token', **params)['error'] == 'authorization_pending'
        # Simulate the user entering the code at the disposable verification endpoint.
        assert request('/verify', user_code=device['user_code'])['ok']
        time.sleep(device['interval'])
    else:
        assert method == 'machine'
        params.update(grant_type='client_credentials', client_secret=(store/'workload').read_text())
    result = request('/token', **params)
    assert result['token_type'] == 'Bearer'
    return result['access_token']


def call(op, args):
    target = args.get('target', {})
    resource = target.get('resource', args.get('resource'))
    assert resource in resources
    if op == 'describe':
        return dict(methods=methods, canIdentify=True, canRevoke=False, acceptsNonce=False)
    if op == 'login':
        data = args['input']
        assert data['kind'] in methods
        token = data['token'] if data['kind'] == 'provision' else oauth(data['kind'], resource)
        account = secrets.token_hex(16)
        with (store / account).open('x') as f:
            json.dump([resource, token], f)
        return dict(kind='complete', account=account)
    account = target['account']
    assert len(account) == 32 and account.isalnum()
    file = store / account
    if file.exists():
        saved, token = json.loads(file.read_text())
        assert saved == resource
    if op == 'logout':
        file.unlink(missing_ok=True)
        return dict(removed=True, revocation='unsupported' if args['revoke'] else 'notRequested')
    if op == 'identity':
        return dict(kind='unknown' if file.exists() else 'signedOut')
    assert op == 'authorize' and args['proofUri'].startswith(resource+'/')
    assert '?' not in args['proofUri'] and '#' not in args['proofUri']
    return dict(attempt=secrets.token_hex(16), presentation=dict(kind='bearer', token=token))


def reply(path, body):
    if path == '/sys/capabilities':
        return {'id': {'id': 'sys/capabilities'}, 'type': 'capabilities',
                'body': {'basis': {'call': {}, 'operations': {}},
                         'scope': dict(revisionModel='unversioned', idModel='reusable', storageClasses=[])}}
    if path == '/-/operations':
        return [dict(id=dict(id='sys/packages/authn/'+k),
                     body=dict(packageAuthority=dict(id='authn', rev='0.1.0'),
                               signature=dict(parameters=p, result=r)))
                for k, (p, r) in SIGNATURES.items()]
    assert path.startswith('/sys/packages/authn/') and path.endswith('/-/call')
    value = call(path.split('/')[-3], json.loads(body)['arguments'])
    return dict(callId=secrets.token_hex(16), cause='test', outcome=dict(kind='success', value=value))


def serve():
    import h2.connection
    import h2.config
    import h2.events
    fd = os.getenv('BDP_USP_FD')
    read, write = (int(fd), int(fd)) if fd else (0, 1)
    h = h2.connection.H2Connection(config=h2.config.H2Configuration(client_side=False, header_encoding='utf-8'))
    h.initiate_connection()
    os.write(write, h.data_to_send())
    requests = {}
    while chunk := os.read(read, 65536):
        for event in h.receive_data(chunk):
            if isinstance(event, h2.events.RequestReceived):
                requests[event.stream_id] = [dict(event.headers)[':path'], bytearray()]
            if isinstance(event, h2.events.DataReceived):
                requests[event.stream_id][1].extend(event.data)
                h.acknowledge_received_data(event.flow_controlled_length, event.stream_id)
            if isinstance(event, h2.events.StreamEnded):
                try:
                    data = reply(*requests.pop(event.stream_id))
                except Exception:
                    data = dict(outcome=dict(kind='failure', error='refused'))
                h.send_headers(event.stream_id, [(':status', '200'), ('content-type', 'application/json')])
                h.send_data(event.stream_id, json.dumps(data).encode(), end_stream=True)
        os.write(write, h.data_to_send())


if __name__ == '__main__':
    os.umask(0o077)
    if sys.argv[1] == 'install':
        install(sys.argv[2:])
    else:
        store, resources, methods, issuer = Path(sys.argv[1]), json.loads(sys.argv[2]), json.loads(sys.argv[3]), sys.argv[4]
        serve()
