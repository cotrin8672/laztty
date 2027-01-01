//! Run directly with Kani on Linux. Import the same integer kernels as Windows.
#[path = "../crates/session-wire/src/frame/cell_delta/rows.rs"]
mod delta;
#[path = "../crates/laztty/src/host/pointer/rows.rs"]
mod pointer;
#[path = "../crates/laztty/src/persistence/retention/policy.rs"]
mod retention;

#[kani::proof]
fn patch_sources_are_exact_unique_and_not_discarded() {
    let (depth, a, b): (u16, u16, u16) = kani::any();
    let shift: i8 = kani::any();
    kani::assume(a < depth && b < depth && (-1..=1).contains(&shift));
    let n = usize::from(depth);
    let src = delta::source_row(usize::from(a), n, shift);
    let expected = i32::from(a) + i32::from(shift);
    assert_eq!(src.is_some(), (0..i32::from(depth)).contains(&expected));
    let discarded = delta::discarded_row(n, shift);
    assert_eq!(
        discarded,
        if shift == 0 {
            None
        } else if shift < 0 {
            Some(n - 1)
        } else {
            Some(0)
        }
    );
    if let Some(row) = src {
        assert_eq!(row, expected as usize);
        assert_ne!(Some(row), discarded);
        if a != b {
            assert_ne!(src, delta::source_row(usize::from(b), n, shift));
        }
    }
}

#[kani::proof]
fn retention_protects_recent_or_high_ranked_workspaces() {
    let (deleted, rank, now, saved, observed): (bool, usize, u64, u64, u64) = kani::any();
    let cutoff = now.checked_sub(2_592_000_000u64);
    let expired = cutoff.is_some_and(|t| saved <= t && observed <= t);
    assert_eq!(
        retention::eligible(deleted, rank, now, saved, observed),
        deleted || (rank > 9 && expired)
    );
}

#[kani::proof]
fn cleanup_requires_original_observation() {
    let (deleted, expected, marker): (bool, (u64, u64), (u64, u64)) = kani::any();
    assert_eq!(
        retention::matches_marker(deleted, expected, marker),
        if deleted {
            expected.1 == marker.1
        } else {
            expected == marker
        }
    );
}

#[kani::proof]
fn drag_direction_and_cap() {
    let (y, top, height, rows): (i32, i32, u32, u16) = kani::any();
    kani::assume(height > 0 && rows > 0);
    let (y, top, h) = (i64::from(y), i64::from(top), i64::from(height));
    let end = top + h * i64::from(rows);
    let speed = pointer::drag_scroll(y, top, end, h);
    assert!((-20..=20).contains(&speed));
    assert_eq!(speed > 0, y < top);
    assert_eq!(speed < 0, y >= end);
}

#[kani::proof]
fn fractional_strip_selects_preceding_row() {
    let (y, height, shift): (u32, u32, u32) = kani::any();
    kani::assume(shift < height && y <= i32::MAX as u32);
    let row = pointer::shifted_row(i64::from(y), height, shift);
    assert_eq!(row == -1, y < shift);
    assert_eq!(row == 0, y >= shift && y - shift < height);
    assert!(row >= -1);
}
