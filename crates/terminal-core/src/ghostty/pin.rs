use super::{
    Terminal, check,
    grid::{GridPoint, GridSpace},
    native::NativeTerminal,
};
use anyhow::{Result, ensure};
use ghostty_vt_rs_sys as vt;
use std::ptr::{NonNull, null_mut};

/// Ghostty owns the tracked position while this handle owns its registration.
/// The native coordinate may move, disappear, or become inactive after writes
/// and resize. Moving a pin always requires the terminal that created it.
pub(super) struct Pin {
    handle: NonNull<vt::TrackedGridRefImpl>,
    owner: vt::Terminal,
}

impl Pin {
    pub(super) fn new(terminal: &NativeTerminal, space: GridSpace, x: u16, y: u32) -> Result<Self> {
        let point = GridPoint { x, y }.native(space);
        let mut handle = null_mut();
        let owner = terminal.raw();
        // SAFETY: The handle owns a live terminal and the native output is
        // initialized by the C API on success.
        let result = unsafe { vt::ghostty_terminal_grid_ref_track(owner, point, &mut handle) };
        ensure!(
            result != vt::Result::INVALID_VALUE,
            "grid position outside the terminal"
        );
        check(result, "track grid position")?;
        let handle = NonNull::new(handle).ok_or_else(|| anyhow::anyhow!("empty grid pin"))?;
        Ok(Self { handle, owner })
    }

    pub(super) fn point(&self, space: GridSpace) -> Option<GridPoint> {
        let mut point = vt::PointCoordinate::default();
        // SAFETY: A tracked reference retains its own registration and returns
        // no value when its terminal/screen can no longer resolve the position.
        let result = unsafe {
            vt::ghostty_tracked_grid_ref_point(self.handle.as_ptr(), space.native(), &mut point)
        };
        (result == vt::Result::SUCCESS).then(|| point.into())
    }

    pub(super) fn has_value(&self) -> bool {
        // SAFETY: The handle is owned here and has not been freed.
        unsafe { vt::ghostty_tracked_grid_ref_has_value(self.handle.as_ptr()) }
    }

    pub(super) fn move_active(&mut self, terminal: &NativeTerminal, x: u16, y: u32) -> bool {
        let owner = terminal.raw();
        if owner != self.owner {
            return false;
        }
        let point = GridPoint { x, y }.native(GridSpace::Active);
        // SAFETY: The live terminal matches this pin's owner. Ghostty also
        // checks the pin's screen and validates the requested coordinates.
        (unsafe { vt::ghostty_tracked_grid_ref_set(self.handle.as_ptr(), owner, point) })
            == vt::Result::SUCCESS
    }
}

impl Drop for Pin {
    fn drop(&mut self) {
        // SAFETY: This is the only Rust owner of the registration. The native
        // API also permits freeing it if the terminal has already gone away.
        unsafe { vt::ghostty_tracked_grid_ref_free(self.handle.as_ptr()) };
    }
}

impl Terminal {
    pub(super) fn pin_at(&self, space: GridSpace, col: u16, row: u32) -> Result<Pin> {
        Pin::new(&self.native, space, col, row)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Size;

    #[test]
    fn cannot_retarget_a_pin_using_another_terminal() {
        let size = Size::new(8, 3).unwrap();
        let origin = Terminal::new(size).unwrap();
        let other = Terminal::new(size).unwrap();
        let mut pin = origin.pin_at(GridSpace::Active, 2, 1).unwrap();
        assert!(!pin.move_active(&other.native, 4, 2));
        let position = pin.point(GridSpace::Active).unwrap();
        assert_eq!((position.x, position.y), (2, 1));
        assert!(pin.move_active(&origin.native, 4, 2));
        let position = pin.point(GridSpace::Active).unwrap();
        assert_eq!((position.x, position.y), (4, 2));
    }
}
