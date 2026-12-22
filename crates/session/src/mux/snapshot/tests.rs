use super::*;
use crate::Direction;
use crate::snapshot::{MAX_DEPTH, MAX_PANES};
use serde_json::{Value, json};

fn fixture() -> Value {
    json!({
        "next_tab_id": 3, "next_pane_id": 4, "last_location": [0,1],
        "tabs": [
            {"id":0,"active_pane":1,"layout":{
                "kind":"split","orientation":"vertical","ratio":0.25,
                "a":{"kind":"leaf","pane":0},"b":{"kind":"leaf","pane":1}
            }},
            {"id":1,"active_pane":2,"layout":{"kind":"leaf","pane":2}}
        ],
        "panes": [
            {"id":0,"kind":"Local","start_dir":"C:/first","data":10},
            {"id":1,"kind":"SshPlaceholder","start_dir":"C:/second","data":20},
            {"id":2,"kind":"Local","start_dir":"C:/third","data":30}
        ]
    })
}

fn restored_program(kind: PaneKind) -> PaneProgram {
    match kind {
        PaneKind::Local => "shell".into(),
        PaneKind::SshPlaceholder => PaneProgram::SshPlaceholder,
    }
}

#[test]
fn unstarted_slots_keep_tab_metadata_and_layout_through_resize_and_reap() {
    struct Dormant;
    impl crate::TerminalSlot for Dormant {
        fn terminal(&self) -> Option<&laztty_core::TerminalSession> {
            None
        }
    }

    let saved: MuxSnapshot<u32> = serde_json::from_value(fixture()).unwrap();
    let mut mux = Multiplexer::restore(saved.validate().unwrap(), (80, 24), |_, kind, _| {
        (Dormant, restored_program(kind))
    });
    mux.resize_all((120, 42), (8, 16)).unwrap();
    mux.drain_inactive();
    assert!(
        mux.reap_exited_if(|_| panic!("dormant pane cannot exit"))
            .panes()
            .is_empty()
    );
    assert!(
        mux.reap_exited_with(|_, _| panic!("nothing to remove"))
            .panes()
            .is_empty()
    );
    assert!(mux.reap_exited().panes().is_empty());
    assert_eq!(mux.pane_count(), 3);
    assert_eq!(mux.pane_rect(1).unwrap().x, 30);
    assert!(mux.activate_tab(1));
    assert!(mux.terminal(2).is_none());
    assert_eq!(mux.pane_rect(2), Some(PaneRect::sized(120, 42)));
    assert_eq!(mux.active_directory(), PathBuf::from("C:/third"));
    let tab = mux.tab_info().find(|tab| tab.active).unwrap();
    assert_eq!(tab.summary.directory, "C:/third");
    assert_eq!(tab.summary.program, "shell");
    assert_eq!(mux.close_tab(tab.id).panes(), &[2]);
}

#[test]
fn replacing_a_hidden_slot_preserves_geometry_selection_and_retired_ids() {
    let saved: MuxSnapshot<u32> = serde_json::from_value(fixture()).unwrap();
    let layout = saved.map_data(|_, _| ()).validate().unwrap();
    let mut mux = Multiplexer::restore(layout, (120, 42), |_, kind, ()| {
        (None, restored_program(kind))
    });
    assert!(mux.activate_tab(1));
    let last = (mux.active_tab_id().unwrap(), mux.active_id());
    let mut expected = mux.snapshot(last, |_, &value| value);
    assert_eq!(mux.visible_rect_in(last.0, 0), None);
    assert_eq!(mux.pane_rect(0), Some(PaneRect::sized(29, 42)));
    assert_eq!(
        mux.replace_pane_session(0, Some(40), "C:/fallback".into(), "nu".into()),
        Some(None)
    );
    assert_eq!(mux.active_id(), last.1);
    assert_eq!(mux.program(0), Some("nu"));
    assert_eq!(mux.pane_rect(0), Some(PaneRect::sized(29, 42)));
    expected.panes[0].data = Some(40);
    expected.panes[0].start_dir = "C:/fallback".into();
    assert_eq!(mux.snapshot(last, |_, &value| value), expected);

    assert_eq!(mux.close_pane(0).panes(), &[0]);
    let closed = mux.snapshot(last, |_, &value| value);
    assert_eq!(
        mux.replace_pane_session(0, Some(50), "C:/late".into(), "cmd".into()),
        None
    );
    assert_eq!(mux.snapshot(last, |_, &value| value), closed);
    assert_eq!(mux.active_id(), last.1);
}

