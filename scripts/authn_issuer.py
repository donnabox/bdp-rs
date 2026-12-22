"""Disposable simulated issuer for the independent HTTP/2 authn child."""
import argparse
import base64
import hashlib
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
import os
from pathlib import Path
import secrets
from urllib.parse import parse_qsl, urlencode, urlsplit


class PrivateServer(HTTPServer):
    def handle_error(self, request, client_address):
        # Never log request paths, parameters, or exceptions from private requests.
        pass


class Issuer(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def send(self, **data):
        self.send_response(400 if 'error' in data else 200)
        self.end_headers()
        self.wfile.write(json.dumps(data).encode())

    def do_GET(self):
        s = self.server
        args = dict(parse_qsl(urlsplit(self.path).query))
        assert args['resource'] == s.resource and args['code_challenge_method'] == 'S256'
        if getattr(s, 'deny', False):
            return self.send(error='access_denied')
        s.challenge = args['code_challenge']
        s.redirect = args['redirect_uri']
        s.code = secrets.token_urlsafe()
        self.send_response(302)
        self.send_header('Location', s.redirect+'?'+urlencode(dict(state=args['state'], code=s.code, iss=s.issuer)))
        self.end_headers()

    def do_POST(self):
        args = dict(parse_qsl(self.rfile.read(int(self.headers['Content-Length'])).decode()))
        s = self.server
        if self.path == '/verify':
            s.approved = not getattr(s, 'deny', False) and args['user_code'] == s.user_code
            return self.send(ok=s.approved)
        assert args['resource'] == s.resource and args['client_id'] == 'test'
        if self.path == '/device':
            s.approved = False
            s.user_code, s.device_code = secrets.token_urlsafe(), secrets.token_urlsafe()
            return self.send(device_code=s.device_code, user_code=s.user_code,
                             interval=1, expires_in=60, verification_uri=s.issuer+'/verify')
        assert self.path == '/token'
        grant = args['grant_type']
        if grant == 'authorization_code':
            assert args['code'] == s.code and args['redirect_uri'] == s.redirect
            s.code = None
            proof = hashlib.sha256(args['code_verifier'].encode()).digest()
            assert base64.urlsafe_b64encode(proof).decode().rstrip('=') == s.challenge
        elif grant.endswith(':device_code'):
            assert args['device_code'] == s.device_code
            if not s.approved:
                return self.send(error='authorization_pending')
            s.device_code = None
        else:
            assert grant == 'client_credentials' and args['client_secret'] == s.workload
        if getattr(s, 'deny', False):
            return self.send(error='access_denied')
        s.grants.append(grant)
        self.send(access_token=s.token, token_type='Bearer', expires_in=120)


if __name__ == '__main__':
    if not __debug__:
        raise SystemExit('test fixture requires assertions')
    parser = argparse.ArgumentParser()
    parser.add_argument('resource')
    parser.add_argument('token_file', type=Path)
    parser.add_argument('--workload-file', type=Path)
    parser.add_argument('--deny', action='store_true')
    args = parser.parse_args()
    os.umask(0o077)
    if urlsplit(args.resource).hostname != '127.0.0.1' or args.token_file.stat().st_mode & 0o077:
        parser.error('requires loopback resource and disposable private token file')
    with PrivateServer(('127.0.0.1', 0), Issuer) as server:
        server.resource = args.resource
        server.token = args.token_file.read_text().rstrip('\n')
        server.deny = args.deny
        server.grants = []
        server.workload = secrets.token_urlsafe()
        if args.workload_file:
            with args.workload_file.open('x') as f:
                f.write(server.workload)
        server.issuer = 'http://127.0.0.1:%d' % server.server_port
        print(server.issuer, flush=True)
        server.serve_forever()
