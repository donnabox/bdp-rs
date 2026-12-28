"""The installed client must never enter the rehearsal parser or contact a target."""
import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
from threading import Thread


for mount in ('/', '/v-bdp/'):
    with tempfile.TemporaryDirectory() as home, socket.socket() as trap:
        trap.bind(('127.0.0.1', 0))
        trap.listen()
        trap.settimeout(.1)
        hits = []

        def listen():
            while True:
                try:
                    conn, _ = trap.accept()
                except TimeoutError:
                    continue
                except OSError:
                    return
                hits.append(True)
                conn.close()

        worker = Thread(target=listen, daemon=True)
        worker.start()
        url = f'http://127.0.0.1:{trap.getsockname()[1]}{mount}'
        saved = Path(home, 'connection.json')
        original = json.dumps(dict(store='remote:' + url, connectedAt='t')).encode()
        saved.write_bytes(original)
        env = dict(PATH=os.environ['PATH'], BDP_HOME=home, HOME=home)
        for args in (['--help'], ['--scope', url, 'scope'], ['--scope', 'rust:pg', 'serve']):
            result = subprocess.run([sys.argv[1], '--rc811', *args], capture_output=True,
                                    env=env, timeout=5)
            print(url, args, result.returncode, len(hits), flush=True)
            assert result.returncode == 1 and not result.stdout and b'--rc811' in result.stderr
            assert not hits and saved.read_bytes() == original
        status = subprocess.check_output([sys.argv[1], 'connect'], env=env, timeout=5)
        assert status.strip() == url.encode() and not hits
        trap.close()
        worker.join(timeout=1)
        assert not worker.is_alive()
