use super::{
    Terminal,
    render_state::{PackedCell, PackedRow},
};
use ghostty_vt_rs_sys as vt;
use std::ptr::null_mut;

#[derive(Clone, Copy)]
pub(super) enum GridSpace {
    Active,
    Viewport,
    Screen,
}

impl GridSpace {
    pub(super) fn native(self) -> vt::PointTag::Type {
        match self {
            Self::Active => vt::PointTag::ACTIVE,
            Self::Viewport => vt::PointTag::VIEWPORT,
            Self::Screen => vt::PointTag::SCREEN,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct GridPoint {
    pub(super) x: u16,
    pub(super) y: u32,
}

impl GridPoint {
    pub(super) fn native(self, space: GridSpace) -> vt::Point {
        vt::Point {
            tag: space.native(),
            value: vt::PointValue {
                coordinate: vt::PointCoordinate {
                    x: self.x,
                    y: self.y,
                },
            },
        }
    }
}

impl From<vt::PointCoordinate> for GridPoint {
    fn from(point: vt::PointCoordinate) -> Self {
        Self {
            x: point.x,
            y: point.y,
        }
    }
}

/// An untracked cell snapshot. The shared borrow keeps the terminal alive and
/// rules out overwriting, pruning, or reflowing the cell before it is read.
pub(super) struct GridRef<'a> {
    terminal: &'a Terminal,
    native: vt::GridRef,
}

impl GridRef<'_> {
    pub(super) fn position(&self, space: GridSpace) -> Option<GridPoint> {
        // SAFETY: The snapshot was obtained from this terminal, still shared
        // for the lifetime of this GridRef.
        unsafe { self.terminal.native_grid_position(space, &self.native) }
    }

    /// FFI adapters may pass the checked value directly to Ghostty.
    ///
    /// SAFETY: Do not retain the copied native reference or use it once the
    /// borrow ends or a native operation invalidates grid references.
    pub(super) unsafe fn native_for(&self, terminal: &Terminal) -> Option<vt::GridRef> {
        std::ptr::eq(self.terminal, terminal).then_some(self.native)
    }

    fn packed_row(&self) -> Option<PackedRow> {
        // SAFETY: This GridRef keeps the source terminal borrowed for the read.
        unsafe { PackedRow::from_grid(&self.native) }
    }

    pub(super) fn packed_cell(&self) -> Option<PackedCell> {
        // SAFETY: This GridRef keeps the source terminal borrowed for the read.
        unsafe { PackedCell::from_grid(&self.native) }
    }

    pub(super) fn style(&self) -> vt::Style {
        let mut style = vt::Style::default();
        // SAFETY: The grid reference is current and the output is a Style.
        unsafe { vt::ghostty_grid_ref_style(&self.native, &mut style) };
        style
    }
}

pub(super) struct SizedCell<'term> {
    pub text: &'term str,
    pub text_span: u8,
    pub size: [u8; 2],
    pub offset: [u8; 2],
    pub fraction: [u8; 2],
    pub align: [u8; 2],
}

impl<'term> GridRef<'term> {
    pub(super) fn sized_text(&self) -> Option<SizedCell<'term>> {
        let mut raw = std::mem::MaybeUninit::uninit();
        // SAFETY: The reference belongs to a live, borrowed terminal and the
        // out pointer has the type declared by the fixed Ghostty header.
        if unsafe { vt::ghostty_grid_ref_sized_text(&self.native, raw.as_mut_ptr()) }
            != vt::Result::SUCCESS
        {
            return None;
        }
        // SAFETY: Success initializes the descriptor. Ghostty owns the text
        // in this page until a mutation, excluded by the terminal borrow.
        let raw = unsafe { raw.assume_init() };
        let text =
            std::str::from_utf8(unsafe { std::slice::from_raw_parts(raw.text, raw.len) }).ok()?;
        Some(SizedCell {
            text,
            text_span: raw.text_span,
            size: [raw.cols, raw.rows],
            offset: [raw.x, raw.y],
            fraction: [raw.numerator, raw.denominator],
            align: [raw.halign, raw.valign],
        })
    }
}

pub(crate) struct TextCell {
    pub text: String,
    pub hyperlink: Option<String>,
    pub hidden: bool,
    pub(super) width: vt::CellWide::Type,
}

impl TextCell {
    pub(crate) fn spacer(&self) -> bool {
        matches!(
            self.width,
            vt::CellWide::SPACER_TAIL | vt::CellWide::SPACER_HEAD
        )
    }

