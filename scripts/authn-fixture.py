#!/usr/bin/env python3
"""Loopback only. Disposable plaintext state, never use for real credentials."""
import hashlib
import json
import os
from pathlib import Path
import sys
import time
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
    if cfg.get('check_env'):
        assert os.environ['AWS_PROFILE'] == 'test-profile' and os.environ['FOO_PROFILE'] == 'ordinary'
        assert not set(os.environ).intersection(['DOLT_REMOTE_USER', 'DOLT_REMOTE_PASSWORD', 'GT_ROOT', 'OTHER_PRIVATE'])
    file = slot(state, account, resource)
    assert state.is_absolute() and state.stat().st_mode & 0o077 == 0
    with (state / 'events').open('a') as log:
        print('refresh' if req['refresh'] else action, file.name, file=log)
    if (file.with_suffix('.block-'+action)).exists():
        (state/'blocked').touch()
        time.sleep(12)
    if action == 'login' and file.with_suffix('.rewrite').exists():
        file.write_text('overwritten')
    if action == 'get' and file.with_suffix('.deny').exists():
        print('check\x1b profile\u202e ' + 'retry '*20000 + 'TRAILER', file=sys.stderr)
        reply('CredentialError', error='interaction_required', error_description='sign in again')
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
        if action == 'login' and (state/'session-info').exists():
            reply('Status', provider=dict(id='example.session',name='Session Demo'))
        reply('Status')
    assert sys.stdin.read() == ''
    if not file.is_file():
        reply('CredentialError', error='interaction_required')
    token = file.read_text()
    if req['refresh']:
        assert req['refused_token_sha256'] == hashlib.sha256(token.encode()).hexdigest()
        if cfg.get('mode') == 'rotate':
            assert req['challenge'] == dict(scheme='Bearer', error='invalid_token', realm='local')
            reply('Credential', access_token=file.with_suffix('.next').read_text(), expires_in=5)
    if (state/'echo-field').exists():
        field = (state/'echo-field').read_text()
        value = token if field == "direct" else token[:4]+'\u202e'+token[4:]
        reply("Credential", access_token=token, subject="label "+value,
              provider=dict(id=token if field == "id" else "example.demo",name=value if field!="id" else "Demo"))
    if cfg.get('mode') == 'oversize':
        print(token * 65537)
        return
    reply('Credential', access_token=token, subject=account+'\u202e\x1b')


if __name__ == '__main__':
    main()
