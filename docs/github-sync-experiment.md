# GitHub Issue adapter tests

The GitHub repository example provides read-only access to issues and pull requests.
Write tests run only in a test binary against a local HTTP double with synthetic rows.
Run these from the workspace root.

```sh
python3 scripts/check-github-repository.py
python3 scripts/check-github-sync.py /tmp/sync-trace.json
```

The second script checks field preservation, explicit relationships, inclusive time
bounds, retry behavior and refusal of unsupported guards. The output is a local
test trace. Restart tests reuse the same disposable journal. A lost response
leaves an unresolved intent so retries cannot repeat a possibly committed write.
