use datatest_stable::Result;
use std::path::Path;

fn replays_grid_placement_corpus(path: &Path, input: Vec<u8>) -> Result<()> {
    assert!(input.len() <= 20, "{}: oversized seed", path.display());
    laztty_fuzz::check_grid_placement(&input);
    Ok(())
}

#[cfg(feature = "terminal-streams")]
fn replays_apc_stream_corpus(path: &Path, input: Vec<u8>) -> Result<()> {
    assert!(input.len() <= 32, "{}: oversized seed", path.display());
    laztty_core::check_apc_stream(&input);
    Ok(())
}

#[cfg(feature = "terminal-streams")]
fn replays_resume_stream_corpus(path: &Path, input: Vec<u8>) -> Result<()> {
    assert!(
        (3..=48).contains(&input.len()) && input.len().is_multiple_of(3),
        "{}: expected complete resume operations",
        path.display()
    );
    laztty_core::check_resume_stream(&input);
    Ok(())
}

#[cfg(feature = "session")]
fn replays_session_wire_corpus(path: &Path, input: Vec<u8>) -> Result<()> {
    assert!((1..=32).contains(&input.len()), "{}", path.display());
    laztty_fuzz::check_session_wire(&input);
    Ok(())
}

#[cfg(feature = "session")]
fn replays_pane_navigation_corpus(path: &Path, input: Vec<u8>) -> Result<()> {
    assert!(
        (1..=32).contains(&input.len()),
        "{}: invalid seed length",
        path.display()
    );
    laztty_fuzz::check_pane_navigation(&input);
    Ok(())
}

#[cfg(not(any(feature = "terminal-streams", feature = "session")))]
datatest_stable::harness! {
    { test = replays_grid_placement_corpus, root = "corpus/grid_placement", pattern = r"^[^/]+$" },
}

#[cfg(all(feature = "session", not(feature = "terminal-streams")))]
datatest_stable::harness! {
    { test = replays_grid_placement_corpus, root = "corpus/grid_placement", pattern = r"^[^/]+$" },
    { test = replays_session_wire_corpus, root = "corpus/session_wire", pattern = r"^[^/]+$" },
    { test = replays_pane_navigation_corpus, root = "corpus/pane_navigation", pattern = r"^[^/]+$" },
}

#[cfg(all(feature = "terminal-streams", not(feature = "session")))]
datatest_stable::harness! {
    { test = replays_grid_placement_corpus, root = "corpus/grid_placement", pattern = r"^[^/]+$" },
    { test = replays_apc_stream_corpus, root = "corpus/apc_stream", pattern = r"^[^/]+$" },
    { test = replays_resume_stream_corpus, root = "corpus/resume_stream", pattern = r"^[^/]+$" },
}

#[cfg(all(feature = "terminal-streams", feature = "session"))]
datatest_stable::harness! {
    { test = replays_grid_placement_corpus, root = "corpus/grid_placement", pattern = r"^[^/]+$" },
    { test = replays_apc_stream_corpus, root = "corpus/apc_stream", pattern = r"^[^/]+$" },
    { test = replays_resume_stream_corpus, root = "corpus/resume_stream", pattern = r"^[^/]+$" },
    { test = replays_session_wire_corpus, root = "corpus/session_wire", pattern = r"^[^/]+$" },
    { test = replays_pane_navigation_corpus, root = "corpus/pane_navigation", pattern = r"^[^/]+$" },
}
