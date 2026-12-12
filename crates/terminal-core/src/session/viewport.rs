use crate::{Scroll, Size, TerminalSession, worker};
use anyhow::Result;

impl TerminalSession {
    pub fn set_cell_size(&self, width: u32, height: u32) {
        self.worker
            .query(move |screen| screen.ghostty.set_cell_size(width, height));
    }

    pub fn resize(&self, cols: u16, rows: u16) -> Result<()> {
        let size = Size::new(cols, rows)?;
        let master = worker::lock_or_recover(&self.master);
        let has_pty = master.is_some();
        let change = self.worker.try_query(move |screen| -> Result<_> {
            let (cols, rows) = screen.ghostty.native().grid_size();
            let grid_changed = (cols, rows) != (size.cols, size.rows);
            if grid_changed && !has_pty
                || !grid_changed && !screen.ghostty.native().cell_size_changed()
            {
                // An exited ConPTY may still have output to drain at its previous size.
                return Ok(None);
            }
            let previous = Size { cols, rows };
            screen.collect_native_events();
            let pending = screen.pty_replies.len();
            screen.ghostty.resize(size)?;
            screen.normalize_scroll_fraction();
            screen.revision = screen.revision.wrapping_add(1);
            let mut replies = screen.take_replies();
            let resize_replies = replies.split_off(pending);
            Ok(Some((previous, grid_changed, replies, resize_replies)))
        })??;
        let Some((previous, grid_changed, mut replies, resize_replies)) = change else {
            return Ok(());
        };
        // ResizePseudoConsole can wait for the output pipe. The parser must
        // stay available to drain it while the platform call runs here.
        let resized = match master.as_ref().filter(|_| grid_changed) {
            Some(pty) => pty.resize(size.pty()),
            None => Ok(()),
        };
        if resized.is_ok() {
            replies.extend(resize_replies);
        } else {
            let _ = self.worker.try_update(false, move |screen| {
                screen.collect_native_events();
                let pending = screen.pty_replies.len();
                let _ = screen.ghostty.resize(previous);
                screen.normalize_scroll_fraction();
                screen.revision = screen.revision.wrapping_add(1);
                screen.collect_native_events();
                // Neither the failed resize nor its rollback changed the PTY size.
                screen.pty_replies.truncate(pending);
                ((), true)
            });
        }
        drop(master);
        for reply in replies {
            let _ = self.writer.send(reply);
        }
        resized?;
        self.worker.try_update(true, move |screen| {
            if grid_changed {
                screen.multiple_cursors.clip_to(size.cols, size.rows);
            }
            ((), true)
        })?;
        Ok(())
    }

    pub fn scroll(&self, lines: i32) {
        self.set_scroll(Scroll::Delta(lines));
    }

    pub fn scroll_by_prompt(&self, prompts: i16) {
        self.set_scroll(Scroll::Prompts(prompts));
    }

    pub fn scroll_to_bottom(&self) {
        self.set_scroll(Scroll::Bottom);
    }

    pub fn clear_scrollback(&self) {
        self.worker.update(true, |screen| {
            screen.ghostty.clear_scrollback();
            screen.normalize_scroll_fraction();
            screen.revision = screen.revision.wrapping_add(1);
            ((), true)
        });
    }

    fn set_scroll(&self, action: Scroll) {
        self.worker
            .update(true, move |screen| ((), screen.set_scroll(action)));
    }
}
