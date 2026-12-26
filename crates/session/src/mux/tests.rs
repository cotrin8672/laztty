mod model;

use super::*;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

fn mux() -> Multiplexer<()> {
    Multiplexer::new((), (81, 25), PathBuf::from("C:/first"), "nu".into())
}

#[derive(Clone, Default)]
struct RecordingSlot {
    calls: Arc<Mutex<Vec<(u16, u16)>>>,
    fail: Arc<AtomicBool>,
}

impl TerminalSlot for RecordingSlot {
    fn terminal(&self) -> Option<&laztty_core::TerminalSession> {
        None
    }

    fn resize_terminal(&self, cols: u16, rows: u16) -> anyhow::Result<()> {
        self.calls.lock().unwrap().push((cols, rows));
        if self.fail.swap(false, Ordering::SeqCst) {
            anyhow::bail!("resize failed");
        }
        Ok(())
    }
}

#[test]
fn keyboard_moves_nearest_divider_in_both_directions() {
    let mut mux = mux();
    mux.split((), PathBuf::new(), "nu".into(), Direction::Right);
    mux.split((), PathBuf::new(), "nu".into(), Direction::Right);
    let pane = mux.active_id();
    let original = mux.pane_rect(pane).unwrap();
    assert!(mux.adjust_split(pane, Direction::Right, 1));
    assert_eq!(mux.pane_rect(pane).unwrap().x, original.x + 1);
    assert_eq!(mux.pane_rect(pane).unwrap().w, original.w - 1);
    assert!(mux.adjust_split(pane, Direction::Left, 1));
    assert_eq!(mux.pane_rect(pane), Some(original));
}

#[test]
fn failed_resize_all_restores_layout_and_rolls_back_terminals() {
    let slot = RecordingSlot {
        fail: Arc::new(AtomicBool::new(true)),
        ..RecordingSlot::default()
    };
    let mut mux = Multiplexer::new(slot.clone(), (81, 25), PathBuf::new(), "nu".into());
    let pane = mux.active_id();
    let before = mux.pane_rect(pane).unwrap();
    assert!(mux.resize_all((120, 42), (8, 16)).is_err());
    assert_eq!(mux.pane_rect(pane), Some(before));
    assert_eq!(*slot.calls.lock().unwrap(), vec![(120, 42), (81, 25)]);
}

#[test]
fn failed_divider_resize_restores_layout_and_rolls_back_terminals() {
    let slot = RecordingSlot::default();
    let mut mux = Multiplexer::new(slot.clone(), (80, 25), PathBuf::new(), "nu".into());
    mux.split(slot.clone(), PathBuf::new(), "nu".into(), Direction::Right);
    let before = mux.visible();
    slot.fail.store(true, Ordering::SeqCst);
    assert!(
        mux.adjust_pane_and_resize(mux.active_id(), Direction::Left, 1)
            .is_err()
    );
    assert_eq!(mux.visible(), before);
    assert_eq!(
        *slot.calls.lock().unwrap(),
        vec![(38, 25), (39, 25), (40, 25)]
    );
}

#[test]
fn resizing_to_one_row_succeeds_but_zero_rows_preserves_the_layout() {
    let mut mux = mux();
    mux.layout((81, 6));
    let top = mux.active_id();
    mux.split((), PathBuf::new(), "nu".into(), Direction::Below);

    let bottom = mux.active_id();
    assert!(mux.adjust_split(bottom, Direction::Above, 1));
    assert_eq!(mux.pane_rect(top).unwrap().h, 1);
    assert_eq!(mux.pane_rect(bottom).unwrap().h, 4);
    let minimum = mux.visible();
    assert!(!mux.adjust_split(bottom, Direction::Above, 1));
    assert_eq!(mux.visible(), minimum);
    // Recompute from the split tree to check rollback beyond the cached rectangles.
    mux.layout((81, 6));
    assert_eq!(mux.visible(), minimum);
}

#[test]
fn repeated_resize_moves_exactly_one_cell_in_odd_width_windows() {
    let mut mux = mux();
    mux.layout((213, 58));
    mux.split((), PathBuf::new(), "nu".into(), Direction::Right);
    let right = mux.active_id();
    for _ in 0..10 {
        let before = mux.pane_rect(right).unwrap();
        assert!(mux.adjust(right, Direction::Left, 1));
        assert_eq!(mux.pane_rect(right).unwrap().w, before.w + 1);
        assert_eq!(mux.pane_rect(right).unwrap().x, before.x - 1);
    }
}

