use super::{Live, PaneId, Reply};
use crate::session_wire::HistoryAction;
use anyhow::{Context, Result, ensure};
use laztty_core::{
    CopyCommand, Frame, FrameHistory, HistorySearch, MatchType, Rgb, TerminalSession,
};

#[derive(Default)]
pub(in crate::session_server) struct History {
    search: Option<Search>,
    last: Option<(PaneId, String, MatchType)>,
}

struct Search {
    pane: PaneId,
    query: HistorySearch,
    foreground: Option<Rgb>,
    background: Option<Rgb>,
}

impl Live {
    pub(super) fn history(
        &mut self,
        id: u64,
        pane: PaneId,
        action: HistoryAction,
    ) -> Result<(Reply, bool)> {
        let view = self.views.get_mut(&id).context("attachment has ended")?;
        let Some(terminal) = self.mux.terminal(pane) else {
            view.history.close(pane);
            return Ok((Reply::Ok, false));
        };
        if !matches!(action, HistoryAction::Close) {
            ensure!(
                self.mux.visible_rect_in(view.location.tab, pane).is_some(),
                "pane is not visible"
            );
        }
        if matches!(action, HistoryAction::CopyOrInterrupt) {
            if let Some(text) = terminal.attachment_selection(id) {
                return Ok((Reply::CopiedOutput(text), false));
            }
            return self.apply_input(id, pane, super::Input::Text("\x03".into()));
        }
        let text = view.history.apply(terminal, id, pane, action)?;
        view.changed();
        Ok((text.map_or(Reply::Ok, Reply::CopiedOutput), false))
    }
}

impl History {
    fn close(&mut self, pane: PaneId) {
        if self.search.as_ref().is_some_and(|s| s.pane == pane)
            && let Some(search) = self.search.take()
        {
            self.last = Some((pane, search.query.query().to_owned(), search.query.kind()));
        }
    }

    fn apply(
        &mut self,
        terminal: &TerminalSession,
        id: u64,
        pane: PaneId,
        action: HistoryAction,
    ) -> Result<Option<String>> {
        use HistoryAction::*;
        match action {
            Select(hit) => terminal.select_attachment(id, hit),
            ClearScrollback => terminal.clear_scrollback(),
            CopyMode {
                command,
                repeats,
                target,
            } => terminal.attachment_copy_command(id, command, repeats, target),
            Yank | Close => {
                let text = matches!(action, Yank)
                    .then(|| terminal.attachment_selection(id))
                    .flatten();
                self.close(pane);
                terminal.attachment_copy_command(id, CopyCommand::Close, 1, None);
                return Ok(text);
            }
            Search {
                foreground,
                background,
            } => {
                let initial = terminal.attachment_selection(id).unwrap_or_default();
                let initial = initial.trim_end_matches(['\r', '\n']);
                let (text, kind) = if initial.is_empty() {
                    self.last
                        .as_ref()
                        .filter(|last| last.0 == pane)
                        .map(|(_, text, kind)| (text.clone(), *kind))
                        .unwrap_or_default()
                } else {
                    (initial.to_owned(), MatchType::default())
                };
                self.search = Some(self::Search {
                    pane,
                    query: HistorySearch::new(text, kind),
                    foreground,
                    background,
                });
            }
            Copy => {
                let text = match self.search.as_mut().filter(|s| s.pane == pane) {
                    Some(search) => terminal.search_match_text(&mut search.query),
                    None => terminal.attachment_selection(id),
                };
                return Ok(text);
            }
            edit => {
                if let Some(search) = self.search.as_mut().filter(|s| s.pane == pane) {
                    search.edit(terminal, edit)?;
                }
            }
        }
        Ok(None)
    }

    pub(super) fn frame(
        &mut self,
        terminal: &TerminalSession,
        id: u64,
        pane: PaneId,
        preceding: bool,
    ) -> (Frame, FrameHistory) {
        let Some(search) = self.search.as_mut().filter(|s| s.pane == pane) else {
            return terminal.frame_for_attachment(id, preceding);
        };
        let (mut frame, history) = terminal.attachment_search_frame(id, &mut search.query);
        let fg = search.foreground.unwrap_or(frame.default_bg);
        let bg = search.background.unwrap_or(frame.default_fg);
        crate::search::draw(&search.query, &mut frame, fg, bg);
        (frame, history)
    }
}

impl Search {
    fn edit(&mut self, terminal: &TerminalSession, edit: HistoryAction) -> Result<()> {
        use HistoryAction::*;
        let query = &mut self.query;
        match edit {
            Append(text) => {
                ensure!(
                    query.query().len().saturating_add(text.len()) <= 64 * 1024,
                    "search query too long"
                );
                crate::search::append(query, &text);
            }
            Backspace(count) => crate::search::backspace(query, usize::from(count.max(1))),
            Step { newer, page } => terminal.search_step(query, newer, page),
            Cycle => query.set_query(query.query().to_owned(), query.kind().next()),
            ClearQuery => query.set_query(String::new(), query.kind()),
            _ => unreachable!("only search edits are forwarded"),
        }
        Ok(())
    }
}
