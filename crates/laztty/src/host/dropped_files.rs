use laztty_session::PaneId;
mod ole;
#[cfg(test)]
mod tests;

use super::Host;
use anyhow::Result;
use laztty_core::{KittyDropPosition, KittyDropStatus};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};
use windows_sys::Win32::{
    Foundation::POINT,
    UI::Shell::{DragFinish, DragQueryFileW, DragQueryPoint, HDROP},
};

pub(super) use ole::Registration;

/// A WM_DROPFILES message transfers ownership to the window procedure.
pub(super) unsafe fn take_drop(drop: HDROP) -> Option<(POINT, Vec<PathBuf>)> {
    let mut point = POINT::default();
    // SAFETY: Called for the owned message handle. DragQueryPoint reports
    // whether this point is in the receiving window's client area.
    let paths = unsafe {
        let paths = if DragQueryPoint(drop, &mut point) != 0 {
            read_paths(drop)
        } else {
            Vec::new()
        };
        DragFinish(drop);
        paths
    };
    (!paths.is_empty()).then_some((point, paths))
}

/// Copy the names from a borrowed CF_HDROP. The caller still owns the medium.
unsafe fn read_paths(drop: HDROP) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    // SAFETY: The caller provides a live HDROP and retains its ownership.
    unsafe {
        let count = DragQueryFileW(drop, u32::MAX, std::ptr::null_mut(), 0);
        for index in 0..count {
            let len = DragQueryFileW(drop, index, std::ptr::null_mut(), 0);
            let Some(capacity) = len.checked_add(1).filter(|&capacity| capacity > 1) else {
                continue;
            };
            let mut buf = vec![0; capacity as usize];
            if DragQueryFileW(drop, index, buf.as_mut_ptr(), capacity) != len {
                continue;
            }
            if let Ok(path) = String::from_utf16(&buf[..len as usize])
                && !path.chars().any(char::is_control)
            {
                paths.push(PathBuf::from(path));
            }
        }
    }
    paths
}

#[derive(Default)]
pub(super) struct FileDrag {
    pane: Option<PaneId>,
    // A TUI that opts out during this drag must never get a fallback paste.
    protocol_panes: BTreeSet<PaneId>,
}

impl Host {
    fn file_drop_position(&self, point: POINT) -> Option<(PaneId, KittyDropPosition)> {
        let (pane, col, y) = self.pane_at_pixel(point)?;
        let (x, _) = self
            .pane_grid(pane.id, pane.rect)
            .local_pixel((point.x, point.y));
        let (x, y) = (u32::try_from(x).ok()?, u32::try_from(y).ok()?);
        let row = (y / self.renderer.cell_size().1).try_into().ok()?;
        Some((pane.id, KittyDropPosition { col, row, x, y }))
    }

    fn file_drop_is_local_ui(&self, pane: PaneId) -> bool {
        pane == self.session.active_id()
            && (self.copy_mode || self.search.is_some() || self.command_palette.is_some())
    }

    fn leave_file_drag_pane(&mut self) -> Result<()> {
        if let Some(pane) = self.file_drag.pane.take()
            && let Some(session) = self.session.session(pane)
        {
            session.kitty_drag_left()?;
        }
        Ok(())
    }

    fn end_file_drag(&mut self) -> Result<()> {
        self.file_drag.protocol_panes.clear();
        self.leave_file_drag_pane()
    }

    fn move_file_drag(&mut self, point: Option<POINT>) -> Result<bool> {
        let destination = point.and_then(|point| self.file_drop_position(point));
        let pane = destination.map(|(pane, _)| pane);
        if pane != self.file_drag.pane {
            self.leave_file_drag_pane()?;
        }
        let Some((pane, position)) = destination else {
            return Ok(false);
        };
        let protocol = self.file_drag.protocol_panes.contains(&pane);
        if self.file_drop_is_local_ui(pane) {
            self.leave_file_drag_pane()?;
            return Ok(!self.copy_mode && !protocol);
        }
        let Some(session) = self.session.session(pane) else {
            return Ok(false);
        };
        self.file_drag.pane = Some(pane);
        let status = session.kitty_drag_moved(position)?;
        if status != KittyDropStatus::Disabled {
            self.file_drag.protocol_panes.insert(pane);
        }
        Ok(match status {
            KittyDropStatus::Copy => true,
            KittyDropStatus::Disabled => !protocol,
            KittyDropStatus::Reject => false,
        })
    }