#[test]
fn tab_switch_preserves_original_identity_and_closing_active_selects_survivor() {
    let mut mux = mux();
    let first = mux.active_id();
    let second = mux.add_tab((), PathBuf::from("C:/second"), "cmd".into());
    assert_ne!(first, second);
    assert_eq!(mux.tab_count(), 2);
    assert!(mux.activate_tab(0));
    assert_eq!(mux.active_id(), first);
    assert_eq!(
        mux.relative_tab_of(mux.tab_for_pane(first).unwrap(), -1),
        Some(1)
    );
    assert_eq!(mux.close_pane(first).panes(), &[first]);
    assert_eq!(mux.active_id(), second);
    let outcome = mux.close_pane(second);
    assert_eq!(outcome.panes(), &[second]);
    assert_eq!(outcome.last_pane(), Some(second));
    assert!(mux.session(second).is_none());
    assert_eq!(mux.active_tab_id(), None);
}

#[test]
fn signed_tab_indices_match_wezterm_without_wrapping_positive_overflow() {
    let mut mux = mux();
    mux.add_tab((), PathBuf::new(), "nu".into());
    mux.add_tab((), PathBuf::new(), "nu".into());
    for (requested, expected) in [
        (0, Some(0)),
        (2, Some(2)),
        (3, None),
        (-1, Some(2)),
        (-2, Some(1)),
        (-3, Some(0)),
        (-4, Some(0)),
        (isize::MIN, Some(0)),
        (isize::MAX, None),
    ] {
        assert_eq!(mux.tab_index(requested), expected, "index {requested}");
    }
    assert_eq!(mux.active_tab(), 2);
    assert_eq!(mux.close_pane(mux.active_id()).last_pane(), None);
    assert_eq!(mux.tab_index(-1), Some(1));
    let tab = mux.active_tab_id().unwrap();
    assert_eq!(mux.relative_tab_of(tab, -1), Some(0));
    assert_eq!(mux.relative_tab_of(tab, 1), Some(0));
}

#[test]
fn nested_split_has_distinct_geometry_separator_focus_and_collapse() {
    let mut mux = mux();
    let left = mux.active_id();
    mux.split((), PathBuf::new(), "nu".into(), Direction::Right);
    let right = mux.active_id();
    assert_eq!(mux.visible()[0].rect.w, 40);
    assert_eq!(
        mux.pane_rect(right).unwrap(),
        PaneRect {
            x: 41,
            y: 0,
            w: 40,
            h: 25
        }
    );
    assert_eq!(mux.neighbor(Direction::Left), Some(left));
    mux.split((), PathBuf::new(), "nu".into(), Direction::Below);
    let bottom = mux.active_id();
    assert_eq!(mux.neighbor(Direction::Above), Some(right));
    assert_eq!(mux.close_pane(right).panes(), &[right]);
    assert_eq!(
        mux.pane_rect(bottom).unwrap(),
        PaneRect {
            x: 41,
            y: 0,
            w: 40,
            h: 25
        }
    );
    assert_eq!(mux.active_id(), bottom);
    mux.activate(left);
    assert_eq!(mux.neighbor(Direction::Right), Some(bottom));
}

#[test]
fn resizing_one_cell_and_tiny_window_never_erases_the_tree() {
    let mut mux = mux();
    let left = mux.active_id();
    mux.split((), PathBuf::new(), "nu".into(), Direction::Right);
    let before = mux.visible()[0].rect.w;
    assert!(mux.adjust(left, Direction::Right, 1));
    assert_eq!(mux.visible()[0].rect.w, before + 1);
    mux.layout((2, 1));
    assert_eq!(mux.visible().len(), 2);
    assert!(mux.split_size_for(left, Direction::Below).is_none());
}

