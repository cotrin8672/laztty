use super::{Effects, NativeTerminal};
use crate::{
    ClipboardBackend, ClipboardData, ClipboardError, ClipboardFormat,
    clipboard::{ClipboardCommand, password},
};
use anyhow::{Result, ensure};
use libghostty_vt::{Terminal, effect, mode::Mode, paste::Options};
use std::{io, sync::Arc};

pub(super) struct PasteSnapshot {
    password: Vec<u8>,
    contents: Vec<ClipboardData>,
}

impl NativeTerminal {
    pub fn install_clipboard(&mut self, backend: Arc<dyn ClipboardBackend>) -> Result<()> {
        ensure!(
            self.effects().clipboard_backend.is_none(),
            "clipboard backend already installed"
        );
        let mut effects = std::mem::take(self.effects_mut());
        effects.clipboard_backend = Some(backend);
        self.install_callbacks(effects, true, false)
    }

    pub fn begin_clipboard(&mut self, command: ClipboardCommand) -> Result<()> {
        let backend = self.effects().clipboard_backend.is_some();
        let read = backend && !matches!(command, ClipboardCommand::LegacyRead);
        let write = matches!(command, ClipboardCommand::LegacyWrite)
            || (backend && matches!(command, ClipboardCommand::Kitty(_)));
        let mut effects = std::mem::take(self.effects_mut());
        effects.clipboard_command = Some(command);
        // libghostty-rs registers each effect with its handler. Toggle the
        // clipboard effects at the OSC boundary where host policy applies.
        if let Err(error) = self.install_callbacks(effects, read, write) {
            self.restore_idle_clipboard_callbacks();
            return Err(error);
        }
        Ok(())
    }

    pub fn end_clipboard(&mut self) -> Result<Option<String>> {
        let mut effects = std::mem::take(self.effects_mut());
        let text = effects.clipboard_write.take();
        effects.clipboard_command = None;
        let read = effects.clipboard_backend.is_some();
        if let Err(error) = self.install_callbacks(effects, read, false) {
            self.restore_idle_clipboard_callbacks();
            return Err(error);
        }
        Ok(text)
    }

    fn restore_idle_clipboard_callbacks(&mut self) {
        let mut effects = self
            .inner
            .effect_handler_mut::<Effects>()
            .map(std::mem::take)
            .unwrap_or_default();
        effects.clipboard_command = None;
        effects.clipboard_write = None;
        let read = effects.clipboard_backend.is_some();
        let _ = self.install_callbacks(effects, read, false);
    }

    pub fn clipboard_paste_events(&self) -> bool {
        self.effects().clipboard_backend.is_some()
            && self.inner.mode(Mode::PASTE_EVENTS).unwrap_or(false)
    }

    pub fn announce_clipboard(&mut self, contents: &[ClipboardData]) -> Result<()> {
        let mimes: Vec<_> = contents
            .iter()
            .map(|item| effect::ClipboardMime::new(item.mime.as_bytes()))
            .collect();
        self.inner.paste(Options::new(), &mimes, |_, _| {
            Err(io::Error::other(
                "clipboard format announcement has no text reader",
            ))
        })?;
        Ok(())
    }

    pub fn remember_paste(&mut self, reply: &[u8], contents: Vec<ClipboardData>) {
        self.effects_mut().paste = reply
            .strip_prefix(b"\x1b]5522;")
            .and_then(|reply| reply.split(|&byte| byte == 0x1b).next())
            .and_then(password)
            .map(|password| PasteSnapshot {
                password: password.to_vec(),
                contents,
            });
    }
}