    pub(super) fn finish_file_drop(&mut self, point: POINT, paths: &[PathBuf]) -> Result<bool> {
        let dropped = self.drop_files_at(point, paths);
        let end = self.end_file_drag();
        let accepted = dropped?;
        end?;
        Ok(accepted)
    }

    fn drop_files_at(&mut self, point: POINT, paths: &[PathBuf]) -> Result<bool> {
        let Some((pane, position)) = self.file_drop_position(point) else {
            return Ok(false);
        };
        if paths.is_empty() {
            return Ok(false);
        }
        if self.file_drag.pane != Some(pane) {
            self.leave_file_drag_pane()?;
        }
        let protocol = self.file_drag.protocol_panes.contains(&pane);
        if self.file_drop_is_local_ui(pane) {
            if self.copy_mode || protocol {
                return Ok(false);
            }
            let text = paths
                .iter()
                .filter_map(|path| path.to_str())
                .collect::<Vec<_>>()
                .join(" ");
            if let Some(search) = &mut self.search {
                crate::search::append(search, &text);
            } else if let Some(palette) = &mut self.command_palette {
                palette.type_text(&text);
            }
            self.invalidate();
            return Ok(true);
        }
        let Some(session) = self.session.session(pane) else {
            return Ok(false);
        };
        match session.kitty_drop_files(position, paths)? {
            KittyDropStatus::Copy => {
                // The pane now owns this completed drop until the client reads it.
                self.file_drag.pane = None;
                return Ok(true);
            }
            KittyDropStatus::Reject => return Ok(false),
            KittyDropStatus::Disabled if protocol => return Ok(false),
            KittyDropStatus::Disabled => {}
        }
        let quoting = if session.modes().alternate_screen {
            Quoting::Windows
        } else {
            self.session
                .program(pane)
                .map_or(Quoting::Windows, Quoting::for_program)
        };
        let text = arguments(paths.iter().filter_map(|path| path.to_str()), quoting);
        if pane == self.session.active_id() {
            self.clear_selection();
            self.session.paste(&text)?;
        } else {
            session.clear_selection();
            session.paste(&text)?;
        }
        self.invalidate();
        Ok(true)
    }
}

#[derive(Clone, Copy)]
enum Quoting {
    Windows,
    Nushell,
    PowerShell,
}

impl Quoting {
    fn for_program(program: &str) -> Self {
        let name = Path::new(program)
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy();
        match name.to_ascii_lowercase().as_str() {
            "nu" => Self::Nushell,
            "pwsh" | "powershell" => Self::PowerShell,
            _ => Self::Windows,
        }
    }
}

fn arguments<'a>(paths: impl IntoIterator<Item = &'a str>, quoting: Quoting) -> String {
    let mut text = String::new();
    for path in paths {
        if path
            .chars()
            .all(|c| c.is_alphanumeric() || "_.:/\\-".contains(c))
        {
            text.push_str(path);
        } else if matches!(quoting, Quoting::Nushell) && path.contains('\'') {
            text.push('"');
            text.push_str(&path.replace('\\', "\\\\").replace('"', "\\\""));
            text.push('"');
        } else if matches!(quoting, Quoting::Nushell | Quoting::PowerShell) {
            text.push('\'');
            for c in path.chars() {
                if matches!(quoting, Quoting::PowerShell)
                    && matches!(c, '\'' | '‘' | '’' | '‚' | '‛')
                {
                    text.push(c);
                }
                text.push(c);
            }
            text.push('\'');
        } else {
            text.push('"');
            text.push_str(path);
            text.push('"');
        }
        text.push(' ');
    }
    text
}
