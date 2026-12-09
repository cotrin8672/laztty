#![forbid(unsafe_code)]

mod vi;

use self::vi::{Direction, ViGrid};
use super::{GridPoint, GridSpace, Pin, SelectionRange, Terminal};
use crate::{CopyCommand, Cursor, CursorShape, Scroll, SelectionKind};

#[derive(Clone, Copy)]
struct Jump {
    direction: Direction,
    before: bool,
    target: char,
}

struct CopySelection {
    anchor: Pin,
    kind: SelectionKind,
}

pub(super) struct CopyMode {
    cursor: Pin,
    selection: Option<CopySelection>,
    pending_jump: Option<(Direction, bool)>,
    last_jump: Option<Jump>,
    alternate: bool,
}

impl CopyMode {
    pub(super) fn clear_selection(&mut self) {
        self.selection = None;
    }

    fn selection_range(&self, grid: &ViGrid<'_>) -> Option<SelectionRange> {
        let selection = self.selection.as_ref()?;
        let anchor = grid.glyph_start(selection.anchor.point(GridSpace::Screen)?);
        let cursor = grid.glyph_start(self.cursor.point(GridSpace::Screen)?);
        let (mut start, mut end) = if (anchor.y, anchor.x) <= (cursor.y, cursor.x) {
            (anchor, cursor)
        } else {
            (cursor, anchor)
        };
        match selection.kind {
            SelectionKind::Line => {
                start = GridPoint {
                    x: 0,
                    y: grid.line_start(start.y),
                };
                end = GridPoint {
                    x: grid.last_col,
                    y: grid.line_end(end.y),
                };
            }
            SelectionKind::Block => {
                start.x = anchor.x.min(cursor.x);
                end.x = anchor.x.max(cursor.x);
            }
            _ => end = grid.glyph_end(end),
        }
        Some(SelectionRange {
            start,
            end,
            rectangle: selection.kind == SelectionKind::Block,
        })
    }
}

impl Terminal {
    fn open_copy_mode(&mut self) -> Option<CopyMode> {
        let grid = ViGrid::new(self);
        let (x, y) = self.native.cursor_position();
        let row = grid.last_row + 1 - u32::from(grid.rows) + u32::from(y);
        let point = if (grid.viewport_top..=grid.viewport_bottom()).contains(&row) {
            grid.glyph_start(GridPoint { x, y: row })
        } else {
            GridPoint {
                x: 0,
                y: grid.viewport_top,
            }
        };
        let cursor = self.pin_at(GridSpace::Screen, point.x, point.y).ok()?;
        self.clear_selection();
        Some(CopyMode {
            cursor,
            selection: None,
            pending_jump: None,
            last_jump: None,
            alternate: self.native.alternate(),
        })
    }

    fn take_copy(&mut self) -> Option<CopyMode> {
        let copy = self.copy.take()?;
        if copy.alternate == self.native.alternate()
            && copy.cursor.point(GridSpace::Screen).is_some()
        {
            Some(copy)
        } else {
            self.open_copy_mode()
        }
    }

    pub(crate) fn copy_command(&mut self, command: CopyCommand) {
        use CopyCommand::*;
        match command {
            Close => {
                if self.copy.take().is_some() {
                    self.clear_selection();
                    self.scroll(Scroll::Bottom);
                }
                return;
            }
            Start if self.copy.is_none() => {
                self.copy = self.open_copy_mode();
                return;
            }
            _ => {}
        }
        let Some(mut copy) = self.take_copy() else {
            return;
        };
        self.apply_copy_command(&mut copy, command);
        self.copy = Some(copy);
    }

    fn apply_copy_command(&mut self, copy: &mut CopyMode, command: CopyCommand) {
        use CopyCommand::*;
        let grid = ViGrid::new(self);
        let Some(point) = copy.cursor.point(GridSpace::Screen) else {
            return;
        };
        let point = grid.glyph_start(point);
        let next = match command {
            Motion(motion) => grid.motion(point, motion),
            StartOfLine => GridPoint { x: 0, y: point.y },
            EndOfContent => grid.end_of_content(point.y),
            NextLine => GridPoint {
                x: 0,
                y: (point.y + 1).min(grid.last_row),
            },
            HistoryTop => GridPoint { y: 0, ..point },
            HistoryBottom => GridPoint {
                y: grid.last_row,
                ..point
            },
            Page(half_pages) => {
                let distance = i32::from(grid.rows) * i32::from(half_pages) / 2;
                let y = point.y.saturating_add_signed(distance).min(grid.last_row);
                if distance != 0 {
                    self.scroll(Scroll::Delta(-distance));
                }
                GridPoint { y, ..point }
            }
            CellSelection | LineSelection | BlockSelection => {
                let kind = match command {
                    LineSelection => SelectionKind::Line,
                    BlockSelection => SelectionKind::Block,
                    _ => SelectionKind::Simple,
                };
                self.toggle_copy_selection(copy, point, kind);
                return;
            }
            StartJump { forward, before } => {
                let direction = if forward {
                    Direction::Forward
                } else {
                    Direction::Backward
                };
                copy.pending_jump = Some((direction, before));
                return;
            }
            CancelJump => {
                copy.pending_jump = None;
                return;
            }
            RepeatJump { reverse } => {
                let Some(mut jump) = copy.last_jump else {
                    return;
                };
                if reverse {
                    jump.direction = jump.direction.opposite();
                }
                let Some(next) = grid.jump(point, jump.direction, jump.target, jump.before, true)
                else {
                    return;
                };
                next
            }
            OtherEnd { horizontal } => {
                self.swap_copy_ends(copy, point, horizontal);
                return;
            }
            Start | Close => return,
        };
        self.move_copy_cursor(copy, next);
    }

