# Credential helper v1 response fixtures

Copied byte for byte from [Beads #8971, commit 5d87a77bc486c4dc2bde17df83a34272de3cf8a7](https://github.com/gastownhall/beads/tree/5d87a77bc486c4dc2bde17df83a34272de3cf8a7/internal/creds/testdata/credhelper). The upstream [MIT license](LICENSE) applies.

The Rust client reads responses. The corpus includes all 15 valid and 48 invalid response files. The 32 request files exercise helper implementations and are excluded. The executable loopback test independently checks the requests emitted by this client.

Preserve the original paths and bytes, including malformed UTF-8 and the BOM. When updating the pin, verify the Git blob IDs against the upstream tree, then regenerate SHA256SUMS in path order and check the counts. The normal CLI test suite checks every listed digest and parser outcome without a network connection.
