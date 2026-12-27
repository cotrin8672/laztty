# Windows split release

Releases are cut by pushing a tag. [`release.yml`](../../.github/workflows/release.yml)
builds, signs, checks and publishes the split Windows package, then updates the Scoop
bucket in [cotrin8672/laztty-packages](https://github.com/cotrin8672/laztty-packages). A person still approves the signature, and nothing is published until the exact
release assets pass the Scoop checks.

## Before tagging

1. Merge the release into `main` (the `Release vX.Y.Z` PR from `dev`).
2. Set `version` in `crates/laztty/Cargo.toml` to the release version and add
   `docs/releases/X.Y.Z.md`. The release notes become the GitHub Release text.
3. Check that both binary roles use the reviewed production public-key pins
   (`APPROVED_KEYS` in `crates/laztty/src/session_pipe/build.rs`). Staging refuses an
   empty list.

## Cutting the release

Push `vX.Y.Z` at the tip of `main`:

```powershell
git fetch origin main
git tag vX.Y.Z origin/main
git push origin vX.Y.Z
```

Merge nothing else into `main` until the release is published: the signer runs on the
tip of `main` and refuses a commit other than the tagged one. The workflow then runs these
jobs. Any failure stops it before publication.

1. **gate:** the tag must point at the current tip of `main`, name a split version
   (0.6.0 or later, prereleases allowed), equal the `laztty` package version and have
   release notes ([`release_tag.py`](../../tools/release_tag.py)).
2. **stage:** a hosted Windows runner builds both release roles and stages the unsigned
   runtime (`stage_split_release.py stage`).
3. **sign:** dispatches [`sign-split-manifest.yml`](../../.github/workflows/sign-split-manifest.yml)
   on `main` with the staged manifest and waits for it. **Open that run and approve the
   `laztty-release-signing` deployment** after comparing its main SHA and manifest digest
   with the release run's stage job. The signer is unchanged: it runs only on `main`,
   checks the environment's reviewer and branch policy and the approval history, and
   signs only a canonical split manifest with a pinned key. The key stays an environment
   secret that `release.yml` never reads. The wait ends after five and a half hours; push
   nothing and rerun the failed jobs to request a new signature.
4. **assemble:** builds the ZIP and Scoop manifest from the staged files and the detached
   signature, then verifies them against the pinned keys (`stage_split_release.py assemble`).
5. **draft:** uploads both files to a draft GitHub Release and reads them back.
6. **scoop:** on a hosted Windows runner, verifies those exact draft assets again, checks
   that Scoop's `checkver` would produce the same manifest, and with a disposable bucket
   installs the public 0.6.0, updates to the candidate, resets to 0.6.0, uninstalls and
   installs the candidate fresh ([`release_candidate.py`](../../tools/release_candidate.py),
   [`check_public_scoop_rollout_windows.py`](../../tools/check_public_scoop_rollout_windows.py)).
   A prerelease is only verified, since it never reaches the bucket.
7. **publish:** publishes the draft (marked latest unless it is a prerelease) and checks
   that the public ZIP has the checked SHA-256.
8. **bucket:** for a stable release, runs [`scoop-autoupdate.yml`](../../.github/workflows/scoop-autoupdate.yml),
   which updates `bucket/laztty.json` in cotrin8672/laztty-packages with Scoop's
   `checkver`, matches it against the published ZIP and manifest, and pushes it to that
   repository's `main` with the `PACKAGES_TOKEN` secret.

## After publishing

CI does not open a GUI on a standard desktop. After the release is public, install it
with Scoop on a standard (non-administrator) Windows account and check that laztty
launches, accepts shell input, shows output and can reattach. Report a failure as a
release bug and fix it in the next version.

The hosted [signing fixture](../../.github/workflows/split-signing-fixture.yml) runs the
same assembly and Scoop checks with an ephemeral key on PRs that touch the release tools,
so a dry run covers every step except the production signature and publication.

## Manual signing (fallback)

If the CI signer cannot be used, run `uv run --with cryptography==50.0.0 tools/stage_split_release.py stage <dir>`
on a clean native x64 Windows checkout of the tagged commit, have the authorized offline
signer sign the exact `laztty-runtime.json` bytes, then run
`tools/stage_split_release.py assemble <dir> <signature> <candidate> X.Y.Z` and publish the
two candidate files by hand. Check them with `tools/release_candidate.py` on a hosted
Windows runner before publishing.

## Configuring the CI signer (once)

Land the reviewed signer on protected `main`. Review and pin the production **public**
Ed25519 key in `APPROVED_KEYS` before building. Configure the GitHub Environment
`laztty-release-signing`: allow exactly the branch `main` (no tag or wildcard), require
at least one named human user to review deployments, and disable administrator bypass.
Only then register `LAZTTY_MANIFEST_SEED_B64` as an **environment** secret: base64 of the
32 raw private-key bytes, not PEM or an SSH file. Never use a repository or organization
secret of the same name, paste a key into an input, or send it to a contributor. Required
reviewers are available on public repositories on GitHub Free, Pro and Team; see
[GitHub environment rules](https://docs.github.com/en/actions/reference/workflows-and-actions/deployments-and-environments).
A solo maintainer approves their own dispatch; this is not two-person control. Protect
the workflows, signer and release branch as trusted code.

On this public repository the four image hashes, source SHA, manifest and returned
signature are public, and so are the workflow artifacts that carry the unsigned runtime
and the candidate between jobs. They hold the same bytes that are published.

## Configuring the Scoop bucket (once)

The public bucket is [cotrin8672/laztty-packages](https://github.com/cotrin8672/laztty-packages),
with the manifest at `bucket/laztty.json`. The `bucket` job writes there with the
repository secret `PACKAGES_TOKEN`: a fine-grained personal access token whose only
repository is `cotrin8672/laztty-packages`, with **Contents: Read and write** and no other
permission. When the token expires, the `bucket` job stops at its first step; replace the
secret and run `Scoop autoupdate` by hand.