#[test]
fn layout_round_trip_recomputes_cells_without_children_or_launch_details() {
    let mut mux = Multiplexer::new(10, (80, 24), "C:/first".into(), "secret-command".into());
    mux.split(
        20,
        "C:/second".into(),
        PaneProgram::Ssh("private-host".parse().unwrap()),
        Direction::Right,
    );
    assert!(mux.adjust(0, Direction::Right, -20));
    mux.add_tab(30, "C:/third".into(), "cmd".into());
    let retired = mux.add_tab(40, PathBuf::new(), "cmd".into());
    let _ = mux.close_pane(retired);
    let last = (mux.tab_at(0).unwrap(), 1);
    let snapshot = mux.snapshot(last, |_, &value| value);
    assert_eq!(serde_json::to_value(snapshot).unwrap(), fixture());

    let saved: MuxSnapshot<u32> = serde_json::from_value(fixture()).unwrap();
    let validated = saved.validate().unwrap();
    assert_eq!(validated.last_location(), last);
    let mut restored = Multiplexer::restore(validated, (120, 42), |_, kind, value| {
        (value, restored_program(kind))
    });
    assert_eq!(restored.active_tab(), 0);
    assert_eq!(restored.active_id(), 1);
    assert_eq!(restored.pane_rect(last.1).unwrap().x, 30);
    assert_eq!(restored.pane_rect(0).unwrap().w, 29);
    assert_eq!(restored.pane_rect(2), Some(PaneRect::sized(120, 42)));
    assert!(restored.active_ssh_host().is_none());
    assert_eq!(
        serde_json::to_value(restored.snapshot(last, |_, &v| v)).unwrap(),
        fixture()
    );

    assert_eq!(restored.neighbor(Direction::Left), Some(0));
    assert!(restored.activate(0));
    restored.split(50, PathBuf::new(), "nu".into(), Direction::Below);
    assert_eq!(restored.active_id(), 4);
    assert_eq!(restored.pane_rect(4).unwrap().y, 21);
    assert_eq!(restored.close_pane(4).panes(), &[4]);
    assert_eq!(restored.active_id(), 0);
    assert_eq!(restored.add_tab(60, PathBuf::new(), "nu".into()), 5);
    assert_eq!(restored.active_tab_id().unwrap().get(), 3);
}

#[test]
fn closing_restored_tab_resumes_nested_split_after_tab_indices_shift() {
    let mut mux = Multiplexer::new(0, (80, 24), PathBuf::new(), "nu".into());
    let top = mux.add_tab(10, PathBuf::new(), "nu".into());
    let editor = mux.active_tab_id().unwrap();
    mux.split(20, PathBuf::new(), "nu".into(), Direction::Below);
    let right = mux.active_id();
    mux.split(30, PathBuf::new(), "nu".into(), Direction::Left);
    let left = mux.active_id();
    assert!(mux.adjust(top, Direction::Below, -6));
    assert!(mux.activate(right));
    let logs = mux.add_tab(40, PathBuf::new(), "nu".into());
    let logs_tab = mux.active_tab_id().unwrap();
    assert_eq!(mux.close_pane(0).panes(), &[0]);

    let saved = mux.snapshot((logs_tab, logs), |_, &value| value);
    let bytes = serde_json::to_vec(&saved).unwrap();
    let decoded: MuxSnapshot<u32> = serde_json::from_slice(&bytes).unwrap();
    let mut restored = Multiplexer::restore(decoded.validate().unwrap(), (100, 40), |_, _, v| {
        (v, "nu".into())
    });
    assert_eq!(restored.active_tab(), 1);
    assert_eq!(restored.active_id(), logs);
    // The hidden tab keeps a quarter-height top pane and a split bottom row.
    assert_eq!(restored.pane_rect(top), Some(PaneRect::sized(100, 9)));
    assert_eq!(restored.close_tab(logs_tab).panes(), &[logs]);
    assert_eq!(restored.active_tab_id(), Some(editor));
    assert_eq!(restored.active_id(), right);
    assert_eq!(restored.session(right), Some(&20));
    assert_eq!(
        restored.pane_rect(right).unwrap(),
        PaneRect {
            x: 50,
            y: 10,
            w: 50,
            h: 30
        }
    );
    assert_eq!(restored.neighbor(Direction::Left), Some(left));
    assert_eq!(restored.close_pane(left).panes(), &[left]);
    assert_eq!(
        restored.pane_rect(right).unwrap(),
        PaneRect {
            x: 0,
            y: 10,
            w: 100,
            h: 30
        }
    );
    assert_eq!(restored.neighbor(Direction::Above), Some(top));
}