#[test]
fn closing_background_tabs_drops_only_their_owned_sessions() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    struct Owned(Arc<AtomicUsize>);
    impl Drop for Owned {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }
    let dropped = Arc::new(AtomicUsize::new(0));
    let mut mux = Multiplexer::new(
        Owned(dropped.clone()),
        (80, 25),
        PathBuf::new(),
        "nu".into(),
    );
    let first = mux.active_id();
    let background = mux.active_tab_id().unwrap();
    mux.split(
        Owned(dropped.clone()),
        PathBuf::new(),
        "nu".into(),
        Direction::Right,
    );
    let split = mux.active_id();
    let second = mux.add_tab(Owned(dropped.clone()), PathBuf::new(), "nu".into());
    let foreground = mux.active_tab_id().unwrap();
    assert_ne!(background, foreground);
    let outcome = mux.close_tab(background);
    assert_eq!(outcome.reason(), EndReason::CloseTab);
    assert_eq!(outcome.panes(), &[first, split]);
    assert_eq!(outcome.last_pane(), None);
    assert_eq!(mux.active_id(), second);
    assert_eq!(mux.active_tab_id(), Some(foreground));
    assert_eq!(mux.active_tab(), 0);
    assert_eq!(dropped.load(Ordering::SeqCst), 2);
    let last = mux.close_pane(second);
    assert_eq!(last.reason(), EndReason::ClosePane);
    assert_eq!(last.last_pane(), Some(second));
    assert_eq!(mux.pane_count(), 0);
    assert_eq!(mux.tab_count(), 0);
    drop(mux);
    assert_eq!(dropped.load(Ordering::SeqCst), 2);
    drop(last);
    assert_eq!(dropped.load(Ordering::SeqCst), 3);
}

#[test]
fn nested_resizes_move_the_nearest_divider_by_the_requested_cell_count() {
    let mut mux = mux();
    let left = mux.active_id();
    mux.split((), PathBuf::new(), "nu".into(), Direction::Right);
    mux.activate(left);
    mux.split((), PathBuf::new(), "nu".into(), Direction::Right);
    let before = mux.visible()[0].rect.w;
    assert!(mux.adjust(left, Direction::Right, 1));
    assert_eq!(mux.visible()[0].rect.w, before + 1);
    let before = mux.visible();
    assert!(!mux.adjust(left, Direction::Left, 1));
    assert_eq!(mux.visible(), before);
}

#[test]
fn duplicate_close_leaves_survivor_and_is_not_reported_as_natural_exit() {
    let mut mux = Multiplexer::new(true, (80, 24), PathBuf::new(), "nu".into());
    let exited = mux.active_id();
    let old_tab = mux.active_tab_id().unwrap();
    let survivor = mux.add_tab(false, PathBuf::new(), "cmd".into());
    let new_tab = mux.active_tab_id().unwrap();
    let outcome = mux.close_pane(exited);
    assert_eq!(outcome.reason(), EndReason::ClosePane);
    assert_eq!(outcome.panes(), &[exited]);
    assert!(mux.close_pane(exited).panes().is_empty());
    assert!(mux.close_tab(old_tab).panes().is_empty());
    assert!(mux.reap_where(|exited| *exited).panes().is_empty());
    assert_eq!(mux.active_id(), survivor);
    assert_eq!(mux.active_tab_id(), Some(new_tab));
    assert_eq!(mux.pane_count(), 1);
}

#[test]
fn simultaneous_exits_preserve_surviving_pane_identity_and_metadata() {
    let mut mux = Multiplexer::new(true, (80, 24), PathBuf::new(), "nu".into());
    let hidden = mux.active_id();
    mux.split(true, PathBuf::new(), "nu".into(), Direction::Right);
    let hidden_split = mux.active_id();
    let directory = PathBuf::from("C:/survivor");
    let survivor = mux.add_tab(false, directory.clone(), "cmd".into());
    let survivor_tab = mux.active_tab_id();
    mux.split(true, PathBuf::new(), "nu".into(), Direction::Below);
    let foreground = mux.active_id();

    let before = mux.visible();
    let outcome = mux.reap_where_with(
        |exited| *exited,
        |_| true,
        |mux, panes| {
            assert_eq!(panes, &[hidden, hidden_split, foreground]);
            assert_eq!(mux.visible(), before);
            assert!(panes.iter().all(|&pane| mux.session(pane).is_some()));
        },
    );
    assert_eq!(outcome.reason(), EndReason::ChildExited);
    assert_eq!(outcome.panes(), &[hidden, hidden_split, foreground]);
    assert_eq!(outcome.last_pane(), None);
    assert_eq!(mux.tab_count(), 1);
    assert_eq!(mux.pane_count(), 1);
    assert_eq!(mux.active_id(), survivor);
    assert_eq!(mux.active_tab_id(), survivor_tab);
    assert_eq!(mux.pane_rect(survivor), Some(PaneRect::sized(80, 24)));
    assert_eq!(mux.panes[&survivor].directory, directory);
    assert_eq!(mux.program(survivor), Some("cmd"));
}

