// Rank is zero-based among stopped, non-deleted automatic workspaces.
pub(crate) fn eligible(deleted: bool, rank: usize, now: u64, saved: u64, observed: u64) -> bool {
    const KEEP: usize = 10;
    const GRACE_MS: u64 = 30 * 24 * 60 * 60 * 1000;
    if deleted {
        return true;
    }
    if now.saturating_sub(observed.max(saved)) < GRACE_MS {
        return false;
    }
    rank >= KEEP
}

pub(crate) fn matches_marker(
    deleted: bool,
    (generation, observed): (u64, u64),
    marker: (u64, u64),
) -> bool {
    (deleted || marker.0 == generation) && marker.1 == observed
}
