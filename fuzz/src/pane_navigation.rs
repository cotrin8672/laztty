use laztty_session::{
    Direction::{Above, Below, Left, Right},
    Multiplexer, PaneId, PanePlacement,
};
use std::collections::BTreeMap;

const SIZE: (u16, u16) = (41, 21);

pub fn check_pane_navigation(input: &[u8]) {
    let mut mux = Multiplexer::new((), SIZE, Default::default(), "shell".into());
    let mut focused = BTreeMap::from([(mux.active_id(), 1)]);
    for (step, &byte) in input.iter().take(32).enumerate() {
        // Three selector bits, three operation bits, two direction bits.
        let panes = mux.visible();
        let id = panes[usize::from(byte >> 5) % panes.len()].id;
        let direction = [Left, Right, Above, Below][usize::from(byte & 3)];
        match (byte >> 2) & 7 {
            0..=2 if panes.len() < 8 && mux.split_size_for(id, direction).is_some() => {
                // Unfocused siblings tie on recency, so shared edge length matters.
                mux.split_pane(id, (), Default::default(), "shell".into(), direction)
                    .unwrap();
            }
            3 | 4 => {
                mux.adjust_split(id, direction, 1 + i32::from((byte >> 2) & 1));
            }
            5 | 6 => {
                mux.activate(id);
                focused.insert(id, step + 2);
            }
            7 if panes.len() > 1 => {
                let active = mux.active_id();
                assert_eq!(mux.close_pane(id).panes(), &[id]);
                if active == id {
                    focused.insert(mux.active_id(), step + 2);
                }
            }
            _ => continue,
        }
        check_neighbors(&mux, &focused, step);
    }
}

// Assign each internal separator to the pane on its left/top. The resulting
// tiling has no gaps, so only a pane touching the queried edge can be nearest.
fn bounds(pane: &PanePlacement) -> (usize, usize, usize, usize) {
    let r = pane.rect;
    let x = r.x + r.w;
    let y = r.y + r.h;
    (
        usize::from(r.x) + 1,
        usize::from(r.y) + 1,
        usize::from(x + u16::from(x < SIZE.0)) + 1,
        usize::from(y + u16::from(y < SIZE.1)) + 1,
    )
}

fn check_neighbors(mux: &Multiplexer<()>, focused: &BTreeMap<PaneId, usize>, step: usize) {
    let panes = mux.visible();
    // Empty border cells represent the four window edges.
    let mut grid = [[None; SIZE.0 as usize + 2]; SIZE.1 as usize + 2];
    for pane in &panes {
        let (left, top, right, bottom) = bounds(pane);
        for row in &mut grid[top..bottom] {
            row[left..right].fill(Some(pane.id));
        }
    }
    for pane in &panes {
        let (left, top, right, bottom) = bounds(pane);
        for dir in [Left, Right, Above, Below] {
            let mut edge = BTreeMap::new();
            let count = |id| *edge.entry(id).or_insert(0) += 1;
            match dir {
                Left | Right => {
                    let x = if dir == Left { left - 1 } else { right };
                    grid[top..bottom]
                        .iter()
                        .filter_map(|row| row[x])
                        .for_each(count);
                }
                Above | Below => {
                    let y = if dir == Above { top - 1 } else { bottom };
                    grid[y][left..right]
                        .iter()
                        .flatten()
                        .copied()
                        .for_each(count);
                }
            }
            // max_by_key returns the last tie. Preserve the first pane in layout order.
            let expected = panes
                .iter()
                .rev()
                .map(|p| p.id)
                .filter(|id| edge.contains_key(id))
                .max_by_key(|id| (focused.get(id).copied().unwrap_or(0), edge[id]));
            assert_eq!(
                mux.neighbor_of(pane.id, dir),
                expected,
                "step {step}, pane {pane:?}, {dir:?}"
            );
        }
    }
}
