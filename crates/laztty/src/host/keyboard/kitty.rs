use super::{Host, Result};
use crate::keyboard::{HeldKey, KeyPress, is_modifier, key_modifiers};
use laztty_core::{KeyAction, KeyDispatch, KeyModifiers};

impl Host {
    pub(super) fn dispatch_kitty_key(
        &mut self,
        press: &KeyPress,
        remapped_interrupt: bool,
    ) -> Result<bool> {
        let active = self.session.active_id();
        let held = self.keyboard.held(press);
        if press.repeat() && held.is_none() {
            // A key held across a focus or mode change may have been used by
            // a shortcut, a modal UI, or the legacy input path.
            return Ok(!self.session.kitty_keyboard_flags().is_empty());
        }
        let mut key = press.physical(remapped_interrupt);
        let pane = held.map_or(active, |held| held.retarget(&mut key));
        let Some(session) = self.session.session(pane) else {
            return Ok(true);
        };
        let KeyDispatch::Handled { report_release } = session.physical_key(key)? else {
            return Ok(pane != active);
        };
        for _ in 1..press.repeats {
            key.action = KeyAction::Repeat;
            session.physical_key(key)?;
        }
        self.keyboard.remember(press, pane, key, report_release);
        if !key.composing && !is_modifier(key.key) {
            if pane == active {
                self.clear_selection();
            } else {
                session.clear_selection();
            }
        }
        Ok(true)
    }

    pub(in crate::host) fn release_kitty_keys(&mut self) -> Result<()> {
        let locks = key_modifiers();
        let modifiers = KeyModifiers {
            caps_lock: locks.caps_lock,
            num_lock: locks.num_lock,
            ..Default::default()
        };
        for held in self.keyboard.release_all() {
            self.send_kitty_release(&held, modifiers)?;
        }
        Ok(())
    }

    pub(super) fn send_kitty_release(&self, held: &HeldKey, modifiers: KeyModifiers) -> Result<()> {
        if let Some(session) = self.session.session(held.pane) {
            session.physical_key(held.release(modifiers))?;
        }
        Ok(())
    }
}