#[test]
fn last_location_takes_precedence_over_tab_selection_on_restore() {
    let mut saved: MuxSnapshot<u32> = serde_json::from_value(fixture()).unwrap();
    saved.last_location.1 = 0;
    let mux = Multiplexer::restore(saved.validate().unwrap(), (80, 24), |_, _, value| {
        (value, PaneProgram::Local("shell".into()))
    });
    assert_eq!(mux.active_id(), 0);
    assert_eq!(mux.tab_active_pane(mux.tab_at(1).unwrap()), Some(2));
}

#[test]
fn reject_inconsistent_identity_selection_and_counters() {
    for (pointer, bad) in [
        ("/tabs/1/id", json!(0)),
        ("/panes/1/id", json!(0)),
        ("/tabs/1/layout/pane", json!(1)),
        ("/tabs/0/layout/b/pane", json!(0)),
        ("/tabs/0/layout/a/pane", json!(3)),
        ("/tabs/0/active_pane", json!(2)),
        ("/last_location", json!([1, 0])),
        ("/last_location", json!([3, 0])),
        ("/next_tab_id", json!(1)),
        ("/next_pane_id", json!(2)),
        ("/next_tab_id", json!(u64::MAX)),
        ("/next_pane_id", json!(u64::MAX - 1)),
        ("/tabs", json!([])),
    ] {
        let mut input = fixture();
        *input.pointer_mut(pointer).unwrap() = bad;
        let snapshot: MuxSnapshot<u32> = serde_json::from_value(input).unwrap();
        assert!(snapshot.validate().is_err(), "{pointer}");
    }
    let mut extra: MuxSnapshot<u32> = serde_json::from_value(fixture()).unwrap();
    extra.panes.push(PaneSnapshot {
        id: 3,
        ..extra.panes[0].clone()
    });
    assert!(extra.validate().is_err());
}

#[test]
fn workspace_limits_cover_all_tabs_and_unbalanced_trees() {
    let mut snapshot: MuxSnapshot<u32> = serde_json::from_value(fixture()).unwrap();
    snapshot.next_pane_id = MAX_PANES as u64 + 1;
    snapshot.next_tab_id = MAX_PANES as u64 + 1;
    for id in 3..=MAX_PANES as u64 {
        snapshot.panes.push(PaneSnapshot {
            id,
            ..snapshot.panes[0].clone()
        });
        snapshot.tabs.push(TabSnapshot {
            id: TabId(id),
            active_pane: id,
            layout: LayoutNode::leaf(id),
        });
        if id == MAX_PANES as u64 - 1 {
            assert!(snapshot.clone().validate().is_ok());
        }
    }
    assert!(snapshot.clone().validate().is_err());
    snapshot.panes.pop();
    snapshot.tabs.pop();
    for depth in 2..=MAX_DEPTH + 1 {
        let leaf = snapshot.tabs.pop().unwrap();
        let root = &mut snapshot.tabs[0].layout;
        *root = LayoutNode::split(
            kukaku::SplitOrientation::Horizontal,
            root.clone(),
            leaf.layout,
        );
        if depth == MAX_DEPTH {
            assert!(snapshot.clone().validate().is_ok());
        }
    }
    assert!(snapshot.validate().is_err());
}

use kukaku::LayoutNode;
use std::path::PathBuf;
