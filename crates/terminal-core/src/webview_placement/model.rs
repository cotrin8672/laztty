use laztty_geometry::{GridPlacement, place_surface, surface::SurfaceOffset};

/// A validated Orzma instance identifier.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct InlineTicket([u8; 32]);

impl InlineTicket {
    pub fn parse(bytes: &[u8]) -> Option<Self> {
        let bytes: [u8; 32] = bytes.try_into().ok()?;
        bytes
            .iter()
            .all(|&byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            .then_some(Self(bytes))
    }

    pub fn as_str(&self) -> &str {
        std::str::from_utf8(&self.0).expect("validated hex instance")
    }
}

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

fn default_zindex() -> i32 {
    -1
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
            zindex: default_zindex(),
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

/// Unclipped origin and size in cells, in the pane's current viewport.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct WebviewPlacement {
    pub id: String,
    pub col: i32,
    pub row: i32,
    pub cols: u16,
    pub rows: u16,
    #[serde(default = "default_zindex")]
    pub zindex: i32,
    #[serde(default)]
    pub offset_x: u16,
    #[serde(default)]
    pub offset_y: u16,
    #[serde(default)]
    pub parent_offset_x: u16,
    #[serde(default)]
    pub parent_offset_y: u16,
    #[serde(default)]
    pub viewport_fixed: bool,
    #[serde(default)]
    pub interactive: Option<bool>,
}

impl Default for WebviewPlacement {
    fn default() -> Self {
        Self {
            id: String::new(),
            col: 0,
            row: 0,
            cols: 0,
            rows: 0,
            zindex: default_zindex(),
            offset_x: 0,
            offset_y: 0,
            parent_offset_x: 0,
            parent_offset_y: 0,
            viewport_fixed: false,
            interactive: None,
        }
    }
}

impl WebviewPlacement {
    /// Per-client DPI is unknown while producing the frame. Keep any view
    /// that could intersect, allowing one cell per independent pixel offset.
    pub fn candidate(&self, cols: u16, rows: u16, preceding: bool) -> bool {
        let x = i64::from(self.offset_x != 0) + i64::from(self.parent_offset_x != 0);
        let y = i64::from(self.offset_y != 0)
            + i64::from(self.parent_offset_y != 0)
            + i64::from(preceding && !self.viewport_fixed);
        self.col < i32::from(cols)
            && i64::from(self.col) + i64::from(self.cols) > -x
            && self.row < i32::from(rows)
            && i64::from(self.row) + i64::from(self.rows) > -y
    }

    /// Exact intersection for the terminal's own grid. Each attachment
    /// performs this check with its own cell size, origin and viewport.
    pub fn intersects(&self, grid_size: (u16, u16), cell: (u32, u32), fraction: f64) -> bool {
        let grid = GridPlacement {
            origin: (0, 0),
            viewport: (u32::MAX, u32::MAX),
        };
        let Some(clip) = grid.clip_grid(grid_size, cell) else {
            return false;
        };
        let displacement = if self.viewport_fixed {
            0
        } else {
            #[expect(
                clippy::cast_sign_loss,
                reason = "round result is clamped to non-negative cell pixels"
            )]
            {
                (fraction * f64::from(cell.1))
                    .round()
                    .clamp(0., f64::from(cell.1.saturating_sub(1))) as u32
            }
        };
        place_surface(
            (self.col, self.row),
            (self.cols, self.rows),
            cell,
            grid,
            clip,
            displacement,
            0,
            SurfaceOffset {
                own: (self.offset_x, self.offset_y),
                inherited: (self.parent_offset_x, self.parent_offset_y),
            },
        )
        .is_some()
    }
}