#[test]
fn deferred_exit_keeps_its_slot_until_the_next_reap() {
    let mut mux = Multiplexer::new(true, (80, 24), PathBuf::new(), "nu".into());
    let expired = mux.active_id();
    let running = mux.add_tab(false, PathBuf::new(), "cmd".into());
    mux.split(true, PathBuf::new(), "nu".into(), Direction::Right);
    let deferred = mux.active_id();
    let before = mux.visible();
    let outcome = mux.reap_where_with(
        |exited| *exited,
        |id| {
            assert_ne!(id, running);
            id != deferred
        },
        |_, panes| assert_eq!(panes, &[expired]),
    );
    assert_eq!(outcome.panes(), &[expired]);
    assert_eq!(mux.visible(), before);
    assert_eq!(mux.active_id(), deferred);
    assert_eq!(mux.reap_where(|exited| *exited).panes(), &[deferred]);
    assert_eq!(mux.active_id(), running);
}

#[test]
fn simultaneous_final_exits_empty_the_mux_once() {
    let mut mux = Multiplexer::new(true, (80, 24), PathBuf::new(), "nu".into());
    let first = mux.active_id();
    let last = mux.add_tab(true, PathBuf::new(), "cmd".into());
    let outcome = mux.reap_where(|exited| *exited);
    assert_eq!(outcome.reason(), EndReason::ChildExited);
    assert_eq!(outcome.panes(), &[first, last]);
    assert_eq!(outcome.last_pane(), Some(last));
    assert_eq!(mux.pane_count(), 0);
    assert!(mux.visible().is_empty());
    assert_eq!(mux.active_tab_id(), None);
    assert!(mux.reap_where(|exited| *exited).panes().is_empty());
}

#[test]
fn dragging_a_divider_lands_it_on_the_target_cell_even_from_another_tab() {
    let mut mux = mux();
    let left = mux.active_id();
    mux.split((), PathBuf::new(), "nu".into(), Direction::Right);
    let right = mux.active_id();
    mux.add_tab((), PathBuf::from("C:/second"), "cmd".into());
    let rect = |mux: &Multiplexer<()>, id| {
        mux.visible_in(0)
            .into_iter()
            .find(|pane| pane.id == id)
            .unwrap()
            .rect
    };
    let edge = rect(&mux, left).right();
    assert!(mux.adjust(left, Direction::Right, 7));
    assert_eq!(rect(&mux, left).right(), edge + 7);
    assert!(mux.adjust(left, Direction::Right, -20));
    assert_eq!(rect(&mux, left).right(), edge - 13);
    assert_eq!(u32::from(rect(&mux, right).x), rect(&mux, left).right() + 1);
}

#[test]
fn equal_unfocused_neighbors_use_layout_order_until_the_shared_edge_differs() {
    let mut mux = mux();
    mux.layout((81, 24));
    let bottom = mux
        .split_pane(
            mux.active_id(),
            (),
            PathBuf::new(),
            "nu".into(),
            Direction::Right,
        )
        .unwrap();
    let top = mux
        .split_pane(bottom, (), PathBuf::new(), "nu".into(), Direction::Above)
        .unwrap();

    // Both span 12 rows including the divider. The upper pane was created last.
    assert_eq!(mux.neighbor(Direction::Right), Some(top));
    assert!(mux.adjust(bottom, Direction::Above, 1));
    assert_eq!(mux.neighbor(Direction::Right), Some(bottom));
}

#[test]
fn neighbor_prefers_most_recently_focused_pane_among_nearest_candidates() {
    let mut mux = mux();
    let top_left = mux.active_id();
    mux.split((), PathBuf::new(), "nu".into(), Direction::Right);
    let right = mux.active_id();
    mux.activate(top_left);
    mux.split((), PathBuf::new(), "nu".into(), Direction::Below);
    let bottom_left = mux.active_id();

    // Give top_left a larger shared edge with right (14 vs 10 cells) so edge
    // overlap alone would always pick top_left over bottom_left.
    assert!(mux.adjust(top_left, Direction::Below, 2));
    assert!(
        mux.visible()
            .iter()
            .find(|p| p.id == top_left)
            .unwrap()
            .rect
            .h
            > mux
                .visible()
                .iter()
                .find(|p| p.id == bottom_left)
                .unwrap()
                .rect
                .h
    );
    assert_eq!(mux.neighbor(Direction::Right), Some(right));
    mux.activate(right);
    assert_eq!(mux.neighbor(Direction::Left), Some(bottom_left));

    // Visiting top_left then returning right switches the remembered left pane.
    mux.activate(top_left);
    assert_eq!(mux.neighbor(Direction::Right), Some(right));
    mux.activate(right);
    assert_eq!(mux.neighbor(Direction::Left), Some(top_left));
}

