use super::Terminal;
use anyhow::Result;

pub(crate) struct ClipboardTerminatorOutcome {
    pub(crate) write: Option<String>,
    pub(crate) error: Option<anyhow::Error>,
}

impl Terminal {
    pub(crate) fn write_clipboard_terminator(
        &mut self,
        command: crate::clipboard::ClipboardCommand,
        byte: u8,
    ) -> ClipboardTerminatorOutcome {
        #[cfg(test)]
        let injected = std::mem::take(&mut self.fail_next_clipboard_begin)
            .then(|| anyhow::anyhow!("injected begin_clipboard failure"));
        #[cfg(not(test))]
        let injected = None;
        let begin_err = injected.or_else(|| self.native.begin_clipboard(command).err());
        self.write(&[byte]);
        match self.native.end_clipboard() {
            Ok(write) => ClipboardTerminatorOutcome {
                write,
                error: begin_err,
            },
            Err(end_err) => ClipboardTerminatorOutcome {
                write: None,
                error: begin_err.or(Some(end_err)),
            },
        }
    }

    pub(crate) fn install_clipboard(
        &mut self,
        backend: std::sync::Arc<dyn crate::ClipboardBackend>,
    ) -> Result<()> {
        self.native.install_clipboard(backend)
    }

    pub(crate) fn clipboard_paste_events(&self) -> bool {
        self.native.clipboard_paste_events()
    }

    pub(crate) fn announce_clipboard(&mut self, contents: &[crate::ClipboardData]) -> Result<()> {
        self.native.announce_clipboard(contents)
    }

    pub(crate) fn remember_paste(&mut self, reply: &[u8], contents: Vec<crate::ClipboardData>) {
        self.native.remember_paste(reply, contents);
    }
}
