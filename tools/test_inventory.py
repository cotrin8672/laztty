"""Check ignored Rust tests against the Windows runners and manual test list."""

from collections import Counter
from pathlib import Path
import re
import sys
import tomllib

from check_windows_native import EXTERNAL_TESTS, GPU_TESTS, HOST_TESTS

ROOT = Path(__file__).resolve().parents[1]

# These tests need a specifically equipped machine or a controlled performance run.
MANUAL = (
    "audit::glyph_audit",
    "audit::typography::command_line_ascii_draws_at_the_fonts_natural_size",
    "ligature_gpu::terminal_blocks_and_double_rules_reach_cell_edges",
    "ligature_gpu::regional_flag_uses_color_and_does_not_move_the_following_cell",
    "ligature_gpu::contextual_operators_gpu_pixels_and_boundaries",
    "ligature_gpu::text_sizing_preserves_glyph_origin_when_only_the_lower_row_is_visible",
    "ligature_gpu::udev_cached_ligature_split_and_scroll_matches_fresh_gpu_pixels",
    "ligature_gpu::pane_focus::inactive_pane_hsb_focus_and_alpha_gpu",
    "rune_font::tests::terminal_baselines_keep_cell_metrics_and_top_edges",
    "trial::powerline_diagonals_reach_cell_edges_without_leaking",
    "trial::focused_and_inactive_cursor_pixels",
    "trial::split_pane_cursor_pixels",
    "trial::rune_body_and_status_pixels",
    "trial::layered_default_and_explicit_background_pixels",
    "trial::render_trial",
)
FIXTURES = {
    "interrupt_foreground_fixture": "ctrl_c_interrupts_a_foreground_program_and_shell_remains_usable",
    "host::clipboard_test::unicode_paste_pty_child": "private_station_unicode_copy_and_repeated_paste",
    "host::dropped_files::tests::console_fixture": "native_ole_routes_drops_to_the_release_pane",
}

# Match ignore declarations even in modules hidden by target or feature gates.
# Reject other forms so conditional ignores cannot silently bypass review.
IGNORE = re.compile(r"#\s*\[\s*(?:ignore\b|cfg_attr\b[^\]]*?\bignore\b)")
DECLARATION = re.compile(
    r'#\s*\[\s*ignore\s*=\s*"([^"]+)"\s*\]\s*(?:async\s+)?fn\s+(\w+)\s*\('
)


def declarations(path, source):
    for match in IGNORE.finditer(source):
        start = source.rfind("\n", 0, match.start()) + 1
        if source[start:match.start()].lstrip().startswith("//"):
            continue
        line = source.count("\n", 0, match.start()) + 1
        location = f"{path}:{line}"
        declaration = DECLARATION.match(source, match.start())
        if not declaration or not declaration[1].strip():
            raise ValueError(f'{location}: use #[ignore = "reason"] directly before fn')
        yield declaration[2], declaration[1], location


def inventory(root):
    workspace = tomllib.loads((root / "Cargo.toml").read_text(encoding="utf-8"))["workspace"]
    for pattern in workspace["members"]:
        for member in root.glob(pattern):
            for path in sorted(member.rglob("*.rs")):
                relative = path.relative_to(root).as_posix()
                for name, reason, location in declarations(relative, path.read_text(encoding="utf-8")):
                    # These library tests follow Rust's module-per-file convention
                    # except for the inline tests module in rune_font.rs.
                    module = path.relative_to(member).with_suffix("").parts
                    if module[0] == "src":
                        parts = module[1:]
                        if parts == ("rune_font",):
                            parts += ("tests",)
                        name = "::".join((*parts, name))
                    yield member.name, name, reason, location


def routes():
    yield "laztty", "surface_host::tests::live_document", "host coverage (isolated WebView2 desktop)"
    yield "laztty", "surface_host::tests::child_process", "child of live_document"
    yield "laztty", "session_server::tests::dormant::dormant_window_fixture", "manual (desktop fixture)"
    yield "ghostty", "pinned_ghostty_headers_match_the_rust_bindings", "conditional (ABI)"
    for member, tests, route in (
        ("terminal-render", GPU_TESTS, "debug (DX12)"),
        ("laztty", HOST_TESTS, "debug (Win32)"),
        ("terminal-core", EXTERNAL_TESTS, "conditional (--external)"),
        ("terminal-render", MANUAL, "manual"),
    ):
        for name in tests:
            yield member, name, route
    for name, parent in FIXTURES.items():
        yield "laztty" if name.startswith("host::") else "terminal-core", name, f"child of {parent}"


def check(entries, expected):
    remaining = {}
    for member, name, route in expected:
        if (member, name) in remaining:
            raise ValueError(f"{member}/{name}: multiple routes")
        remaining[member, name] = route

    counts = Counter()
    print("### Ignored Rust declarations by intended route (source inventory only)\n")
    print("| Source | Test | Feature | Route | Reason |")
    print("| --- | --- | --- | --- | --- |")
    for member, name, reason, location in entries:
        route = remaining.pop((member, name), None)
        if route is None:
            raise ValueError(f"{location}: unclassified or duplicate ignored test {name}")
        counts["fixture" if name in FIXTURES else route] += 1
        audit = member == "terminal-render" and not name.startswith("rune_font::")
        feature = "gpu-audit" if audit else "default"
        if name.startswith("audit::"):
            reason += " (Cascadia Mono and UDEV Gothic 35NFLG)"
        elif name == "trial::rune_body_and_status_pixels":
            reason += " and UDEV Gothic 35NFLG"
        reason = reason.replace("|", r"\|")
        print(f"| `{location}` | `{name}` | {feature} | {route} | {reason} |")
    if remaining:
        stale = ", ".join(f"{member}/{name}" for member, name in remaining)
        raise ValueError(f"missing ignored declarations for {stale}")
    print(f"\nTotal {counts.total()}. " + ", ".join(f"{k} {v}" for k, v in sorted(counts.items())))


if __name__ == "__main__":
    try:
        check(inventory(ROOT), routes())
    except ValueError as error:
        sys.exit(str(error))