#[test]
fn neighbor_prefers_nearest_pane_even_when_a_farther_pane_was_focused_more_recently() {
    let mut mux = mux();
    let left = mux.active_id();
    mux.split((), PathBuf::new(), "nu".into(), Direction::Right);
    let middle = mux.active_id();
    mux.split((), PathBuf::new(), "nu".into(), Direction::Right);
    let right = mux.active_id();

    mux.activate(left);
    mux.activate(right);
    assert_eq!(mux.neighbor(Direction::Left), Some(middle));
}

#[test]
fn place_pane_at_and_split_pane_do_not_clobber_active_selection() {
    let mut mux = mux();
    let pane0 = mux.active_id();
    let tab0 = mux.active_tab_id().unwrap();

    // Add a second tab in the background via place_pane_at.
    let res = mux.reserve_pane();
    let pane1 = mux
        .place_pane_at(res, (), PathBuf::from("C:/second"), "cmd".into(), None)
        .unwrap();
    let tab1 = mux.tab_for_pane(pane1).unwrap();
    assert_ne!(tab0, tab1);
    assert_eq!(mux.active_tab(), 0);
    assert_eq!(mux.active_tab_id(), Some(tab0));
    assert_eq!(mux.active_id(), pane0);
    assert_eq!(mux.tab_active_pane(tab1), Some(pane1));
    assert_eq!(mux.pane_rect(pane1), Some(PaneRect::sized(81, 25)));

    // Split a pane in the non-active tab without switching active_tab or tab1.active.
    let expected_size = mux.split_size_for(pane1, Direction::Right).unwrap();
    let pane2 = mux
        .split_pane(
            pane1,
            (),
            PathBuf::from("C:/third"),
            "pwsh".into(),
            Direction::Right,
        )
        .unwrap();
    assert_eq!(mux.active_tab(), 0);
    assert_eq!(mux.active_tab_id(), Some(tab0));
    assert_eq!(mux.active_id(), pane0);
    assert_eq!(mux.tab_active_pane(tab1), Some(pane1));
    assert_eq!(mux.tab_for_pane(pane2), Some(tab1));
    let pane2_rect = mux.pane_rect(pane2).unwrap();
    assert_eq!(expected_size, (pane2_rect.w.max(2), pane2_rect.h.max(1)));
    assert_eq!(mux.visible_rect_in(tab0, pane2), None);
    assert_eq!(mux.visible_rect_in(tab1, pane2), Some(pane2_rect));
    assert_eq!(mux.visible_in_tab(tab1).len(), 2);

    // Splitting a nonexistent pane returns None and leaves mux untouched.
    let missing = 999;
    assert_eq!(mux.split_size_for(missing, Direction::Right), None);
    assert_eq!(
        mux.split_pane(missing, (), PathBuf::new(), "nu".into(), Direction::Right),
        None
    );
    let res = mux.reserve_pane();
    assert_eq!(
        mux.place_pane_at(
            res,
            (),
            PathBuf::new(),
            "nu".into(),
            Some((missing, Direction::Right)),
        ),
        Err(PlacePaneError::SplitTargetMissing(missing))
    );
    assert_eq!(mux.pane_count(), 3);
    assert_eq!(mux.tab_count(), 2);
    assert_eq!(mux.active_id(), pane0);
}

#[test]
fn empty_multiplexer_safe_queries_do_not_panic() {
    struct NoTerminal;
    impl TerminalSlot for NoTerminal {
        fn terminal(&self) -> Option<&laztty_core::TerminalSession> {
            None
        }
    }
    let mut mux = Multiplexer::new(NoTerminal, (81, 25), PathBuf::new(), "nu".into());
    let only = mux.active_id();
    let tab = mux.active_tab_id().unwrap();
    drop(mux.close_pane(only));
    assert_eq!(mux.try_active_id(), None);
    assert_eq!(mux.active_tab_id(), None);
    assert_eq!(mux.relative_tab_of(tab, 1), None);
    assert_eq!(mux.active_ssh_host(), None);
    assert_eq!(mux.split_size_for(only, Direction::Right), None);
    assert_eq!(mux.neighbor(Direction::Right), None);
    assert!(!mux.adjust_split(only, Direction::Right, 1));
    mux.drain_inactive();
}