impl effect::OnClipboardWrite for Effects {
    fn on_clipboard_write<'t>(
        &mut self,
        _: &'t Terminal<'_>,
        write: effect::ClipboardWrite<'t>,
    ) -> effect::Replied {
        use effect::ClipboardWriteError as Error;
        let result = if write.location() != effect::ClipboardLocation::Standard {
            Err(Error::Unsupported)
        } else {
            match self.clipboard_command {
                Some(ClipboardCommand::LegacyWrite) => self.legacy_write(&write),
                Some(ClipboardCommand::Kitty(_)) => self.kitty_write(&write),
                _ => Err(Error::Unsupported),
            }
        };
        // A reply can call the PTY write effect. All handler accesses above
        // are finished, and the reply and its buffers live on this stack.
        write.reply(result).finish()
    }
}

impl Effects {
    fn legacy_write(
        &mut self,
        write: &effect::ClipboardWrite<'_>,
    ) -> Result<(), effect::ClipboardWriteError> {
        use effect::ClipboardWriteError as Error;
        let mut items = write.contents();
        let text = match items.len() {
            0 => "",
            1 => {
                let item = items.next().ok_or(Error::InvalidData)?;
                if item.data.is_empty() {
                    return Err(Error::InvalidData);
                }
                let text = std::str::from_utf8(item.data).map_err(|_| Error::InvalidData)?;
                if text.contains('\0') {
                    return Err(Error::InvalidData);
                }
                text
            }
            _ => return Err(Error::InvalidData),
        };
        if let Some(backend) = &self.clipboard_backend
            && backend.handles_osc52_writes()
        {
            let content = ClipboardFormat {
                mime: "text/plain",
                bytes: text.as_bytes(),
            };
            backend
                .write(if text.is_empty() {
                    &[]
                } else {
                    std::slice::from_ref(&content)
                })
                .map_err(write_error)?;
        } else {
            self.clipboard_write = Some(text.to_owned());
        }
        Ok(())
    }

