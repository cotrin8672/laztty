use datatest_stable::Result;
use std::path::Path;

fn replays_grid_placement_corpus(path: &Path, input: Vec<u8>) -> Result<()> {
    assert!(input.len() <= 20, "{}: oversized seed", path.display());
    laztty_fuzz::check_grid_placement(&input);
    Ok(())
}

#[cfg(feature = "apc-stream")]
fn replays_apc_stream_corpus(path: &Path, input: Vec<u8>) -> Result<()> {
    assert!(input.len() <= 32, "{}: oversized seed", path.display());
    laztty_core::check_apc_stream(&input);
    Ok(())
}

#[cfg(not(feature = "apc-stream"))]
datatest_stable::harness! {
    { test = replays_grid_placement_corpus, root = "corpus/grid_placement", pattern = r"^[^/]+$" },
}

#[cfg(feature = "apc-stream")]
datatest_stable::harness! {
    { test = replays_grid_placement_corpus, root = "corpus/grid_placement", pattern = r"^[^/]+$" },
    { test = replays_apc_stream_corpus, root = "corpus/apc_stream", pattern = r"^[^/]+$" },
}