    pub(crate) fn tail(&self) -> bool {
        self.width == vt::CellWide::SPACER_TAIL
    }
}

impl Terminal {
    pub(crate) fn grid_size(&self) -> (u16, u16) {
        (self.cols(), self.rows())
    }

    pub(crate) fn history_rows(&self) -> u32 {
        let scrollbar = self.scrollbar();
        (scrollbar.total - scrollbar.len) as u32
    }

    pub(super) fn grid_ref(&self, space: GridSpace, col: u16, row: u32) -> Option<GridRef<'_>> {
        let point = GridPoint { x: col, y: row }.native(space);
        let mut reference = vt::GridRef::default();
        let status = unsafe { vt::ghostty_terminal_grid_ref(self.handle(), point, &mut reference) };
        (status == vt::Result::SUCCESS).then_some(GridRef {
            terminal: self,
            native: reference,
        })
    }

    /// SAFETY: The raw reference must still belong to the currently borrowed
    /// grid of this terminal. Use GridRef::position for Rust snapshots.
    pub(super) unsafe fn native_grid_position(
        &self,
        space: GridSpace,
        reference: &vt::GridRef,
    ) -> Option<GridPoint> {
        let mut point = vt::PointCoordinate::default();
        let status = unsafe {
            vt::ghostty_terminal_point_from_grid_ref(
                self.handle(),
                reference,
                space.native(),
                &mut point,
            )
        };
        (status == vt::Result::SUCCESS).then(|| point.into())
    }

    /// Whether this physical row continues into the next row.
    pub(crate) fn row_wrap(&self, row: u32) -> bool {
        self.grid_ref(GridSpace::Screen, 0, row)
            .and_then(|reference| reference.packed_row()?.wrap())
            .unwrap_or(false)
    }

    pub(crate) fn text_cell(&self, col: u16, screen_row: u32, with_link: bool) -> Option<TextCell> {
        let reference = self.grid_ref(GridSpace::Screen, col, screen_row)?;
        let raw = reference.packed_cell()?;
        let width = raw.width();
        let codepoint = raw.codepoint();
        let cluster = raw.has_cluster();
        let style = reference.style();
        let hidden = style.flags & vt::STYLE_FLAG_INVISIBLE != 0;
        let text = if hidden {
            String::new()
        } else if cluster {
            grapheme(&reference)
        } else if let Some(codepoint) = char::from_u32(codepoint).filter(|&ch| ch != '\0') {
            String::from(codepoint)
        } else {
            String::new()
        };
        let hyperlink = if with_link && !hidden {
            hyperlink(&reference)
        } else {
            None
        };
        Some(TextCell {
            text,
            hyperlink,
            hidden,
            width,
        })
    }
}

fn grapheme(reference: &GridRef<'_>) -> String {
    let mut small = [0; 16];
    let mut written = 0;
    let native = unsafe {
        vt::ghostty_grid_ref_graphemes(
            &reference.native,
            small.as_mut_ptr(),
            small.len(),
            &mut written,
        )
    };
    match native {
        vt::Result::SUCCESS => small[..written]
            .iter()
            .filter_map(|&ch| char::from_u32(ch))
            .collect(),
        vt::Result::OUT_OF_SPACE => {
            let mut points = vec![0; written];
            if unsafe {
                vt::ghostty_grid_ref_graphemes(
                    &reference.native,
                    points.as_mut_ptr(),
                    points.len(),
                    &mut written,
                )
            } == vt::Result::SUCCESS
            {
                points[..written]
                    .iter()
                    .filter_map(|&ch| char::from_u32(ch))
                    .collect()
            } else {
                String::new()
            }
        }
        _ => String::new(),
    }
}

fn hyperlink(reference: &GridRef<'_>) -> Option<String> {
    let mut length = 0;
    if unsafe { vt::ghostty_grid_ref_hyperlink_uri(&reference.native, null_mut(), 0, &mut length) }
        != vt::Result::OUT_OF_SPACE
    {
        return None;
    }
    let mut bytes = vec![0; length];
    let result = unsafe {
        vt::ghostty_grid_ref_hyperlink_uri(
            &reference.native,
            bytes.as_mut_ptr(),
            bytes.len(),
            &mut length,
        )
    };
    (result == vt::Result::SUCCESS)
        .then(|| String::from_utf8(bytes).ok())
        .flatten()
}