    fn kitty_write(
        &self,
        write: &effect::ClipboardWrite<'_>,
    ) -> Result<(), effect::ClipboardWriteError> {
        use effect::ClipboardWriteError as Error;
        let backend = self.clipboard_backend.as_ref().ok_or(Error::Unsupported)?;
        let contents = write
            .contents()
            .map(|item| {
                let mime = std::str::from_utf8(item.mime).map_err(|_| Error::InvalidData)?;
                Ok(ClipboardFormat {
                    mime,
                    bytes: item.data,
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        backend.write(&contents).map_err(write_error)
    }
}

fn write_error(error: ClipboardError) -> effect::ClipboardWriteError {
    use effect::ClipboardWriteError as Error;
    match error {
        ClipboardError::Unsupported => Error::Unsupported,
        ClipboardError::Busy => Error::Busy,
        ClipboardError::InvalidData => Error::InvalidData,
        ClipboardError::Io => Error::IoError,
    }
}

impl effect::OnClipboardRead for Effects {
    fn on_clipboard_read<'t>(
        &mut self,
        _: &'t Terminal<'_>,
        read: effect::ClipboardRead<'t>,
    ) -> effect::Replied {
        use effect::ClipboardReadError as Error;
        let Some(ClipboardCommand::Kitty(password)) = self.clipboard_command.as_ref() else {
            return read.reply(Err(Error::Denied)).finish();
        };
        let Some(backend) = &self.clipboard_backend else {
            return read.reply(Err(Error::Unsupported)).finish();
        };
        if read.location() != effect::ClipboardLocation::Standard {
            return read.reply(Err(Error::Unsupported)).finish();
        }
        let requested = read.mimes();
        if read.list() && requested.len() == 0 {
            let available: Vec<_> = backend
                .formats()
                .into_iter()
                .map(|mime| effect::ClipboardMime::new(mime.as_bytes()))
                .collect();
            return read
                .reply(Ok(&[]))
                .with_available_mimes(&available)
                .finish();
        }
        if !read.granted()
            || !self
                .paste
                .as_ref()
                .is_some_and(|paste| password.as_deref() == Some(paste.password.as_slice()))
        {
            return read.reply(Err(Error::Denied)).finish();
        }

        let snapshot;
        let paste = if requested.len() != 0 {
            // Reading a granted snapshot consumes it before a reply can reenter
            // the PTY callback. The owned copy lives until the reply returns.
            snapshot = self.paste.take();
            snapshot.as_ref()
        } else {
            self.paste.as_ref()
        };
        let Some(paste) = paste else {
            return read.reply(Err(Error::Denied)).finish();
        };
        let available: Vec<_> = if read.list() {
            paste
                .contents
                .iter()
                .map(|item| effect::ClipboardMime::new(item.mime.as_bytes()))
                .collect()
        } else {
            Vec::new()
        };
        let contents: Vec<_> = requested
            .filter_map(|mime| {
                let item = paste
                    .contents
                    .iter()
                    .find(|item| item.mime.as_bytes() == mime)?;
                Some(effect::ClipboardReplyContent::new(mime, &item.bytes))
            })
            .collect();
        read.reply(Ok(&contents))
            .with_available_mimes(&available)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native::FailInstallCallbacks;

    struct DummyBackend;

    impl ClipboardBackend for DummyBackend {
        fn supports_kitty(&self) -> bool {
            true
        }

        fn handles_osc52_writes(&self) -> bool {
            false
        }

        fn formats(&self) -> Vec<&'static str> {
            vec!["text/plain"]
        }

        fn write(&self, _: &[ClipboardFormat<'_>]) -> Result<(), ClipboardError> {
            Err(ClipboardError::Unsupported)
        }
    }

    #[test]
    fn kitty_backend_can_leave_osc52_copy_and_clear_to_the_window() {
        let mut terminal = NativeTerminal::new(20, 4).unwrap();
        terminal.install_clipboard(Arc::new(DummyBackend)).unwrap();
        for (payload, expected) in [("aGk=", "hi"), ("", "")] {
            terminal.write(format!("\x1b]52;c;{payload}").as_bytes());
            terminal
                .begin_clipboard(ClipboardCommand::LegacyWrite)
                .unwrap();
            terminal.write(b"\x07");
            assert_eq!(terminal.end_clipboard().unwrap().as_deref(), Some(expected));
        }
    }

    #[test]
    fn begin_clipboard_failure_after_register_rolls_back_command_and_preserves_backend() {
        let mut terminal = NativeTerminal::new(20, 4).unwrap();
        terminal.install_clipboard(Arc::new(DummyBackend)).unwrap();

        terminal.fail_next_install_callbacks = Some(FailInstallCallbacks::AfterRegister);
        assert!(
            terminal
                .begin_clipboard(ClipboardCommand::LegacyWrite)
                .is_err()
        );
        assert!(terminal.effects().clipboard_command.is_none());
        assert!(terminal.effects().clipboard_backend.is_some());

        // Subsequent clipboard operations still work normally.
        terminal
            .begin_clipboard(ClipboardCommand::LegacyWrite)
            .unwrap();
        assert_eq!(terminal.end_clipboard().unwrap(), None);
    }

    #[test]
    fn begin_clipboard_failure_before_register_restores_idle_handler() {
        let mut terminal = NativeTerminal::new(20, 4).unwrap();
        terminal.fail_next_install_callbacks = Some(FailInstallCallbacks::BeforeRegister);
        assert!(
            terminal
                .begin_clipboard(ClipboardCommand::LegacyRead)
                .is_err()
        );
        assert!(terminal.effects().clipboard_command.is_none());
        assert_eq!(terminal.end_clipboard().unwrap(), None);
    }

    #[test]
    fn end_clipboard_failure_restores_idle_state_without_leaking_command() {
        let mut terminal = NativeTerminal::new(20, 4).unwrap();
        terminal
            .begin_clipboard(ClipboardCommand::LegacyWrite)
            .unwrap();
        terminal.fail_next_install_callbacks = Some(FailInstallCallbacks::AfterRegister);
        assert!(terminal.end_clipboard().is_err());
        assert!(terminal.effects().clipboard_command.is_none());
        assert!(terminal.effects().clipboard_write.is_none());
    }
}
