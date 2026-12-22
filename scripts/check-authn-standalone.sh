#!/usr/bin/env bash
# Launch a separate issuer process using only new, disposable loopback data.
set -euo pipefail
umask 077
bdp=${1:-"$PWD/target/debug/bdp"}
python="$PWD/target/auth-venv/bin/python"
dir=$(mktemp -d)
export BDP_HOME="$dir/home"
cleanup() {
    if [[ -n ${issuer:-} ]]; then kill "$issuer" 2>/dev/null || true; fi
    if [[ -n ${server:-} ]]; then kill "$server" 2>/dev/null || true; fi
    wait || true
    "$python" -c 'import shutil,sys; shutil.rmtree(sys.argv[1])' "$dir"
}
trap cleanup EXIT
"$python" -c 'import secrets; print(secrets.token_hex(32))' >"$dir/token"
"$bdp" --scope rust:inmem: serve --rc7 --bind 127.0.0.1:0 --bearer-file "$dir/token" 2>"$dir/server" &
server=$!
for i in {1..100}; do
    if [[ -s "$dir/server" ]] && grep -q 'serving BDP' "$dir/server"; then break; fi
    sleep .1
done
url=$(awk '/serving BDP/{print $5; exit}' "$dir/server")
[[ $url == http://127.0.0.1:* ]]
"$python" scripts/authn_issuer.py "$url" "$dir/token" --workload-file "$dir/workload" >"$dir/issuer" &
issuer=$!
for i in {1..100}; do
    if [[ -s "$dir/issuer" ]]; then break; fi
    sleep .1
done
[[ -s "$dir/issuer" ]]
TEST_ISSUER="$(cat "$dir/issuer")" "$python" scripts/authn-fixture.py install "$url"
mv "$dir/workload" "$BDP_HOME/machine/workload"
"$bdp" remote add west "$url" >/dev/null
for method in browser device machine; do
    if [[ "$method" == machine ]]; then
        "$bdp" remote login west --provider machine >/dev/null
    else
        "$bdp" remote login west --provider oauth --"$method" >/dev/null
    fi
    "$bdp" -R west capabilities >/dev/null
    "$bdp" remote logout west >/dev/null
    echo "PASS standalone issuer $method"
done