#[test]
fn place_pane_rejects_foreign_and_duplicate_reservations() {
    let mut mux = mux();
    let mut foreign_source = Multiplexer::new((), (81, 25), PathBuf::new(), "nu".into());
    let foreign = foreign_source.reserve_pane();
    assert_eq!(
        mux.place_pane_at(foreign, (), PathBuf::new(), "nu".into(), None),
        Err(PlacePaneError::InvalidReservation(1))
    );
    assert_eq!(mux.pane_count(), 1);

    let existing = mux
        .split_pane(
            mux.active_id(),
            (),
            PathBuf::new(),
            "nu".into(),
            Direction::Right,
        )
        .unwrap();
    let mut duplicate_source = Multiplexer::new((), (81, 25), PathBuf::new(), "nu".into());
    let duplicate = duplicate_source.reserve_pane();
    assert_eq!(duplicate.id(), existing);
    assert_eq!(
        mux.place_pane_at(duplicate, (), PathBuf::new(), "nu".into(), None),
        Err(PlacePaneError::InvalidReservation(existing))
    );
    assert_eq!(mux.pane_count(), 2);
}

#[test]
fn explicit_target_queries_and_resizes_work_on_non_active_tabs() {
    let mut mux = mux();
    let top_left = mux.active_id();
    let tab0 = mux.active_tab_id().unwrap();
    let ssh: SshHost = "example.com".parse().unwrap();
    let right = mux
        .split_pane(
            top_left,
            (),
            PathBuf::new(),
            PaneProgram::Ssh(ssh.clone()),
            Direction::Right,
        )
        .unwrap();
    let bottom_left = mux
        .split_pane(top_left, (), PathBuf::new(), "nu".into(), Direction::Below)
        .unwrap();

    // Create two more tabs and make tab2 active so tab0 is in the background.
    let tab1_pane = mux.add_tab((), PathBuf::new(), "cmd".into());
    let tab1 = mux.tab_for_pane(tab1_pane).unwrap();
    let tab2_pane = mux.add_tab((), PathBuf::new(), "pwsh".into());
    let tab2 = mux.tab_for_pane(tab2_pane).unwrap();
    assert_eq!(mux.active_tab(), 2);
    assert_eq!(mux.active_id(), tab2_pane);

    // SSH host lookup by explicit PaneId works regardless of active tab.
    assert_eq!(mux.ssh_host(right), Some(&ssh));
    assert_eq!(mux.ssh_host(top_left), None);
    assert_eq!(mux.active_ssh_host(), None);

    // Relative tab lookup by explicit TabId does not depend on active_tab.
    assert_eq!(mux.relative_tab_of(tab0, -1), Some(2));
    assert_eq!(mux.relative_tab_of(tab0, 1), Some(1));
    assert_eq!(mux.relative_tab_of(tab1, 1), Some(2));
    assert_eq!(mux.relative_tab_of(tab2, 1), Some(0));
    assert_eq!(mux.relative_tab_of(TabId(3), 1), None);

    // Explicit neighbor_of and record_focus work on background tab0 without
    // changing active_tab, active_id, or tab0's active pane.
    assert_eq!(mux.neighbor_of(top_left, Direction::Right), Some(right));
    assert_eq!(mux.neighbor_of(bottom_left, Direction::Right), Some(right));
    mux.record_focus(bottom_left);
    assert_eq!(mux.active_tab(), 2);
    assert_eq!(mux.active_id(), tab2_pane);
    assert_eq!(mux.tab_active_pane(tab0), Some(top_left));
    assert_eq!(mux.neighbor_of(right, Direction::Left), Some(bottom_left));

    mux.record_focus(top_left);
    assert_eq!(mux.neighbor_of(right, Direction::Left), Some(top_left));
    assert_eq!(mux.active_tab(), 2);
    assert_eq!(mux.active_id(), tab2_pane);

    // Nearest-axis divider adjustment works on a background tab without mutating active state.
    let before = mux.pane_rect(right).unwrap();
    assert!(mux.adjust_split(right, Direction::Left, 3));
    let after = mux.pane_rect(right).unwrap();
    assert_eq!(after.w, before.w + 3);
    assert_eq!(after.x, before.x - 3);
    assert_eq!(mux.active_tab(), 2);
    assert_eq!(mux.active_id(), tab2_pane);

    // Closing a background tab does not disturb active_tab_id or active_id.
    let closed = mux.close_tab(tab1);
    assert_eq!(closed.panes(), &[tab1_pane]);
    assert_eq!(mux.relative_tab_of(tab1, 1), None);
    assert_eq!(mux.active_tab_id(), Some(tab2));
    assert_eq!(mux.active_id(), tab2_pane);
}

