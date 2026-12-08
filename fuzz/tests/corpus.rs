use laztty_fuzz::check_grid_placement;
use std::{fs, path::Path};

#[test]
fn replays_grid_placement_corpus() {
    let corpus = Path::new(env!("CARGO_MANIFEST_DIR")).join("corpus/grid_placement");
    let mut entries: Vec<_> = fs::read_dir(corpus)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    entries.sort();
    assert!(!entries.is_empty());
    for path in entries {
        let input = fs::read(&path).unwrap_or_else(|err| panic!("{}: {err}", path.display()));
        assert!(input.len() <= 20, "{}: oversized seed", path.display());
        eprintln!("Replaying {}", path.display());
        check_grid_placement(&input);
    }
}
