use super::history::{ExitKey, Mode, Transition};
use crate::{
    palette::CommandPalette,
    session_wire::{Command, HistoryAction},
};

#[derive(Default)]
enum ActiveModal {
    #[default]
    None,
    Palette(CommandPalette),
    History {
        pane: u64,
        mode: Mode,
    },
}

#[derive(Default)]
pub(super) struct ModalState {
    active: ActiveModal,
    history_exit: ExitKey,
}

impl ModalState {
    pub(super) fn is_active(&self) -> bool {
        !matches!(self.active, ActiveModal::None)
    }

    pub(super) fn has_palette(&self) -> bool {
        matches!(self.active, ActiveModal::Palette(_))
    }

    pub(super) fn palette(&self) -> Option<&CommandPalette> {
        match &self.active {
            ActiveModal::Palette(palette) => Some(palette),
            _ => None,
        }
    }

    pub(super) fn palette_mut(&mut self) -> Option<&mut CommandPalette> {
        match &mut self.active {
            ActiveModal::Palette(palette) => Some(palette),
            _ => None,
        }
    }

    pub(super) fn open_palette(&mut self, palette: CommandPalette) {
        self.active = ActiveModal::Palette(palette);
    }

    pub(super) fn close_palette(&mut self) {
        if matches!(self.active, ActiveModal::Palette(_)) {
            self.active = ActiveModal::None;
        }
    }

    pub(super) fn history_active(&self) -> bool {
        matches!(self.active, ActiveModal::History { .. })
    }

    pub(super) fn history(&self) -> Option<(u64, Mode)> {
        match self.active {
            ActiveModal::History { pane, mode } => Some((pane, mode)),
            _ => None,
        }
    }

    pub(super) fn copying(&self) -> bool {
        matches!(
            self.active,
            ActiveModal::History {
                mode: Mode::Copy { .. },
                ..
            }
        )
    }

    pub(super) fn set_history(&mut self, pane: u64, mode: Option<Mode>) {
        self.active = match mode {
            Some(mode) => ActiveModal::History { pane, mode },
            None => ActiveModal::None,
        };
    }

    pub(super) fn displace(&mut self, transition: Transition) -> Option<Command> {
        match std::mem::replace(&mut self.active, ActiveModal::None) {
            ActiveModal::Palette(palette) => {
                if matches!(transition, Transition::PaneSwitch) {
                    self.active = ActiveModal::Palette(palette);
                }
                None
            }
            ActiveModal::History { pane, .. } => Some(Command::History {
                pane,
                action: HistoryAction::Close,
            }),
            ActiveModal::None => None,
        }
    }

    pub(super) fn consume_exit(&mut self, vk: u16, repeated: bool) -> bool {
        self.history_exit.consumes(vk, repeated)
    }

    pub(super) fn hold_exit(&mut self, vk: u16) {
        self.history_exit = ExitKey::sticky(vk);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn palette() -> CommandPalette {
        CommandPalette::new(&Default::default())
    }

    #[test]
    fn only_one_modal_is_active_and_overlay_displaces_history_or_palette() {
        let mut modal = ModalState::default();
        assert!(!modal.is_active());
        assert!(modal.displace(Transition::PaneSwitch).is_none());
        assert!(modal.displace(Transition::OpenOverlay).is_none());

        modal.open_palette(palette());
        assert!(modal.is_active());
        assert!(modal.has_palette());
        assert!(!modal.history_active());
        assert!(modal.displace(Transition::PaneSwitch).is_none());
        assert!(modal.has_palette(), "pane switch keeps the palette");
        assert!(modal.displace(Transition::OpenOverlay).is_none());
        assert!(!modal.is_active());
        assert!(!modal.has_palette());

        modal.set_history(7, Some(Mode::Search));
        assert!(modal.is_active());
        assert!(modal.history_active());
        assert!(!modal.has_palette());
        for (mode, transition) in [
            (Mode::Search, Transition::PaneSwitch),
            (Mode::Copy { jump: true }, Transition::OpenOverlay),
        ] {
            modal.set_history(7, Some(mode));
            let command = modal.displace(transition).unwrap();
            assert!(!command.needs_layout());
            assert!(matches!(
                command,
                Command::History {
                    pane: 7,
                    action: HistoryAction::Close
                }
            ));
            assert!(!modal.is_active(), "history closes at its original pane");
            assert!(!modal.history_active());
        }
    }

    #[test]
    fn closing_palette_does_not_clear_history_and_actions_finish_history_at_its_pane() {
        let mut modal = ModalState::default();
        modal.set_history(3, Some(Mode::Copy { jump: false }));
        modal.close_palette();
        assert_eq!(modal.history().map(|(pane, _)| pane), Some(3));
        assert!(modal.copying());

        modal.set_history(3, Some(Mode::Search));
        assert!(!modal.copying());
        assert!(matches!(modal.history(), Some((3, Mode::Search))));
        modal.set_history(3, None);
        assert!(!modal.history_active());
    }

    #[test]
    fn exit_key_stays_sticky_across_modal_transitions_until_a_new_press() {
        let q = u16::from(b'Q');
        let mut modal = ModalState::default();
        modal.hold_exit(q);
        modal.set_history(5, Some(Mode::Search));
        modal.set_history(5, None);
        modal.open_palette(palette());
        modal.close_palette();
        assert!(modal.consume_exit(q, true));
        assert!(!modal.consume_exit(0x25, true));
        assert!(modal.consume_exit(q, true));
        assert!(!modal.consume_exit(q, false));
        assert!(!modal.consume_exit(q, true));
    }
}
