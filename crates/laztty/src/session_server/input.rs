use super::{SessionMux, view::View};
use crate::{
    session_wire::{Input, Physical},
    terminal_input::append_text,
};
use anyhow::{Context, Result, ensure};
use laztty_core::{
    Key, KeyAction, KeyDispatch, KeyModifiers, Modifiers, MouseButton, MouseEvent, MousePixels,
    PhysicalKeyEvent, TerminalSession,
};
use laztty_session::{PaneId, TerminalSlot};
use std::collections::BTreeMap;

#[derive(Default)]
pub(super) struct InputState {
    // Window focus follows the selected slot, even while it has no PTY.
    focused: Option<PaneId>,
    keys: Vec<HeldKey>,
    buttons: Vec<HeldButton>,
}

struct HeldKey {
    pane: PaneId,
    event: Physical,
    report_release: bool,
}

impl HeldKey {
    fn release(&self, mux: &SessionMux, modifiers: KeyModifiers) -> Result<()> {
        if self.report_release
            && let Some(terminal) = mux.terminal(self.pane)
        {
            terminal.physical_key(PhysicalKeyEvent {
                action: KeyAction::Release,
                modifiers,
                consumed_modifiers: KeyModifiers::default(),
                composing: false,
                ..self.event.event()
            })?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
struct HeldButton {
    pane: PaneId,
    button: MouseButton,
    col: u16,
    row: u16,
    mods: Modifiers,
    pixels: MousePixels,
}

impl HeldButton {
    fn release(self, mux: &SessionMux) {
        if let Some(terminal) = mux.terminal(self.pane) {
            let _ = terminal.mouse_at(
                MouseEvent::Release(self.button),
                self.col,
                self.row,
                self.mods,
                self.pixels,
            );
        }
    }
}

impl InputState {
    pub fn focused_on(&self, pane: PaneId) -> bool {
        self.focused == Some(pane)
    }

    pub fn prune(&mut self, mux: &SessionMux) {
        self.keys.retain(|held| mux.terminal(held.pane).is_some());
        self.buttons
            .retain(|held| mux.terminal(held.pane).is_some());
    }

    pub fn release_buttons(&mut self, mux: &SessionMux) {
        for held in self.buttons.drain(..) {
            held.release(mux);
        }
    }

    pub fn release(self, mux: &SessionMux, remaining: &BTreeMap<u64, View>) {
        for held in self.keys {
            if !remaining.values().any(|view| view.input.holds(&held)) {
                let modifiers = KeyModifiers {
                    caps_lock: held.event.modifiers.caps_lock,
                    num_lock: held.event.modifiers.num_lock,
                    ..Default::default()
                };
                let _ = held.release(mux, modifiers);
            }
        }
        for held in self.buttons {
            held.release(mux);
        }
        if let Some(pane) = self.focused
            && !remaining
                .values()
                .any(|view| view.input.focused == Some(pane))
            && let Some(terminal) = mux.terminal(pane)
        {
            let _ = terminal.focus(false);
        }
    }

    /// Selecting another pane or changing the layout releases every held
    /// button before the client sees the new snapshot. A release or drag
    /// motion for that gesture may still arrive; it must not reach any pane.
    fn delivers(&self, pane: PaneId, event: MouseEvent) -> bool {
        match event {
            MouseEvent::Release(button) | MouseEvent::Move(Some(button)) => self
                .buttons
                .iter()
                .any(|held| held.pane == pane && held.button == button),
            _ => true,
        }
    }

    fn key_index(&self, key: u32) -> Option<usize> {
        self.keys.iter().position(|held| held.event.key == key)
    }

    fn holds(&self, held: &HeldKey) -> bool {
        held.report_release
            && self.keys.iter().any(|key| {
                key.pane == held.pane && key.event.key == held.event.key && key.report_release
            })
    }
}

pub(super) fn handle(
    mux: &SessionMux,
    views: &mut BTreeMap<u64, View>,
    id: u64,
    pane: PaneId,
    input: Input,
    cell_px: (u32, u32),
) -> Result<bool> {
    match input {
        Input::Physical {
            event,
            legacy,
            mods,
        } => physical(mux, views, id, pane, event, legacy, mods),
        Input::Focus(focused) => {
            if focused {
                ensure!(views[&id].location.pane == pane, "pane is not selected");
                set_focus(mux, views, id, pane)?;
            } else if views[&id].input.focused == Some(pane) || views[&id].location.pane == pane {
                let input =
                    std::mem::take(&mut views.get_mut(&id).context("attachment has ended")?.input);
                input.release(mux, views);
            }
            Ok(true)
        }
        Input::Mouse {
            event,
            col,
            row,
            mods,
            pixels,
        } => {
            if !views[&id].input.delivers(pane, event) {
                return Ok(false);
            }
            let rect = mux
                .visible_rect_in(views[&id].location.tab, pane)
                .context("pane is not visible")?;
            ensure!(
                col < rect.w && row < rect.h,
                "pointer lies outside the pane"
            );
            let pixels = server_pixels(col, row, pixels, cell_px)?;
            let Some(terminal) = input_terminal(mux, pane)? else {
                return Ok(false);
            };
            let ((), followed) = terminal.follow_attachment_after_input(id, || {
                terminal.mouse_at(event, col, row, mods, pixels)
            })?;
            let state = &mut views.get_mut(&id).context("attachment has ended")?.input;
            match event {
                MouseEvent::Press(button) => {
                    state.buttons.retain(|held| held.button != button);
                    state.buttons.push(HeldButton {
                        pane,
                        button,
                        col,
                        row,
                        mods,
                        pixels,
                    });
                }
                MouseEvent::Release(button) => state.buttons.retain(|held| held.button != button),
                _ => (),
            }
            Ok(followed)
        }
        input => match input_terminal(mux, pane)? {
            Some(terminal) => basic(terminal, id, input),
            None => Ok(false),
        },
    }
}

fn input_terminal(mux: &SessionMux, pane: PaneId) -> Result<Option<&TerminalSession>> {
    Ok(mux.session(pane).context("pane has ended")?.terminal())
}

fn server_pixels(
    col: u16,
    row: u16,
    pixels: MousePixels,
    cell_px: (u32, u32),
) -> Result<MousePixels> {
    ensure!(
        pixels.cell_width > 0 && pixels.cell_height > 0,
        "invalid pointer cell size"
    );
    let within_cell = |pixel, source, target| {
        (u64::from(pixel % source) * u64::from(target) / u64::from(source)) as u32
    };
    Ok(MousePixels {
        x: u32::from(col) * cell_px.0 + within_cell(pixels.x, pixels.cell_width, cell_px.0),
        y: u32::from(row) * cell_px.1 + within_cell(pixels.y, pixels.cell_height, cell_px.1),
        cell_width: cell_px.0,
        cell_height: cell_px.1,
    })
}

fn basic(terminal: &TerminalSession, attachment: u64, input: Input) -> Result<bool> {
    match input {
        Input::ScrollByPrompt(prompts) => {
            Ok(terminal.scroll_attachment_by_prompt(attachment, prompts))
        }
        Input::Scroll(lines) => Ok(terminal.scroll_attachment_by_lines(attachment, lines)),
        input => terminal
            .follow_attachment_after_input(attachment, || write_basic(terminal, input))
            .map(|((), followed)| followed),
    }
}

pub(super) fn write_basic(terminal: &TerminalSession, input: Input) -> Result<()> {
    match input {
        Input::Key(key, mods) => {
            terminal.clear_selection();
            terminal.key(key, mods)?;
        }
        Input::Paste(text) => {
            terminal.clear_selection();
            terminal.paste(&text)?;
        }
        Input::Text(text) => {
            terminal.clear_selection();
            terminal.text(&text)?;
        }
        Input::CommitCharacters(text) => {
            terminal.clear_selection();
            terminal.commit_characters(&text)?;
        }
        Input::ImeCommit(text) => {
            terminal.clear_selection();
            terminal.ime_commit(&text)?;
        }
        Input::Physical { .. }
        | Input::Mouse { .. }
        | Input::Focus(_)
        | Input::ScrollByPrompt(_)
        | Input::Scroll(_) => unreachable!(),
    }
    Ok(())
}

fn physical(
    mux: &SessionMux,
    views: &mut BTreeMap<u64, View>,
    id: u64,
    pane: PaneId,
    mut event: Physical,
    legacy: Option<Key>,
    mods: Modifiers,
) -> Result<bool> {
    let index = views[&id].input.key_index(event.key);
    // A fresh press supersedes the old owner even if the new slot is dormant.
    if event.action != KeyAction::Repeat
        && let Some(index) = index
    {
        let held = views
            .get_mut(&id)
            .context("attachment has ended")?
            .input
            .keys
            .swap_remove(index);
        if (event.action == KeyAction::Release || held.pane != pane)
            && !views.values().any(|view| view.input.holds(&held))
        {
            held.release(mux, event.modifiers)?;
        }
    }
    if event.action == KeyAction::Release {
        return Ok(false);
    }
    let pane = if event.action == KeyAction::Repeat {
        // A press routed to a dormant selection has no owner. The client
        // may still address repeats to the last terminal it displayed.
        let Some(index) = index else {
            return Ok(false);
        };
        let held = &views[&id].input.keys[index];
        event.unshifted = held.event.unshifted;
        held.pane
    } else {
        pane
    };
    let Some(terminal) = input_terminal(mux, pane)? else {
        return Ok(false);
    };
    let (dispatch, followed) = terminal.follow_attachment_after_input(id, || {
        let dispatch = terminal.physical_key(event.event())?;
        if matches!(dispatch, KeyDispatch::Legacy) {
            if event.legacy_interrupt {
                terminal.clear_selection();
                terminal.write(&[3])?;
            } else {
                legacy_input(terminal, legacy, mods, event.text.as_deref())?;
            }
        }
        Ok(dispatch)
    })?;
    let report_release = match dispatch {
        KeyDispatch::Legacy => false,
        KeyDispatch::Handled { report_release } => {
            if !event.composing && (event.text.is_some() || legacy.is_some()) {
                terminal.clear_selection();
            }
            report_release
        }
    };
    if event.action == KeyAction::Press {
        // Remember legacy presses too. A press may follow the view's selection
        // to a pane the window has not presented yet, and its repeats must
        // reach the same pane.
        let state = &mut views.get_mut(&id).context("attachment has ended")?.input;
        state.keys.push(HeldKey {
            pane,
            event,
            report_release,
        });
    }
    Ok(followed)
}

fn legacy_input(
    terminal: &TerminalSession,
    key: Option<Key>,
    mods: Modifiers,
    text: Option<&str>,
) -> Result<()> {
    if let Some(key) = key {
        terminal.clear_selection();
        terminal.key(key, mods)?;
    } else if let Some(text) = text {
        terminal.clear_selection();
        if mods.alt && !mods.ctrl {
            let mut output = String::new();
            append_text(&mut output, text, 1, true);
            terminal.text(&output)?;
        } else {
            terminal.text(text)?;
        }
    }
    Ok(())
}

fn set_focus(
    mux: &SessionMux,
    views: &mut BTreeMap<u64, View>,
    id: u64,
    next: PaneId,
) -> Result<()> {
    let previous = views[&id].input.focused;
    if previous == Some(next) {
        return Ok(());
    }
    let another_focused = |pane| {
        views
            .iter()
            .any(|(&other, view)| other != id && view.input.focused == Some(pane))
    };
    if let Some(pane) = previous
        && !another_focused(pane)
        && let Some(terminal) = mux.terminal(pane)
    {
        let _ = terminal.focus(false);
    }
    if !another_focused(next)
        && let Some(terminal) = input_terminal(mux, next)?
    {
        terminal.focus(true)?;
    }
    views
        .get_mut(&id)
        .context("attachment has ended")?
        .input
        .focused = Some(next);
    Ok(())
}

pub(super) fn align_focus(mux: &SessionMux, views: &mut BTreeMap<u64, View>, id: u64) {
    let view = &views[&id];
    let pane = view.location.pane;
    if view.input.focused.is_some() {
        let _ = set_focus(mux, views, id, pane);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn late_button_reports_reach_only_the_pane_still_holding_that_button() {
        let held = |pane, button| HeldButton {
            pane,
            button,
            col: 0,
            row: 0,
            mods: Modifiers::default(),
            pixels: MousePixels {
                x: 0,
                y: 0,
                cell_width: 9,
                cell_height: 18,
            },
        };
        // A pane switch released the drag in pane 1. A newer press holds pane 2.
        let state = InputState {
            buttons: vec![held(2, MouseButton::Left)],
            ..InputState::default()
        };
        for (pane, event, delivered) in [
            (1, MouseEvent::Release(MouseButton::Left), false),
            (1, MouseEvent::Move(Some(MouseButton::Left)), false),
            (2, MouseEvent::Release(MouseButton::Right), false),
            (2, MouseEvent::Move(Some(MouseButton::Left)), true),
            (2, MouseEvent::Release(MouseButton::Left), true),
            (1, MouseEvent::Press(MouseButton::Left), true),
            (1, MouseEvent::Move(None), true),
        ] {
            assert_eq!(state.delivers(pane, event), delivered);
        }
    }
}
