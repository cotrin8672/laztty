# Development guidelines

## Branches and CI/CD

- Keep two long-lived branches. Start and integrate work for the next release on `dev`. Use `main`, GitHub's default branch, as the distribution baseline. Both branches require a PR and a successful GitHub Actions `check`. Test PRs against the latest base.
- Check `git status -sb` and remote tips before starting. For normal development, run `git fetch origin`, then `git switch --no-track -c codex/<topic> origin/dev`. Open a PR with `--base dev`, pass `check`, and merge with a merge commit. Follow this process even for small changes.
- For a normal release, open a PR from `dev` to `main`, pass `check`, and create a merge commit. If development must continue on `dev` while a candidate stays fixed, branch temporarily from the candidate commit on `dev` and open the PR to `main` from that branch.
- To fix a published version before the next normal release, branch `codex/hotfix-<topic>` from the latest `origin/main`. Pass `check` on a PR to `main`, merge, and publish a patch release.
- When asked to publish a release, tag the distribution commit on `main` with `vX.Y.Z`. Publish the ZIP and Scoop manifest verified by tag CI. The [Scoop autoupdate workflow](.github/workflows/scoop-autoupdate.yml) uses Scoop's official `checkver` / `autoupdate` in `bucket/laztty.json` to open a distribution PR to `main`. See [build instructions](docs/build.md).
- After a release, hotfix, or Scoop update advances `main`, create a sync branch from the latest `origin/dev` and merge `origin/main` into it. Pass `check` on a PR to `dev` and preserve history when merging.
- [Windows CI](.github/workflows/windows.yml) runs on PRs, the merge queue, pushes to `main`, `v*` tags, and manual dispatch. Get ordinary build ZIPs from the `windows-x64` Actions artifact.
- For PRs, the merge queue, and integration into `main`, `check` aggregates `debug` (fmt, Clippy, tests, history search), `distribution` (ZIP and Scoop), Rust quality checks, saved corpus replay, and the guide build when relevant. A human must review changes to CI definitions, coverage floors, or expected results before merging. Every PR and push to `main` runs all targeted mutations for fractional scrolling, APC input progress, and rendering bounds on independent runners. A push to `dev` may reuse a successful PR result only when the merge has the same parents and tree; otherwise run the checks normally. Cache dependency builds per check. Save caches on `dev` and `main` only; PRs restore them because other PRs cannot use a PR's cache. Always run tests against the target SHA. On failure, inspect the first failing step and the mutation diff. See [quality checks](docs/quality.md).

## Choose the workflow for the request

For new features, carry survey findings into implementation. For a survey or review alone, return the findings from that stage. Use only relevant steps for small changes.

| Starting point | Instructions | Deliverable |
| --- | --- | --- |
| New feature or replacement | [Survey existing implementations](.agents/skills/survey-existing-implementations/SKILL.md) | Current path, pinned APIs and sources, gaps to implement, user-visible acceptance criteria |
| Agreed design | [Implement from design](.agents/skills/implement-from-design/SKILL.md) | Changes reachable from normal entry points and verification of preserved behavior |
| Verification for a Rust change | [Select Rust quality checks](.agents/skills/select-rust-quality-checks/SKILL.md) | Pass criteria per failure mode, scope, frequency, and results following [current procedures](docs/quality.md) |
| Assess new tests or inventory existing ones | [Review test value](.agents/skills/review-test-value/SKILL.md) | Decide what to add, keep, combine, replace, or delete; show which regressions remain detectable |
| Multiple implementers | [Coordinate implementation](.agents/skills/coordinate-implementation/SKILL.md) | Ownership, dependency order, revisions to integrate, and verification on the same candidate |
| Feature parity or missing behavior | [Audit implementation gaps](.agents/skills/audit-implementation-gaps/SKILL.md) | User impact, evidence, and fix order |
| Slowdown or optimization impact | [Investigate performance regressions](.agents/skills/investigate-performance-regressions/SKILL.md) | Comparable baseline and new measurements, improved paths, and remaining costs |
| Commit and integrate mixed changes | [Split and integrate changes](.agents/skills/split-and-integrate-changes/SKILL.md) | Traceable commits, target branch, and remote state |
| GitHub Actions failure, cancellation, or warning | [Triage GitHub Actions](.agents/skills/triage-github-actions/SKILL.md) | Target SHA, first failure, and run verifying the fix |

