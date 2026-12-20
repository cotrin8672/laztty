# Measure production Rust LOC and CI waits

Use this as evidence for a refactoring PR, not as a CI gate. A size decrease
does not imply faster CI, and moving the same code to a different crate is
not a reduction.

## Compare committed Rust sources

From the repository root, with Python 3.12+ and uv:

```sh
uv run tools/measure_product_loc.py origin/dev HEAD
uv run tools/test_measure_product_loc.py
```

Use the actual base SHA for a report, not the moving `origin/dev` label. The
counter uses the Git tree, not your working files. It counts physical Rust
lines containing something other than whitespace/comments under
`crates/*/{src,tests}/`, including declarations, attributes and braces.
Third-party code, examples, benches, build scripts, tooling, and non-Rust
assets are outside that scope. It does not expand macros or count a file
twice for a second binary. Test directories, inline tests and modules gated
by `cfg(test)`, `cfg(kani)`, or the repository’s test-only features
(`test-support`, `gpu-audit`, `apc-fuzzing`, `resume-fuzzing`) are counted
separately. A line containing both test and production code counts as
production. The Rust grammar and binding are pinned. An unparseable source
file fails the count rather than silently reducing it. This is a structural
count, not an inventory of symbols linked into a specific executable.
The test-feature list is explicit, not derived from feature names: a new
feature counts as potentially production until it is audited and added to
`TEST_FEATURES`. In a PR that changes a crate's `[features]`, check which
builds use the feature; update the list and its focused fixture together
if it exists only for tests. Features used by the distribution belong in
the product count even if their names contain “test”. Use this same tool
on both sides, rather than mixing its counts with an older one-off audit.

The dedicated Measurement tools workflow runs these tests and counts
the checked-out merge candidate on Linux. It is separate from the product checks.

Report the **TOTAL** product delta as well as the test delta. Name what
actually stopped being duplicated. If a file was just moved, report the
move separately; do not count its deletion from the old path as savings.

## Compare CI with matching conditions

1. **Pick a comparable pair.** Record both SHAs, PR/run URLs and attempt
   numbers. Use the same workflow trigger, applicable job/shard set,
   runner image/toolchain and cache policy. Prefer two PR checks on the same
   base, with the current and proposed workflow; a dev push that reused a
   verified PR, a manually selected subset, and a complete PR check are not
   interchangeable. For a CI routing change, document and verify precisely
   which equivalent test became required elsewhere.
2. **Verify the cache for each measured job and cache scope.** Download
   the job log (example: `gh run view --job JOB_ID --log`) and record the
   requested key, restored key from `Cache restored from key` (or equivalent
   cache diagnostic), and exact hit, prefix/fallback hit, or miss for the
   Cargo build, sources and Ghostty caches when used. Match the conditions
   and dependency/runner fingerprints per corresponding job. Absence of
   a line is not proof of a cold run. An exact warm cache isn't comparable to
   a fallback or cold cache. When cache policy itself changes, test matching
   deliberately cold and warm inputs as separate groups and label the
   resulting hit differences; don't pass those off as a same-cache pair.
3. **Record job time and user-visible wait separately.** Use the chosen
   attempt's GitHub Actions Jobs API (replace the placeholders):

   ```sh
   gh api --paginate 'repos/OWNER/REPO/actions/runs/RUN_ID/attempts/ATTEMPT/jobs?per_page=100' \
     --jq '.jobs[] | [.name,.conclusion,.started_at,.completed_at] | @tsv'
   gh api 'repos/OWNER/REPO/actions/runs/RUN_ID/attempts/ATTEMPT' \
     --jq '[.head_sha,.event,.run_started_at,.conclusion] | @tsv'
   ```

   Report `completed_at - started_at` for Windows debug, Windows workspace
   coverage and each Desktop E2E shard. For user-visible CI wait report
   `completed_at` of the required aggregate `check` job minus that attempt's
   `run_started_at` (including downstream queueing, excluding the initial
   workflow queue). Do not sum parallel jobs. Report any genuinely
   inapplicable check as N/A, not zero seconds. Keep the required Windows
   integrations and list the Linux tests that now replace duplicate cases.
4. **No clean pair, no speed claim.** Reject cancelled, retried/flake
   attempts and missing cache evidence for claims of a speedup; retain
   those runs separately to track reliability. Show individual timings and
   medians for at least three comparable attempts per side for a claimed
   improvement, not just the best run. The
   [Orzma #224 run](https://github.com/cotrin8672/laztty/actions/runs/50520472746)
   is an example of the jobs to record, not evidence that another PR used
   matching conditions.

| Metric | Base | Candidate | Cache/verification evidence |
| --- | --- | --- | --- |
| Windows debug | | | |
| Windows workspace coverage | | | |
| Desktop E2E (per shard) | | | |
| Required check wait | | | |