    pub(crate) fn copy_jump_pending(&self) -> bool {
        self.copy.as_ref().is_some_and(|copy| {
            copy.alternate == self.native.alternate() && copy.pending_jump.is_some()
        })
    }

    pub(crate) fn copy_jump_target(&mut self, target: char) -> bool {
        if !self.copy_jump_pending() {
            return false;
        }
        let Some(mut copy) = self.take_copy() else {
            return false;
        };
        let mut handled = false;
        if let Some((direction, before)) = copy.pending_jump.take()
            && let Some(point) = copy.cursor.point(GridSpace::Screen)
        {
            handled = true;
            copy.last_jump = Some(Jump {
                direction,
                before,
                target,
            });
            let grid = ViGrid::new(self);
            if let Some(next) = grid.jump(grid.glyph_start(point), direction, target, before, false)
            {
                self.move_copy_cursor(&mut copy, next);
            }
        }
        self.copy = Some(copy);
        handled
    }

    fn move_copy_cursor(&mut self, copy: &mut CopyMode, point: GridPoint) {
        let grid = ViGrid::new(self);
        let point = grid.glyph_start(point);
        let top = grid.viewport_top;
        let bottom = grid.viewport_bottom();
        if point.y < top {
            self.scroll(Scroll::Delta((top - point.y) as i32));
        } else if point.y > bottom {
            self.scroll(Scroll::Delta(-((point.y - bottom) as i32)));
        }
        if copy.cursor.point(GridSpace::Screen) != Some(point)
            && let Ok(pin) = self.pin_at(GridSpace::Screen, point.x, point.y)
        {
            copy.cursor = pin;
            if copy.selection.is_some() {
                self.set_copy_selection(copy);
            }
        }
    }

    fn toggle_copy_selection(
        &mut self,
        copy: &mut CopyMode,
        point: GridPoint,
        kind: SelectionKind,
    ) {
        match copy.selection.as_mut() {
            Some(selection) if selection.kind == kind => copy.clear_selection(),
            Some(selection) => selection.kind = kind,
            None => {
                copy.selection = self
                    .pin_at(GridSpace::Screen, point.x, point.y)
                    .ok()
                    .map(|anchor| CopySelection { anchor, kind });
            }
        }
        self.set_copy_selection(copy);
    }

    fn swap_copy_ends(&mut self, copy: &mut CopyMode, point: GridPoint, horizontal: bool) {
        let Some(selection) = copy.selection.as_mut() else {
            return;
        };
        let Some(anchor) = selection.anchor.point(GridSpace::Screen) else {
            return;
        };
        let (new_anchor, destination) = if horizontal && selection.kind == SelectionKind::Block {
            (
                GridPoint {
                    x: point.x,
                    y: anchor.y,
                },
                GridPoint {
                    x: anchor.x,
                    y: point.y,
                },
            )
        } else {
            (point, anchor)
        };
        if let Ok(pin) = self.pin_at(GridSpace::Screen, new_anchor.x, new_anchor.y) {
            selection.anchor = pin;
            self.move_copy_cursor(copy, destination);
        }
    }

    fn set_copy_selection(&mut self, copy: &mut CopyMode) {
        let range = copy.selection_range(&ViGrid::new(self));
        if range.is_none() {
            copy.clear_selection();
        }
        self.mouse_selection = None;
        self.install_selection(range);
    }

    pub(crate) fn copy_active(&self) -> bool {
        self.copy
            .as_ref()
            .is_some_and(|copy| copy.alternate == self.native.alternate())
    }

    pub(crate) fn copy_cursor(
        &self,
        ordinary: Option<Cursor>,
        preceding: bool,
    ) -> (Option<Cursor>, Option<Cursor>) {
        let Some(copy) = self
            .copy
            .as_ref()
            .filter(|copy| copy.alternate == self.native.alternate())
        else {
            return (ordinary, None);
        };
        let Some(point) = copy.cursor.point(GridSpace::Screen) else {
            return (None, None);
        };
        let grid = ViGrid::new(self);
        let point = grid.glyph_start(point);
        let cursor = |row| Cursor {
            col: point.x,
            row,
            shape: CursorShape::Block,
            blinking: false,
        };
        if (grid.viewport_top..=grid.viewport_bottom()).contains(&point.y) {
            (Some(cursor((point.y - grid.viewport_top) as u16)), None)
        } else if preceding && grid.viewport_top.checked_sub(1) == Some(point.y) {
            (None, Some(cursor(0)))
        } else {
            (None, None)
        }
    }

    pub(super) fn copy_line_selection(&self) -> bool {
        self.copy.as_ref().is_some_and(|copy| {
            copy.alternate == self.native.alternate()
                && copy
                    .selection
                    .as_ref()
                    .is_some_and(|selection| selection.kind == SelectionKind::Line)
        })
    }
}

#[cfg(test)]
mod tests;
