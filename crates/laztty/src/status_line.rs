use laztty_terminal_api::{Rgb, TerminalProgress};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StatusLineOptions {
    pub background: Rgb,
    pub surface: Rgb,
    pub accent: Rgb,
}

impl Default for StatusLineOptions {
    fn default() -> Self {
        Self {
            background: Rgb {
                r: 24,
                g: 24,
                b: 37,
            },
            surface: Rgb {
                r: 49,
                g: 50,
                b: 68,
            },
            accent: Rgb {
                r: 137,
                g: 180,
                b: 250,
            },
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct TabLabel {
    pub index: usize,
    pub active: bool,
    pub directory: String,
    pub program: String,
    pub program_status: Option<String>,
    pub progress: Option<TerminalProgress>,
    pub ssh_host: Option<String>,
    pub id: Option<u64>,
    pub title: Option<String>,
}

#[derive(Default)]
pub struct WindowTitle {
    pane_title: String,
    program_status: Option<String>,
    ssh_host: Option<String>,
}

impl WindowTitle {
    pub fn update(
        &mut self,
        pane_title: &str,
        program_status: Option<&str>,
        ssh_host: Option<&str>,
    ) -> Option<String> {
        if self.pane_title == pane_title
            && self.program_status.as_deref() == program_status
            && self.ssh_host.as_deref() == ssh_host
        {
            return None;
        }
        pane_title.clone_into(&mut self.pane_title);
        self.program_status = program_status.map(str::to_owned);
        self.ssh_host = ssh_host.map(str::to_owned);
        let parts = [
            program_status,
            ssh_host,
            (!pane_title.is_empty()).then_some(pane_title),
            Some("laztty"),
        ];
        Some(parts.into_iter().flatten().collect::<Vec<_>>().join(" — "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_title_reacts_to_pane_status_without_a_title_change() {
        let mut title = WindowTitle::default();
        assert_eq!(
            title.update("shell", None, None).as_deref(),
            Some("shell — laztty")
        );
        assert_eq!(
            title.update("shell", Some("Working 42%"), None).as_deref(),
            Some("Working 42% — shell — laztty"),
        );
        assert_eq!(title.update("shell", Some("Working 42%"), None), None);
        assert_eq!(
            title.update("shell", Some("Blocked"), None).as_deref(),
            Some("Blocked — shell — laztty"),
        );
        assert_eq!(
            title.update("shell", None, None).as_deref(),
            Some("shell — laztty")
        );
        assert_eq!(
            title
                .update("shell", Some("Blocked"), Some("lab"))
                .as_deref(),
            Some("Blocked — lab — shell — laztty"),
        );
        assert_eq!(title.update("", None, None).as_deref(), Some("laztty"));
    }
}
