# Windows split release candidate

This is a manual release preparation path, not an Actions auto-publisher. Ordinary Windows distribution still builds the monolithic image for legacy CI; only stable tags through v0.5.x may publish that ZIP. Starting at v0.6.0 (including v0.6.0-rc1), tag CI uses a non-release label for the monolithic test ZIP and skips publishing it. Never tag a split release to stage it.

1. Use a reviewed source commit on a clean native x64 Windows checkout. Check that both binary roles use the separately reviewed production public-key pins. The tool refuses to proceed while the list is empty. Keep all output in a restricted local workspace, or a restricted store explicitly approved for the candidate. Do not upload production candidate bytes to public repository Actions artifacts.
2. Install the same pinned cryptography dependency as the fixture script. Run `uv run --with cryptography==50.0.0 tools/stage_split_release.py stage <new-stage-dir>`. This builds both locked release roles and stages their shared runtime. Record the source commit and transfer only the exact `laztty-runtime.json` bytes to the authorized offline signer. Do not add a newline or reserialize. Neither the signing key nor its credentials go into this tool, a repository workflow, or a command argument.
3. Receive the raw 64-byte detached Ed25519 signature, then run `uv run --with cryptography==50.0.0 tools/stage_split_release.py assemble <stage-dir> <signature-file> <new-candidate-dir> 0.6.0`. Save its SHA-256 beside the source commit. The candidate directory contains only the ZIP and Scoop manifest for distribution. No tag, publish, or bucket update occurs.
4. On an isolated standard Windows desktop, check that the exact candidate launches, accepts shell input, returns visible output and can reattach. Test fresh Scoop install, update from the unmodified public version with its real manifest, and reset. Keep the observed digest and results for approval. Test fixtures are not production release evidence.
5. Once separately authorized to publish, run `uv run --with cryptography==50.0.0 tools/stage_split_release.py verify <candidate-dir> 0.6.0 <accepted-zip-sha256>` immediately before uploading. After explicit approval, promote those exact two files through a manually curated release targeting the reviewed source commit (no build step); verify remote asset hashes before public Scoop cutover. Apply version, URL, hash and `bin` together. Do not publish or advance the bucket based only on a green CI run or a fixture-key trial.

For a split release candidate such as `0.6.0-rc1`, pass that exact version to assemble and verify. If publication is separately authorized, mark it as a prerelease; do not advance the stable Scoop bucket.

## Approved CI signer (alternative to offline signing)

The CI signer replaces **only** the detached-signature handoff in step 2. The production
Windows builder and candidate ZIP remain private. Neither the signing workflow nor
its PR fixture publishes releases or advances Scoop. On this public repository the
four image hashes, source SHA, manifest and returned signature are public; if those
are confidential too, use the offline signer instead.

**Once, before enabling.** Land the reviewed signer on protected `main`. Review and pin
the production **public** Ed25519 key in `APPROVED_KEYS` before building. Configure
the GitHub Environment `laztty-release-signing`: allow exactly the branch `main`
(no tag or wildcard), require at least one named human user to review deployments,
and disable administrator bypass. Only then register `LAZTTY_MANIFEST_SEED_B64`
as an **environment** secret: base64 of the 32 raw private-key bytes, not PEM or an SSH
file. Never use a repository/org secret of the same name, paste a key into an input,
or send it to a contributor. Required reviewers are available on public repositories
on GitHub Free, Pro and Team; see [GitHub environment rules](https://docs.github.com/en/actions/reference/workflows-and-actions/deployments-and-environments).
If preventing self-review, a different permitted reviewer must approve the dispatch.
A solo maintainer may instead approve explicitly after dispatch; this is not two-person
control. Protect the workflow, signer and release branch as trusted code.

**Per candidate, from the restricted Windows checkout** (PowerShell; signed in to
`gh` with workflow dispatch permission; use the unsigned directory from step 2):
```powershell
$body = [IO.File]::ReadAllBytes((Resolve-Path stage/laztty-runtime.json))
$digest = (Get-FileHash stage/laztty-runtime.json -Algorithm SHA256).Hash.ToLowerInvariant()
$source = git rev-parse HEAD
gh workflow run sign-split-manifest.yml -R cotrin8672/laztty --ref main -f "source_sha=$source" -f "manifest_sha256=$digest" -f "manifest_b64=$([Convert]::ToBase64String($body))"
```

Review the exact main SHA and 64-digit manifest digest in the request job against
the trusted clean Windows staging record, **independently of the values sent by
the dispatcher**. Reject if either differs; approval alone does not establish where
the bytes were built. No reruns: issue a new request for any change. The job checks
GitHub's branch policy and actual approval history before using the key. It signs only
the exact canonical split manifest and refuses unpinned keys. Download the verified
run's lone 64-byte signature with
`gh run download <approved-run-id> -R cotrin8672/laztty -n detached-runtime-signature -D signature`,
then use `signature/laztty-runtime.sig` in step 3. The normal assembly, native
acceptance, and separate publication approval are unchanged.
