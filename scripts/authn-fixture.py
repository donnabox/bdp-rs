#!/usr/bin/env python3
"""Loopback only. Disposable plaintext state, never use for real credentials."""
import hashlib
import json
import os
from pathlib import Path
import sys
from urllib.parse import urlsplit

VERSION = 'beads.credential/v1'


def reply(kind, **fields):
    print(json.dumps(dict(apiVersion=VERSION, kind=kind, **fields)))
    sys.exit(int(kind == 'CredentialError'))


def slot(state, account, resource):
    return state / hashlib.sha256(json.dumps([account, resource]).encode()).hexdigest()


def main():
    os.umask(0o077)
    _, action = sys.argv
    assert action in ('login', 'get', 'logout')
    req = json.loads(os.environ.pop('BEADS_CREDENTIAL_REQUEST'))
    assert not any(k.startswith(('BD_', 'BDP_', 'BEADS_')) for k in os.environ)
    assert req['kind'] == 'CredentialRequest' and req['apiVersion'] == VERSION
    assert req['action'] == action and req['interactive'] == (action == 'login')
    assert req['client']['name'] in ('bd', 'bdp') and req['client']['version']
    resource = req['resource']
    u = urlsplit(resource)
    assert u.scheme == 'http' and u.hostname == '127.0.0.1'
    assert req['origin'] == f'http://127.0.0.1:{u.port}'
    cfg = req['config']
    state, account = Path(cfg['state']), cfg['account']
    file = slot(state, account, resource)
    assert state.is_absolute() and state.stat().st_mode & 0o077 == 0
    with (state / 'events').open('a') as log:
        print('refresh' if req['refresh'] else action, file.name, file=log)
    if not req['refresh']:
        assert 'challenge' not in req and 'refused_token_sha256' not in req
    if action != 'get':
        if cfg.get('mode') == 'get-only':
            reply('CredentialError', error='unsupported_action')
        if action == 'logout':
            file.unlink(missing_ok=True)
        elif cfg.get('mode') == 'interactive':
            assert sys.stdin.isatty() and sys.stderr.isatty()
            print('Approve disposable login?', file=sys.stderr, flush=True)
            if input() != 'yes':
                reply('CredentialError', error='access_denied')
        reply('Status')
    assert sys.stdin.read() == ''
    if not file.is_file():
        reply('CredentialError', error='interaction_required')
    token = file.read_text()
    if req['refresh']:
        assert req['refused_token_sha256'] == hashlib.sha256(token.encode()).hexdigest()
        if cfg.get('mode') == 'rotate':
            assert req['challenge'] == dict(scheme='Bearer', error='invalid_token', realm='local')
            file.with_suffix('.next').replace(file)
            token = file.read_text()
    if cfg.get('mode') == 'oversize':
        print(token * 65537)
        return
    reply('Credential', access_token=token, subject=account+'\u202e\x1b')


if __name__ == '__main__':
    main()
