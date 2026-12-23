# Credential helper v1 response fixtures

Copied byte for byte from [Beads #8839, commit fac8f9107897d8bd51cd23bc1197f2767b5c70a8](https://github.com/gastownhall/beads/tree/fac8f9107897d8bd51cd23bc1197f2767b5c70a8/internal/creds/testdata/credhelper). The upstream [MIT license](LICENSE) applies.

The Rust client reads responses. The corpus includes all 13 valid and 40 invalid response files. The 30 request files exercise helper implementations and are excluded. The executable loopback test independently checks the requests emitted by this client.

Preserve the original paths and bytes, including malformed UTF-8 and the BOM. When updating the pin, verify the Git blob IDs against the upstream tree, then regenerate SHA256SUMS in path order and check the counts. The normal CLI test suite checks every listed digest and parser outcome without a network connection.
