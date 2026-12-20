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
