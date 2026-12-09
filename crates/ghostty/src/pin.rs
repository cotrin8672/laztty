use crate::{GridPoint, GridSpace, Terminal};
use anyhow::Result;
use libghostty_vt::grid_ref::TrackedGridRef;

/// A registration that follows its cell through scrollback and reflow.
pub struct Pin(TrackedGridRef<'static>);

impl Pin {
    pub fn point(&self, space: GridSpace) -> Option<GridPoint> {
        self.0
            .point(space.native())
            .ok()?
            .map(GridPoint::from_native)
    }

    pub fn has_value(&self) -> bool {
        self.0.has_value()
    }

    pub fn move_active(&mut self, terminal: &mut Terminal, x: u16, y: u32) -> bool {
        self.0
            .set(
                &mut terminal.inner,
                GridPoint { x, y }.native(GridSpace::Active),
            )
            .is_ok()
    }
}

impl Terminal {
    pub fn pin_at(&self, space: GridSpace, col: u16, row: u32) -> Result<Pin> {
        let point = GridPoint { x: col, y: row }.native(space);
        Ok(Pin(self.inner.track_grid_ref(point)?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cannot_retarget_a_pin_using_another_terminal() {
        let mut origin = Terminal::new(8, 3).unwrap();
        let mut other = Terminal::new(8, 3).unwrap();
        let mut pin = origin.pin_at(GridSpace::Active, 2, 1).unwrap();
        assert!(!pin.move_active(&mut other, 4, 2));
        let position = pin.point(GridSpace::Active).unwrap();
        assert_eq!((position.x, position.y), (2, 1));
        assert!(pin.move_active(&mut origin, 4, 2));
        let position = pin.point(GridSpace::Active).unwrap();
        assert_eq!((position.x, position.y), (4, 2));
    }
}
