use crate::{CellWidth, PackedCell, Style, Terminal};
use libghostty_vt::{
    Error, grid_ref,
    point::{Coordinate, Point, Space},
};

#[derive(Clone, Copy)]
pub enum GridSpace {
    Active,
    Viewport,
    Screen,
}

impl GridSpace {
    pub(crate) fn native(self) -> Space {
        match self {
            Self::Active => Space::Active,
            Self::Viewport => Space::Viewport,
            Self::Screen => Space::Screen,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GridPoint {
    pub x: u16,
    pub y: u32,
}

impl GridPoint {
    pub(crate) fn native(self, space: GridSpace) -> Point {
        let point = Coordinate {
            x: self.x,
            y: self.y,
        };
        match space {
            GridSpace::Active => Point::Active(point),
            GridSpace::Viewport => Point::Viewport(point),
            GridSpace::Screen => Point::Screen(point),
        }
    }

    pub(crate) fn from_native(point: Coordinate) -> Self {
        Self {
            x: point.x,
            y: point.y,
        }
    }
}

pub struct GridRef<'a> {
    terminal: &'a Terminal,
    pub(crate) inner: grid_ref::GridRef<'a>,
}

impl<'terminal> GridRef<'terminal> {
    pub fn sized_text(&self) -> Option<crate::SizedCell<'terminal>> {
        self.inner.sized_text()
    }

    pub fn position(&self, space: GridSpace) -> Option<GridPoint> {
        self.terminal.position(self.inner, space)
    }

    pub fn packed_cell(&self) -> Option<PackedCell> {
        self.inner.cell().ok().map(PackedCell)
    }

    pub fn style(&self) -> Style {
        self.inner.style().map(Style).unwrap_or_default()
    }
}

pub struct TextCell {
    pub text: String,
    pub width: CellWidth,
    pub hidden: bool,
    pub hyperlink: Option<String>,
}

impl TextCell {
    pub fn spacer(&self) -> bool {
        matches!(self.width, CellWidth::SpacerHead | CellWidth::SpacerTail)
    }

    pub fn tail(&self) -> bool {
        self.width == CellWidth::SpacerTail
    }
}

impl Terminal {
    pub fn grid_size(&self) -> (u16, u16) {
        (self.cols(), self.rows())
    }

    pub fn history_rows(&self) -> u32 {
        self.inner
            .scrollback_rows()
            .unwrap_or_default()
            .min(u32::MAX as usize) as u32
    }

    pub fn grid_ref(&self, space: GridSpace, col: u16, row: u32) -> Option<GridRef<'_>> {
        let point = GridPoint { x: col, y: row }.native(space);
        let inner = self.inner.grid_ref(point).ok()?;
        Some(GridRef {
            terminal: self,
            inner,
        })
    }

    pub(crate) fn position(
        &self,
        reference: grid_ref::GridRef<'_>,
        space: GridSpace,
    ) -> Option<GridPoint> {
        self.inner
            .point_from_grid_ref(reference, space.native())
            .ok()?
            .map(GridPoint::from_native)
    }

    pub fn row_wrap(&self, row: u32) -> bool {
        self.grid_ref(GridSpace::Screen, 0, row)
            .and_then(|reference| reference.inner.row().ok()?.is_wrapped().ok())
            .unwrap_or(false)
    }

    pub fn text_cell(&self, col: u16, screen_row: u32, with_link: bool) -> Option<TextCell> {
        let reference = self.grid_ref(GridSpace::Screen, col, screen_row)?;
        let raw = reference.packed_cell()?;
        let sized = self
            .used_text_sizing()
            .then(|| reference.sized_text())
            .flatten();
        let width = if sized.is_some_and(|cell| cell.text_span == 0) {
            CellWidth::SpacerTail
        } else {
            raw.width()
        };
        let hidden = raw.has_styling() && reference.style().invisible();
        let text = if hidden {
            String::new()
        } else if let Some(cell) = sized {
            if cell.text_span != 0 {
                cell.text.to_owned()
            } else {
                String::new()
            }
        } else if raw.has_cluster() {
            grapheme(&reference)
        } else {
            char::from_u32(raw.codepoint())
                .filter(|&ch| ch != '\0')
                .map_or_else(String::new, |ch| ch.to_string())
        };
        let hyperlink = (with_link && !hidden)
            .then(|| hyperlink(&reference))
            .flatten();
        Some(TextCell {
            text,
            width,
            hidden,
            hyperlink,
        })
    }
}

fn grapheme(reference: &GridRef<'_>) -> String {
    let mut small = ['\0'; 16];
    match reference.inner.graphemes(&mut small) {
        Ok(written) => small[..written].iter().collect(),
        Err(Error::OutOfSpace { required }) => {
            let mut buffer = vec!['\0'; required];
            reference
                .inner
                .graphemes(&mut buffer)
                .ok()
                .map_or_else(String::new, |written| buffer[..written].iter().collect())
        }
        _ => String::new(),
    }
}

fn hyperlink(reference: &GridRef<'_>) -> Option<String> {
    let mut small = [0; 256];
    let bytes = match reference.inner.hyperlink_uri(&mut small) {
        Ok(0) => return None,
        Ok(n) => small[..n].to_vec(),
        Err(Error::OutOfSpace { required }) => {
            let mut bytes = vec![0; required];
            let n = reference.inner.hyperlink_uri(&mut bytes).ok()?;
            bytes.truncate(n);
            bytes
        }
        _ => return None,
    };
    String::from_utf8(bytes).ok()
}
