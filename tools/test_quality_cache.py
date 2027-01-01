"""Exercise the log formats used by actions/cache and Swatinem/rust-cache."""
from io import BytesIO
import unittest
from zipfile import ZipFile

from quality_cache import archive_rows, cache_history, summarize


def archive(*messages, job="debug"):
    lines = "".join(f"2026-12-27T01:00:{i:02d}.1234567Z {msg}\n" for i, msg in enumerate(messages))
    data = BytesIO()
    with ZipFile(data, "w") as log:
        log.writestr(f"4_{job}.txt", lines)
        log.writestr(f"{job}/2_restore.txt", lines)
    return data.getvalue()


class CacheTests(unittest.TestCase):
    def test_windows_separates_sources_and_build_and_ignores_incomplete_downloads(self):
        data = archive("Cache hit for: windows-cargo-sources-v1-X64-old",
                       "Cache Size: ~100 MB", "Cache restored successfully",
                       "Cache hit for: libghostty-vt-prefix-v1-Windows",
                       "Cache restored successfully",
                       "Cache hit for restore-key: windows-cargo-build-v3-X64-debug-older",
                       "Cache restored successfully",
                       "Cache not found for input keys: windows-cargo-build-v3-X64-distribution-fixture-x",
                       "Cache hit for: windows-cargo-build-v3-X64-windows-workspace-llvm-cov-x")
        self.assertEqual(list(archive_rows(data)), [
            ("windows.sources", "exact", 2), ("windows.debug", "partial", 1),
            ("windows.distribution", "miss", None)])

    def test_shared_archive_records_consumers_and_misses_without_zero_time(self):
        key = "v0-rust-scroll-mutation-v1-ghostty-x"
        for job, group in (("Scroll and APC mutations", "linux.mutation"),
                           ("extended-mutations _ mutations", "linux.extended"),
                           ("extended-mutations _ Orzma changed-line mutations (shard 0)", "linux.orzma")):
            data = archive("Cache Key:", "    " + key, "No cache found.", job=job)
            self.assertEqual(summarize(archive_rows(data)), {
                group: dict(exact=0, partial=0, miss=1, median_s=None)})
            data = archive("Cache Key:", "    " + key, "Cache hit for: " + key,
                           "Cache restored successfully", job=job)
            self.assertEqual(list(archive_rows(data)), [(group, "exact", 1)])

    def test_replay_keeps_its_own_row_with_shared_downloads(self):
        key = "v0-rust-linux-cargo-deny-sources-Linux-x64-example"
        data = archive("Cache Key:", key, "Cache hit for: " + key, "Cache restored successfully",
                       job="runtime _ loom-and-fuzz")
        self.assertEqual(list(archive_rows(data)), [("linux.corpus", "exact", 1)])

    def test_median_excludes_misses(self):
        rows = [("windows.debug", k, t) for k, t in (("miss", None), ("exact", 5), ("partial", 10))]
        self.assertEqual(summarize(rows)["windows.debug"]["median_s"], 7.5)

    def test_sample_is_bounded_and_missing_archives_are_visible(self):
        def api(url, binary=False):
            if url.endswith("/cache/usage"):
                raise TimeoutError
            if not binary:
                return {"workflow_runs": [
                    dict(id=i, run_attempt=2 if i == 0 else 1,
                         conclusion="cancelled" if i == 1 else "failure") for i in range(10)]}
            if url.endswith("/2/logs"):
                return b"expired"
            if url.endswith("/3/logs"):
                raise TimeoutError
            return archive("Cache hit for: windows-cargo-sources-v1-X64-a", "Cache restored successfully")

        result = cache_history("actions", api)
        self.assertNotIn("bytes", result)
        self.assertEqual(result["runs"], [4, 5, 6])
        self.assertEqual(result["unavailable"], [2, 3])
        self.assertEqual(result["groups"]["windows.sources"]["exact"], 3)