#[test]
fn closing_active_pane_falls_back_to_most_recently_focused_pane_in_tab() {
    let mut mux = mux();
    let p0 = mux.active_id();
    let tab0 = mux.active_tab_id().unwrap();
    let p1 = mux
        .split_pane(p0, (), PathBuf::new(), "nu".into(), Direction::Right)
        .unwrap();
    let p2 = mux
        .split_pane(p1, (), PathBuf::new(), "nu".into(), Direction::Right)
        .unwrap();

    // Switch global active_tab to a second tab so tab0 is in the background.
    let other_pane = mux.add_tab((), PathBuf::new(), "cmd".into());
    let tab1 = mux.tab_for_pane(other_pane).unwrap();
    assert_eq!(mux.active_tab_id(), Some(tab1));

    // A view on tab0 visits p1 then p2 via set_tab_active without mutating active_tab.
    assert!(mux.set_tab_active(p1));
    assert!(mux.set_tab_active(p2));
    assert_eq!(mux.active_tab_id(), Some(tab1));
    assert_eq!(mux.active_id(), other_pane);
    assert_eq!(mux.tab_active_pane(tab0), Some(p2));

    // Closing p2 updates tab0's active pane to p1 (most recently focused), not p0.
    let outcome = mux.close_pane(p2);
    assert_eq!(outcome.panes(), &[p2]);
    assert_eq!(mux.tab_active_pane(tab0), Some(p1));
    assert_eq!(mux.active_tab_id(), Some(tab1));
    assert_eq!(mux.active_id(), other_pane);

    // Closing tab1 falls back to tab0 with its last-used pane p1 active.
    let _ = mux.close_tab(tab1);
    assert_eq!(mux.active_tab_id(), Some(tab0));
    assert_eq!(mux.active_id(), p1);
    assert_eq!(mux.tab_active_pane(tab0), Some(p1));
}

#[test]
fn record_focus_on_background_split_breaks_neighbor_ties_without_clobbering_active_state() {
    let mut mux = mux();
    let top_left = mux.active_id();
    let tab0 = mux.active_tab_id().unwrap();
    let right = mux
        .split_pane(top_left, (), PathBuf::new(), "nu".into(), Direction::Right)
        .unwrap();
    // Give top_left a larger shared edge with right so edge overlap alone would
    // favor top_left unless MRU focus is recorded on the newly split pane.
    let bottom_left = mux
        .split_pane(top_left, (), PathBuf::new(), "nu".into(), Direction::Below)
        .unwrap();
    assert!(mux.adjust(top_left, Direction::Below, 2));

    // Simulate Control::Split: record MRU focus on bottom_left without changing
    // active_tab, active_id, or tab0.active.
    mux.record_focus(bottom_left);
    assert_eq!(mux.active_tab_id(), Some(tab0));
    assert_eq!(mux.active_id(), top_left);
    assert_eq!(mux.tab_active_pane(tab0), Some(top_left));
    assert_eq!(mux.neighbor_of(right, Direction::Left), Some(bottom_left));
}

#[test]
fn only_the_originating_local_program_allows_local_document_links() {
    let mut mux = mux();
    let local = mux.active_id();
    let remote = mux.add_tab(
        (),
        PathBuf::new(),
        PaneProgram::Ssh("other-host".parse().unwrap()),
    );
    let placeholder = mux.add_tab((), PathBuf::new(), PaneProgram::SshPlaceholder);
    assert!(mux.is_local_program(local));
    assert!(!mux.is_local_program(remote));
    assert!(!mux.is_local_program(placeholder));
    assert!(!mux.is_local_program(u64::MAX));
}
