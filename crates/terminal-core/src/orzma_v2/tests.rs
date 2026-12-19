use super::*;
use std::collections::BTreeSet;

#[derive(Default)]
struct Mock {
    drawn: BTreeSet<u64>,
    offscreen: BTreeSet<u64>,
    refuse: bool,
}

impl Grid for Mock {
    fn place(
        &mut self,
        key: u64,
        replace: Option<u64>,
        _: Placement,
        _: Option<u64>,
    ) -> Result<(), Code> {
        if self.refuse {
            return Err(Code::Full);
        }
        if let Some(old) = replace {
            self.drawn.remove(&old);
        }
        self.drawn.insert(key);
        Ok(())
    }
    fn visible(&self, key: u64) -> bool {
        !self.offscreen.contains(&key)
    }
    fn remove(&mut self, key: u64) {
        self.drawn.remove(&key);
    }
}

fn issue(state: &mut State, grid: &mut Mock, request: &[u8]) -> Option<Vec<u8>> {
    state.dispatch(grid, request, Instant::now())
}

#[test]
fn rejecting_new_combined_place_does_not_destroy_existing_content() {
    let (mut state, mut grid) = (State::default(), Mock::default());
    assert_eq!(
        issue(&mut state, &mut grid, b"Oa=T,i=8,p=3,r=1,c=1;b2xk").unwrap(),
        b"\x1b_Oi=8,p=3;OK\x1b\\"
    );
    let old = *grid.drawn.first().unwrap();
    grid.refuse = true;
    assert_eq!(
        issue(&mut state, &mut grid, b"Oa=T,i=8,p=3,r=1,c=1;bmV3").unwrap(),
        b"\x1b_Oi=8,p=3;ENOSPC\x1b\\"
    );
    assert_eq!(state.document(old).unwrap().text, "old");
    assert_eq!(grid.drawn.len(), 1);
    state.forget_placement(old);
    assert!(state.document(old).is_none());
}

#[test]
fn case_sensitive_delete_releases_only_unreferenced_content() {
    let (mut state, mut grid) = (State::default(), Mock::default());
    issue(&mut state, &mut grid, b"Oa=T,i=8,p=3,r=1,c=1;b2xk");
    issue(&mut state, &mut grid, b"Oa=p,i=8,p=4,r=1,c=1");
    let last = *grid.drawn.last().unwrap();
    grid.offscreen.insert(last);
    assert_eq!(issue(&mut state, &mut grid, b"Oa=d,d=A"), None);
    assert_eq!(grid.drawn, [last].into_iter().collect());
    assert_eq!(state.document(last).unwrap().text, "old");
    issue(&mut state, &mut grid, b"Oa=d,d=I,i=8,p=4");
    assert!(grid.drawn.is_empty());
    assert!(state.content.is_empty());
}

#[test]
fn newest_by_number_does_not_depend_on_placement_recency() {
    let (mut state, mut grid) = (State::default(), Mock::default());
    assert_eq!(
        issue(&mut state, &mut grid, b"Oa=t,I=3;b25l").unwrap(),
        b"\x1b_Oi=1,I=3;OK\x1b\\"
    );
    assert_eq!(
        issue(&mut state, &mut grid, b"Oa=t,I=3;dHdv").unwrap(),
        b"\x1b_Oi=2,I=3;OK\x1b\\"
    );
    issue(&mut state, &mut grid, b"Oa=p,i=1,c=1,r=1");
    assert_eq!(
        issue(&mut state, &mut grid, b"Oa=p,I=3,c=1,r=1").unwrap(),
        b"\x1b_Oi=2;OK\x1b\\"
    );
}

#[test]
fn virtual_feature_query_does_not_interrupt_transfer() {
    let (mut state, mut grid) = (State::default(), Mock::default());
    assert_eq!(issue(&mut state, &mut grid, b"Oa=t,i=5,m=1;PGI+"), None);
    assert_eq!(
        issue(&mut state, &mut grid, b"Oa=q,i=7,e=T,U=1,q=2").unwrap(),
        b"\x1b_Oi=7,e=T,U=1;OK\x1b\\"
    );
    assert!(grid.drawn.is_empty());
    assert!(state.content.is_empty());
    assert_eq!(
        issue(&mut state, &mut grid, b"Om=0;eDwvYj4=").unwrap(),
        b"\x1b_Oi=5;OK\x1b\\"
    );
    assert_eq!(
        state.content[&Id::new(5).unwrap()].document.text,
        "<b>x</b>"
    );
    assert!(!state.content[&Id::new(5).unwrap()].document.svg);
    state.cancel_transfer();
}

#[test]
fn virtual_placement_has_no_visible_bulk_delete_target() {
    let (mut state, mut grid) = (State::default(), Mock::default());
    assert_eq!(
        issue(&mut state, &mut grid, b"Oa=T,i=8,p=3,U=1,r=1,c=1;b2xk").unwrap(),
        b"\x1b_Oi=8,p=3;OK\x1b\\",
    );
    let id = Id::new(8).unwrap();
    let p = Id::new(3).unwrap();
    let (key, cfg) = state.virtual_targets(id, Some(p)).next().unwrap();
    assert_eq!(cfg.anchor, wire::Anchor::Virtual);
    assert_eq!(
        state
            .virtual_targets(id, Some(Id::new(11).unwrap()))
            .count(),
        0
    );
    issue(&mut state, &mut grid, b"Oa=d,d=A");
    assert!(state.document(key).is_some());
    issue(&mut state, &mut grid, b"Oa=d,d=I,i=8,p=3");
    assert!(state.document(key).is_none());
    assert!(state.content.is_empty());
}
