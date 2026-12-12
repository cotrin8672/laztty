use crate::{
    ClipboardData, Key, KeyAction, KeyDispatch, KittyKeyboardFlags, Modifiers, MouseEvent,
    MousePixels, PhysicalKeyEvent, Screen, Scroll, Shared, TerminalSession, ghostty, input,
};
use anyhow::{Result, anyhow};
use std::sync::atomic::Ordering;
use std::sync::mpsc;

impl TerminalSession {
    pub fn write(&self, bytes: &[u8]) -> Result<()> {
        let bytes = bytes.to_vec();
        self.screen_input(true, move |_| Ok(bytes))
    }

    fn screen_input(
        &self,
        follow: bool,
        encode: impl FnOnce(&mut Screen) -> Result<Vec<u8>> + Send + 'static,
    ) -> Result<()> {
        let writer = self.writer.clone();
        let shared = self.shared.clone();
        self.worker
            .try_update(true, move |screen| match encode(screen) {
                Ok(bytes) => Self::dispatch_input(screen, &shared, &writer, bytes, follow),
                Err(error) => (Err(error), false),
            })?
    }

    fn dispatch_input(
        screen: &mut Screen,
        shared: &Shared,
        writer: &mpsc::Sender<Vec<u8>>,
        bytes: Vec<u8>,
        follow: bool,
    ) -> (Result<()>, bool) {
        if bytes.is_empty() {
            return (Ok(()), false);
        }
        let changed = follow && screen.set_scroll(Scroll::Bottom);
        if follow {
            shared.input_revision.fetch_add(1, Ordering::Release);
        }
        let result = writer
            .send(bytes)
            .map_err(|_| anyhow!("terminal input closed"));
        (result, changed)
    }

    fn encode_input(
        &self,
        encode: impl FnOnce(&mut ghostty::Terminal) -> Result<Vec<u8>> + Send + 'static,
    ) -> Result<()> {
        self.screen_input(true, move |screen| encode(&mut screen.ghostty))
    }

    pub fn focus(&self, focused: bool) -> Result<()> {
        // Focus replies leave the user's scrollback position in place.
        self.screen_input(false, move |screen| {
            screen.ghostty.native().focus_bytes(focused)
        })
    }

    pub fn key(&self, key: Key, mods: Modifiers) -> Result<()> {
        self.encode_input(move |terminal| terminal.key_bytes(key, mods))
    }

    /// Keyboard flags for this pane's currently active screen.
    pub fn kitty_keyboard_flags(&self) -> KittyKeyboardFlags {
        self.worker
            .query(|screen| screen.ghostty.native().kitty_keyboard_flags())
    }

    /// Send a physical event using the negotiated keyboard protocol. Pair a
    /// release with its press by calling this on the press's terminal session.
    pub fn physical_key(&self, event: PhysicalKeyEvent<'_>) -> Result<KeyDispatch> {
        let PhysicalKeyEvent {
            key,
            action,
            modifiers,
            consumed_modifiers,
            unshifted,
            text,
            composing,
        } = event;
        let text = text.map(str::to_owned);
        let writer = self.writer.clone();
        let shared = self.shared.clone();
        self.worker.try_update(true, move |screen| {
            let event = PhysicalKeyEvent {
                key,
                action,
                modifiers,
                consumed_modifiers,
                unshifted,
                text: text.as_deref(),
                composing,
            };
            match screen.ghostty.physical_key_bytes(event) {
                Ok(Some((bytes, report_release))) => {
                    // A release should leave the viewport in place.
                    let (result, changed) = Self::dispatch_input(
                        screen,
                        &shared,
                        &writer,
                        bytes,
                        action != KeyAction::Release,
                    );
                    (
                        result.map(|()| KeyDispatch::Handled { report_release }),
                        changed,
                    )
                }
                Ok(None) => (Ok(KeyDispatch::Legacy), false),
                Err(error) => (Err(error), false),
            }
        })?
    }

    /// Send committed IME text, which has no physical key identity.
    pub fn ime_commit(&self, text: &str) -> Result<()> {
        let text = text.to_owned();
        self.encode_input(move |terminal| Ok(terminal.ime_commit_bytes(&text)))
    }

    /// Batch standalone character messages, retaining one text event per
    /// character when the application requests Kitty associated text.
    pub fn commit_characters(&self, text: &str) -> Result<()> {
        let text = text.to_owned();
        self.encode_input(move |terminal| {
            let flags = terminal.native().kitty_keyboard_flags();
            if !flags.report_all_keys() || !flags.report_associated_text() {
                return Ok(terminal.text_bytes(&text));
            }
            let mut bytes = Vec::new();
            for character in text.chars() {
                let mut utf8 = [0; 4];
                let text = character.encode_utf8(&mut utf8);
                bytes.extend(input::associated_text_bytes(text));
            }
            Ok(bytes)
        })
    }

    pub fn text(&self, text: &str) -> Result<()> {
        let text = text.to_owned();
        self.encode_input(move |terminal| Ok(terminal.text_bytes(&text)))
    }

    pub fn paste(&self, text: &str) -> Result<()> {
        let text = text.to_owned();
        self.encode_input(move |terminal| Ok(terminal.paste_bytes(&text)))
    }

    pub fn clipboard_paste_events(&self) -> bool {
        self.worker
            .query(|screen| screen.ghostty.clipboard_paste_events())
    }

    /// Paste formats captured from the system clipboard in response to a user action.
    pub fn paste_clipboard(&self, contents: Vec<ClipboardData>) -> Result<()> {
        self.screen_input(true, move |screen| {
            if screen.ghostty.clipboard_paste_events() {
                screen.collect_native_events();
                let first = screen.pty_replies.len();
                screen.ghostty.announce_clipboard(&contents)?;
                screen.collect_native_events();
                let bytes = screen.pty_replies.split_off(first).concat();
                screen.ghostty.remember_paste(&bytes, contents);
                Ok(bytes)
            } else {
                Ok(contents
                    .iter()
                    .find(|entry| entry.mime == "text/plain")
                    .and_then(|entry| std::str::from_utf8(&entry.bytes).ok())
                    .map_or_else(Vec::new, |text| screen.ghostty.paste_bytes(text)))
            }
        })
    }

    /// Send a pointer event in cell coordinates. If the application requests
    /// pixels, use the center of the cell when its physical size is known.
    pub fn mouse(&self, event: MouseEvent, col: u16, row: u16, mods: Modifiers) -> Result<()> {
        self.encode_input(move |terminal| terminal.mouse_bytes(event, col, row, mods, None))
    }

    /// Send a pointer event with the exact physical position in the pane.
    pub fn mouse_at(
        &self,
        event: MouseEvent,
        col: u16,
        row: u16,
        mods: Modifiers,
        pixels: MousePixels,
    ) -> Result<()> {
        self.encode_input(move |terminal| terminal.mouse_bytes(event, col, row, mods, Some(pixels)))
    }
}
