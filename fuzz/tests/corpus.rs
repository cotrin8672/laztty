use laztty_fuzz::check_grid_placement;
use std::{fs, path::Path};

#[test]
fn replays_grid_placement_corpus() {
    replay("grid_placement", 20, check_grid_placement);
}

#[cfg(feature = "apc-stream")]
#[test]
fn replays_apc_stream_corpus() {
    replay("apc_stream", 32, laztty_core::check_apc_stream);
}

fn replay(target: &str, max_len: usize, check: impl Fn(&[u8])) {
    let corpus = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("corpus")
        .join(target);
    let mut entries: Vec<_> = fs::read_dir(corpus)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    entries.sort();
    assert!(!entries.is_empty());
    for path in entries {
        let input = fs::read(&path).unwrap_or_else(|err| panic!("{}: {err}", path.display()));
        assert!(input.len() <= max_len, "{}: oversized seed", path.display());
        eprintln!("Replaying {}", path.display());
        check(&input);
    }
}
