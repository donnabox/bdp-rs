"""Fault injection on a private copy. Run with the same venv as check-authn.py."""
import fcntl
import json
import os
from pathlib import Path
import pty
import secrets
import select
import signal
import subprocess
import sys
import tempfile
import termios
import time

BDP = Path('target/debug/bdp').absolute()
FIXTURE = Path(__file__).with_name('authn-fixture.py')
# No real user interaction or external network. Log only lifecycle events.
HOOK = '''
    root = store.parent
    fault = (root/'mode').read_text()
    if op == 'cancelLogin':
        with (root/'cancelled').open('a') as f:
            print('cancel', file=f)
        return {}
    if fault == 'reuse':
        if op == 'login':
            return dict(kind='complete', account=next(store.iterdir()).name)
        if op == 'authorize':
            return dict(attempt='a', presentation=dict(kind='bearer', token='refused'))
    if fault == 'late':
        if op == 'login':
            import datetime as dt
            deadline = dt.datetime.now(dt.timezone.utc) + dt.timedelta(seconds=3)
            return dict(kind='pending', flow='private-sentinel',
                        verificationUri=issuer+'/verify', retryAfterSeconds=1,
                        expiresAt=deadline.isoformat())
        if op == 'continueLogin':
            import time
            time.sleep(3)
            (root/'continued').touch()
            return dict(kind='complete', account='late-account')
    if op == 'login':
        if fault == 'slow':
            (root/'started').write_text(str(os.getpid()))
            import time
            time.sleep(30)
        if fault == 'bad':
            return dict(kind='complete', account=[], detail=args['input']['token'])
        if fault == 'pending':
            return dict(kind='pending', flow=args['input']['token'],
                        verificationUri='https://untrusted.invalid/',
                        retryAfterSeconds=1, expiresAt='2099-01-01T00:00:00Z')
    if op == 'authorize' and fault == 'malformed':
        return dict(attempt='a', presentation=dict(kind='bearer', token=[]))
    if op == 'identity' and fault == 'invalid':
        return dict(kind='identified', issuer=[], subject={'token':'private-sentinel'})
'''


