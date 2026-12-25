use super::AttachedWindow;
use crate::{
    config::{Action, KeyTableActivation},
    session_wire::ViewAction,
};
use anyhow::{Result, ensure};

impl From<ViewAction> for Action {
    fn from(action: ViewAction) -> Self {
        match action {
            ViewAction::ShowLauncher => Self::ShowLauncher,
            ViewAction::ActivateCommandPalette => Self::ActivateCommandPalette,
            ViewAction::Search => Self::Search,
            ViewAction::ActivateCopyMode => Self::ActivateCopyMode,
            ViewAction::ScrollByPrompt { count } => Self::ScrollByPrompt(count),
            ViewAction::ScrollByPage { count } => Self::ScrollByPage(count),
            ViewAction::ScrollByLine { count } => Self::ScrollByLine(count),
            ViewAction::CopyTo => Self::CopyTo,
            ViewAction::PasteFrom => Self::PasteFrom,
            ViewAction::CopyOrInterrupt => Self::CopyOrInterrupt,
            ViewAction::ActivateKeyTable { name, sticky } => {
                Self::ActivateKeyTable(KeyTableActivation {
                    name,
                    one_shot: !sticky,
                })
            }
            ViewAction::PopKeyTable => Self::PopKeyTable,
            ViewAction::ReleaseWebViewFocus => Self::ReleaseWebViewFocus,
            ViewAction::AdjustSidebarWidth { columns } => Self::AdjustSidebarWidth(columns),
            ViewAction::ReloadConfiguration => Self::ReloadConfiguration,
            ViewAction::MinimizeWindow => Self::MinimizeWindow,
            ViewAction::ToggleMaximizeWindow => Self::ToggleMaximizeWindow,
            ViewAction::ToggleFullScreen => Self::ToggleFullScreen,
            ViewAction::ToggleBackdrop => Self::ToggleBackdrop,
            ViewAction::IncreaseFontSize => Self::IncreaseFontSize,
            ViewAction::DecreaseFontSize => Self::DecreaseFontSize,
            ViewAction::ResetFontSize => Self::ResetFontSize,
            ViewAction::SetCursorColor { color } => Self::SetCursorColor { color },
        }
    }
}

impl AttachedWindow {
    pub(super) fn apply_view_action(&mut self) -> Result<()> {
        let Some(invocation) = self.client.take_view_action() else {
            return Ok(());
        };
        let ticket = invocation.ticket;
        let result = (|| {
            ensure!(!invocation.expired(), "window action expired");
            invocation.action.validate()?;
            ensure!(
                !invocation.action.needs_pane() || !self.client.selection_pending(),
                "view selection is still updating"
            );
            invocation
                .action
                .validate_pane(invocation.pane_id, self.active_terminal())?;
            if invocation.action.needs_foreground() {
                ensure!(
                    self.window.has_focus() && self.focused,
                    "clipboard and interrupt actions require the active foreground window"
                );
            }
            if let ViewAction::ActivateKeyTable { name, .. } = &invocation.action {
                ensure!(
                    self.options.keys.has_table(name),
                    "key table is not configured"
                );
                ensure!(
                    self.shortcut.borrow().key_tables.len() < 32,
                    "key table stack is full"
                );
            }
            self.perform(invocation.action.into(), invocation.pane_id)
        })();
        self.client
            .finish_view_action(ticket, result.err().map(|error| format!("{error:#}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_public_view_action_uses_the_same_typed_shortcut_action() {
        for (view, shortcut) in [
            (ViewAction::ShowLauncher, Action::ShowLauncher),
            (
                ViewAction::ActivateCommandPalette,
                Action::ActivateCommandPalette,
            ),
            (ViewAction::Search, Action::Search),
            (ViewAction::ActivateCopyMode, Action::ActivateCopyMode),
            (
                ViewAction::ScrollByPrompt { count: -3 },
                Action::ScrollByPrompt(-3),
            ),
            (
                ViewAction::ScrollByPage { count: i16::MIN },
                Action::ScrollByPage(i16::MIN),
            ),
            (
                ViewAction::ScrollByLine { count: i16::MAX },
                Action::ScrollByLine(i16::MAX),
            ),
            (ViewAction::CopyTo, Action::CopyTo),
            (ViewAction::PasteFrom, Action::PasteFrom),
            (ViewAction::CopyOrInterrupt, Action::CopyOrInterrupt),
            (
                ViewAction::ActivateKeyTable {
                    name: "editor".into(),
                    sticky: true,
                },
                Action::ActivateKeyTable(KeyTableActivation {
                    name: "editor".into(),
                    one_shot: false,
                }),
            ),
            (
                ViewAction::ActivateKeyTable {
                    name: "editor".into(),
                    sticky: false,
                },
                Action::ActivateKeyTable(KeyTableActivation {
                    name: "editor".into(),
                    one_shot: true,
                }),
            ),
            (ViewAction::PopKeyTable, Action::PopKeyTable),
            (ViewAction::ReleaseWebViewFocus, Action::ReleaseWebViewFocus),
            (
                ViewAction::AdjustSidebarWidth { columns: -2 },
                Action::AdjustSidebarWidth(-2),
            ),
            (ViewAction::ReloadConfiguration, Action::ReloadConfiguration),
            (ViewAction::MinimizeWindow, Action::MinimizeWindow),
            (
                ViewAction::ToggleMaximizeWindow,
                Action::ToggleMaximizeWindow,
            ),
            (ViewAction::ToggleFullScreen, Action::ToggleFullScreen),
            (ViewAction::ToggleBackdrop, Action::ToggleBackdrop),
            (ViewAction::IncreaseFontSize, Action::IncreaseFontSize),
            (ViewAction::DecreaseFontSize, Action::DecreaseFontSize),
            (ViewAction::ResetFontSize, Action::ResetFontSize),
            (
                ViewAction::SetCursorColor { color: None },
                Action::SetCursorColor { color: None },
            ),
            (
                ViewAction::SetCursorColor {
                    color: Some("#123456".into()),
                },
                Action::SetCursorColor {
                    color: Some("#123456".into()),
                },
            ),
        ] {
            let protected = matches!(
                shortcut,
                Action::CopyTo | Action::PasteFrom | Action::CopyOrInterrupt
            );
            assert_eq!(view.needs_foreground(), protected);
            assert!(Action::from(view) == shortcut);
        }
    }
}
