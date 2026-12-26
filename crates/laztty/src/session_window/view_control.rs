use super::AttachedWindow;
use crate::{
    config::{Action, KeyTableActivation},
    session_wire::{ViewAction, ViewInvocation, unix_ms},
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

const MAX_CONTROL_KEY_TABLES: usize = 32;

fn validate_window_action(
    invocation: &ViewInvocation,
    now_ms: u64,
    selected_pane: Option<u64>,
    selecting: bool,
    foreground: bool,
    key_table_depth: impl FnOnce(&str) -> Option<usize>,
) -> Result<()> {
    ensure!(!invocation.expired_at(now_ms), "window action expired");
    invocation.action.validate()?;
    ensure!(
        !invocation.action.needs_pane() || !selecting,
        "view selection is still updating"
    );
    invocation
        .action
        .validate_pane(invocation.pane_id, selected_pane)?;
    ensure!(
        !invocation.action.needs_foreground() || foreground,
        "clipboard and interrupt actions require the active foreground window"
    );
    if let ViewAction::ActivateKeyTable { name, .. } = &invocation.action {
        let depth =
            key_table_depth(name).ok_or_else(|| anyhow::anyhow!("key table is not configured"))?;
        ensure!(depth < MAX_CONTROL_KEY_TABLES, "key table stack is full");
    }
    Ok(())
}

impl AttachedWindow {
    pub(super) fn apply_view_action(&mut self) -> Result<()> {
        let Some(invocation) = self.client.take_view_action() else {
            return Ok(());
        };
        let ticket = invocation.ticket;
        let result = validate_window_action(
            &invocation,
            unix_ms(),
            self.active_terminal(),
            self.client.selection_pending(),
            self.window.has_focus() && self.focused,
            |name| {
                self.options
                    .keys
                    .has_table(name)
                    .then(|| self.shortcut.borrow().key_tables.len())
            },
        )
        .and_then(|()| self.perform(invocation.action.into(), invocation.pane_id));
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

    fn invocation(action: ViewAction, pane_id: Option<u64>) -> ViewInvocation {
        ViewInvocation {
            action,
            pane_id,
            ticket: 1,
            expires_at_ms: 100,
        }
    }

    #[test]
    fn window_action_rechecks_expiry_pinned_selection_and_foreground() {
        for action in [
            ViewAction::CopyTo,
            ViewAction::PasteFrom,
            ViewAction::CopyOrInterrupt,
        ] {
            let call = invocation(action, Some(7));
            let check = |time, active, selecting, foreground| {
                validate_window_action(&call, time, active, selecting, foreground, |_| None)
            };
            assert!(check(99, Some(7), false, true).is_ok());
            assert!(check(100, Some(7), false, true).is_err());
            assert!(check(101, Some(7), false, true).is_err());
            assert!(check(99, Some(7), true, true).is_err());
            assert!(check(99, Some(8), false, true).is_err());
            assert!(check(99, None, false, true).is_err());
            assert!(check(99, Some(7), false, false).is_err());
        }
        let scroll = invocation(ViewAction::ScrollByLine { count: 1 }, Some(7));
        assert!(validate_window_action(&scroll, 99, Some(7), false, false, |_| None).is_ok());
        assert!(validate_window_action(&scroll, 99, Some(7), true, false, |_| None).is_err());
        let font = invocation(ViewAction::ResetFontSize, None);
        assert!(validate_window_action(&font, 99, Some(7), true, false, |_| None).is_ok());
        assert!(validate_window_action(&font, 100, Some(7), false, true, |_| None).is_err());
    }

    #[test]
    fn configured_key_tables_and_cursor_color_are_validated_at_dispatch() {
        let call = invocation(
            ViewAction::ActivateKeyTable {
                name: "editor".into(),
                sticky: false,
            },
            None,
        );
        let validate = |depth| {
            validate_window_action(&call, 99, Some(7), false, true, |name| {
                assert_eq!(name, "editor");
                depth
            })
        };
        assert!(validate(None).is_err());
        assert!(validate(Some(31)).is_ok());
        assert!(validate(Some(32)).is_err());
        assert!(validate(Some(33)).is_err());
        for (color, valid) in [
            (None, true),
            (Some("#aBcDeF".into()), true),
            (Some("#123".into()), false),
            (Some("red".into()), false),
        ] {
            let call = invocation(ViewAction::SetCursorColor { color }, None);
            assert_eq!(
                validate_window_action(&call, 99, None, false, true, |_| None).is_ok(),
                valid
            );
        }
    }
}