def exercise(root, url, secret):
    home = root/'home'
    env = dict(BDP_HOME=str(home))
    fixture = root/'fixture.py'
    marker = 'def call(op, args):'
    fixture.write_text(FIXTURE.read_text().replace(marker, marker+HOOK))
    subprocess.run([sys.executable, fixture, 'install', url], env=dict(env, TEST_ISSUER=url), check=True)
    catalog = home/'authn.json'
    original = catalog.read_text()
    entries = json.loads(original)
    entries[0]['freshAccounts'] = True
    catalog.write_text(json.dumps(entries))
    mode = home/'mode'
    mode.write_text('ok')

    rejected = secrets.token_hex(32)

    def safe(out):
        assert secret not in out and rejected not in out and 'private-sentinel' not in out

    def cli(*args, fail=False, data=None):
        proc = subprocess.run([BDP, *args], input=data, text=True, env=env,
                              capture_output=True, timeout=12)
        safe(proc.stdout + proc.stderr)
        assert (proc.returncode > 0 if fail else proc.returncode == 0), (args, proc.returncode)

    login = ['remote', 'login', 'test', '--provider', 'bearer', '--with-token', '--json']
    read = ['-R', 'test', 'capabilities']
    cli('remote', 'add', 'test', url)
    cli(*login, data=secret)
    cli(*read)
    registry = home/'remotes.json'
    prior = registry.read_bytes()
    accounts = set((home/'bearer').iterdir())
    cli(*login, fail=True, data=rejected)
    assert registry.read_bytes() == prior and set((home/'bearer').iterdir()) == accounts
    cli(*read)
    cli('remote', 'add', 'second', url)
    prior = registry.read_bytes()
    mode.write_text('reuse')
    cli('remote', 'login', 'second', '--provider', 'bearer', '--with-token', fail=True, data=rejected)
    cli(*login, fail=True, data=rejected)
    assert registry.read_bytes() == prior and set((home/'bearer').iterdir()) == accounts
    mode.write_text('ok')
    cli(*read)
    print('PASS rejected fresh and reused accounts preserve working access')
    for problem in ('bad', 'pending'):
        mode.write_text(problem)
        cli(*login, fail=True, data=secret)
        assert registry.read_bytes() == prior
    assert (home/'cancelled').read_text() == 'cancel\n'
    # Give the interaction a disposable controlling terminal. Keep both
    # public streams separate so a leaked flow handle fails the test.
    mode.write_text('late')
    master, slave = pty.openpty()

    def terminal():
        os.setsid()
        fcntl.ioctl(0, termios.TIOCSCTTY, 0)

    try:
        late = subprocess.Popen([BDP, 'remote', 'login', 'test', '--provider', 'oauth',
                                 '--device', '--json'], stdin=slave, preexec_fn=terminal,
                                stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, env=env)
        try:
            # Drain the private terminal before waiting for macOS to close it.
            if select.select([master], [], [], 6)[0]:
                os.read(master, 4096)
            out, err = late.communicate(timeout=10)
        finally:
            if late.poll() is None:
                late.kill()
    finally:
        os.close(slave)
        os.close(master)
    safe(out + err)
    assert (home/'continued').exists(), 'did not reach continueLogin'
    assert late.returncode > 0 and 'error' in json.loads(out)[0]
    assert registry.read_bytes() == prior
    mode.write_text('ok')
    cli(*read)
    print('PASS late continuation rejected and previous account still authorized')
    mode.write_text('malformed')
    cli(*read, fail=True)
    mode.write_text('invalid')
    cli('remote', 'whoami', 'test', '--json', fail=True)
    mode.write_text('ok')
    store = home/'bearer'
    store.rename(home/'preserved')
    try:
        cli(*login, fail=True, data=secret)
        assert registry.read_bytes() == prior
    finally:
        (home/'preserved').rename(store)
    cli(*read)
    print('PASS malformed login, pending cancellation, malformed presentation and identity, storage failure')
    mode.write_text('slow')
    with tempfile.TemporaryFile(mode='w+') as src:
        src.write(secret)
        src.seek(0)
        proc = subprocess.Popen([BDP, *login], env=env, stdin=src, stdout=subprocess.PIPE,
                                stderr=subprocess.PIPE, text=True)
        try:
            for _ in range(200):
                if (home/'started').exists():
                    break
                time.sleep(.025)
            child = int((home/'started').read_text())
            proc.send_signal(signal.SIGINT)
            out, err = proc.communicate(timeout=8)
            safe(out + err)
            assert proc.returncode > 0 and json.loads(out)[0]['error']['code'] == 'cancelled'
            assert registry.read_bytes() == prior
            for _ in range(100):
                try:
                    os.kill(child, 0)
                except ProcessLookupError:
                    break
                time.sleep(.02)
            else:
                raise AssertionError('provider survived cancellation')
        finally:
            if proc.poll() is None:
                proc.kill()
                proc.wait()
    mode.write_text('ok')
    cli(*read)
    # Without the local freshness guarantee, even an unknown handle
    # may be shared outside this registry. Do not ask the provider to delete it.
    catalog.write_text(original)
    cli(*login, fail=True, data=rejected)
    assert registry.read_bytes() == prior and accounts < set((home/'bearer').iterdir())
    cli(*read)
    print('PASS interrupted login, provider exit and preserved account')


if __name__ == '__main__':
    os.umask(0o077)
    with tempfile.TemporaryDirectory() as directory:
        root = Path(directory)
        token = root/'token'
        token.write_text(secrets.token_hex(32))
        server = subprocess.Popen([BDP, '--scope', 'rust:inmem:', 'serve', '--rc7',
                                   '--bind', '127.0.0.1:0', '--bearer-file', token],
                                  env=dict(BDP_HOME=str(root/'server')), stderr=subprocess.PIPE)
        try:
            line = server.stderr.readline().decode()
            assert 'serving BDP' in line
            exercise(root, line.split()[4], token.read_text())
        finally:
            server.terminate()
            server.wait(timeout=10)
