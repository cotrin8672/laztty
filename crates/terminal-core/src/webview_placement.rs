use crate::TerminalSession;
pub use laztty_display::{InlineTicket, WebviewPlacement};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RelativeTo {
    pub parent: InlineTicket,
    pub row: i16,
    pub col: i16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AnchorKind {
    Active { col: u16, row: u16 },
    Viewport { col: u16, row: u16 },
    Relative(RelativeTo),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SurfaceLayout {
    pub zindex: i32,
    pub offset: (u16, u16),
}

#[derive(Clone, Copy)]
pub(crate) struct Extent {
    pub cols: u16,
    pub rows: u16,
}

impl Extent {
    pub(crate) fn new(cols: u16, rows: u16) -> Option<Self> {
        ((1..=400).contains(&cols) && (1..=200).contains(&rows)).then_some(Self { cols, rows })
    }
}

impl TerminalSession {
    pub fn apc_document(&self, id: &str) -> Option<std::sync::Arc<crate::ApcDocument>> {
        let id = InlineTicket::parse(id.as_bytes())?;
        self.worker
            .try_query(move |screen| screen.ghostty.apc_document(id.as_str()))
            .ok()
            .flatten()
    }

    /// Candidate placements ordered back to front, before pixel clipping.
    pub fn webview_placements(&self) -> Vec<WebviewPlacement> {
        self.webview_placements_with_overscan(false)
    }

    pub fn webview_placements_with_overscan(
        &self,
        include_preceding: bool,
    ) -> Vec<WebviewPlacement> {
        let display = self.default_frame();
        display
            .frame
            .webviews
            .iter()
            .filter(|view| {
                view.candidate(display.frame.cols, display.frame.rows, include_preceding)
            })
            .cloned()
            .collect()
    }
}

#[cfg(any(test, feature = "apc-fuzzing"))]
mod apc_fuzz;
#[cfg(any(test, feature = "apc-fuzzing"))]
mod stream_observation;
#[cfg(feature = "apc-fuzzing")]
pub use apc_fuzz::check_apc_stream;

#[cfg(test)]
mod tests;
