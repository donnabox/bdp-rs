"""Use locked files for the V3 Git reads, including in client_suite subprocesses."""
import json
import os
from pathlib import Path

vendor = Path(__file__).resolve().parents[3] / "third_party/bdp"
v3 = vendor / "spec/conformance/v3"
suite = os.environ["BDP_V3_SUITE"]
launchers = Path(os.environ.get("BDP_V3_LAUNCHERS", v3))
__path__ = [str(launchers / suite / "witness")]
named = vendor / "named"
lock = json.loads((v3 / "client/rc6-lock.json").read_bytes())


def read(path):
    import hashlib
    expected = lock["hashes"][path]
    data = (named / path).read_bytes()
    if hashlib.sha256(data).hexdigest() != expected:
        raise ValueError(path)
    return data


if suite == "client":
    from . import frozen
    if frozen.PIN != lock["pin"]:
        raise ValueError("unexpected named contract")
    frozen.read = read
elif suite == "service":
    from . import oracle

    def catalog(which, commit=None):
        if commit != lock["pin"]:
            raise ValueError("unexpected schema pin")
        return json.loads(read(oracle.pin()["catalogs"][which]))

    oracle._catalog = catalog
else:
    raise ValueError(suite)