If a procedure no longer matches the implementation, correct it using observed inputs and results. Keep canonical skills in `.agents/skills/` and update personal installations used by other projects as well.

For independent review, Claude Code can run **Opus 5.5**. Example: `rtk proxy claude -p --model claude-opus-5-5 --output-format json "Check which state transitions the tests in this diff miss"`. Read `result` in the JSON response and verify the model from the keys of `modelUsage`. For Gemini via Antigravity CLI (`agy`), follow [independent review with agy](.agents/skills/review-with-antigravity/SKILL.md).

## Rust implementation

Before adding or changing Rust functionality, check whether existing crates meet the requirements. Inspect the APIs of the chosen crates and current dependencies first, then other crates if necessary. Reuse suitable implementations and write only what is missing. For custom code, explain which candidates you checked and what they could not do.

Use safe, typed operations for Ghostty terminal processing. When changing an FFI boundary, check output types, borrow lifetimes, release order, and operations allowed during callbacks against the pinned C headers. Verify ABI compatibility and licensing before importing code from another binding version.

- Keep cross-crate COM and FFI ownership transfers in dedicated APIs that take concrete types by value. Do not convert raw pointers to arbitrary types through generic helpers.
- Add a lifecycle test in the same module when introducing or changing an FFI ownership transfer. For COM, verify that the reference count returns to its baseline.
- Fix lint, hygiene, and structural violations through the recommended APIs or by splitting responsibilities. Do not suppress checks or raise exception ceilings to pass CI.
- When changing `size_of` budgets, structural limits, or exceptions, document the reason and before/after measurements in the PR for human review.

## Improve the development harness

When feedback or rework repeats, pass the lesson on to the next contributor. Put judgment calls and procedures in the relevant skill. If the input determines pass or fail, use the existing lint, build, or CI pipeline. Automated checks must run locally with the same command and identify the offending file and reason.

When personal skills are available, use the ones relevant to the verification:

- `$development-regression-harness`: turn recurring issues into tests, lints, or CI checks.
- `$windows-gui-co-motion`: compare multiple layers in intermediate frames on screen.
- `$deterministic-pty-regression`: wait for PTY output completion before checking history or resize behavior.
- `$verify-tested-zip`: match the tested executable and bundled runtime to the distribution ZIP.

Base file limits on measurements and responsibilities in the affected directory. Prevent oversized files from growing and split them by responsibility when touching related code. Distinguish generated artifacts and vendored libraries from code maintained here.

## History search changes

- After changing cell access, width handling, or search caching, run `cargo test --locked -p laztty-core search::regression` to check matched text and highlighted cells. Fixed expectations cover wide and combining characters, hidden attributes, wrapping, resize, and history eviction.
- Compare release builds of `history_probe` with identical inputs. Report first search in a fresh process separately from search after appending output. See [benchmark conditions and commands](docs/vt-engines.md#再計測).

## In-pane WebView verification

- After changing APC acceptance, check the [Orzma v2 wire tests](crates/terminal-core/src/orzma_v2/wire/tests.rs) and terminal core. PTY reads may split anywhere, including between the final ESC and backslash.
- Use the [Windows APC smoke test](tools/check_orzma_apc_windows.py) to check rendering, clicks, and deletion locally and over SSH sharing. Verify identical placement for the same APC sequence. Report loopback and separate-machine results separately. Check stacking and partial scrolling in a real window. Record executable and ConPTY versions, displayed cells, and clicked DOM coordinates. See [validation records](docs/validation.md).

## In-pane image verification

- For DPI and zoom changes, include a case where only physical cell dimensions change, not rows or columns. Pass the new cell dimensions to Ghostty even when a PTY resize is unnecessary.
- After changing background composition, compare the default background outside the image before and after display in both single and split panes. Check RGB and alpha separately for translucent cells and WebView overlaps. See [KGP implementation and verification](docs/kitty-graphics.md).

## History scrolling verification

- In a real window of the same executable, send one `WM_MOUSEWHEEL` notch in each direction (`+120` and `-120`) in normal-screen history. Away from either end, capture multiple intermediate frames at distinct positions. Verify in physical pixels that the final displacement is three cell heights. Read text, cell background, image, and WebView coordinates from the same frame. See [wheel interpolation checks](docs/validation.md#ホイールの時間補間).
