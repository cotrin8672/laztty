pub use laztty_display::{InlineTicket, WebviewPlacement};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RelativeTo {
    pub parent: InlineTicket,
    pub row: i16,
    pub col: i16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnchorKind {
    Active { col: u16, row: u16 },
    Viewport { col: u16, row: u16 },
    Relative(RelativeTo),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SurfaceLayout {
    pub zindex: i32,
    pub offset: (u16, u16),
    pub interactive: Option<bool>,
}

impl Default for SurfaceLayout {
    fn default() -> Self {
        Self {
            zindex: WebviewPlacement::default_zindex(),
            offset: (0, 0),
            interactive: None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SurfaceUpdate {
    pub zindex: Option<i32>,
    pub offset: Option<(u16, u16)>,
    pub interactive: Option<bool>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum WebviewError {
    #[error("invalid WebView instance")]
    MalformedInstance,
    #[error("unknown WebView instance")]
    UnknownInstance,
    #[error("invalid WebView rectangle size")]
    SizeOutOfRange,
    #[error("invalid WebView placement request")]
    InvalidRequest,
    #[error("WebView is not mounted")]
    NotMounted,
    #[error("unknown WebView parent")]
    UnknownParent,
    #[error("nested WebView parent")]
    NestedParent,
    #[error("WebView parent belongs to another screen")]
    ParentScreen,
    #[error("pane WebView placement limit reached")]
    PlacementLimit,
    #[error("terminal closed")]
    OwnerGone,
}
