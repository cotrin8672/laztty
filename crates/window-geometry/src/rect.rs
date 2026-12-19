/// A pixel origin and size, as used by grid and renderer clips.
///
/// Edge-based layout functions require an explicit conversion:
/// ```compile_fail
/// use laztty_geometry::{ExtentRect, facing_padding};
/// facing_padding(ExtentRect::default(), &[], 0, 0, [0; 2]);
/// ```
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ExtentRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl ExtentRect {
    /// Import a packed renderer clip, not an array of edge coordinates.
    pub const fn from_xywh([x, y, width, height]: [u32; 4]) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    pub const fn as_array(self) -> [u32; 4] {
        [self.x, self.y, self.width, self.height]
    }

    pub const fn to_edges(self) -> EdgeRect {
        EdgeRect {
            left: self.x,
            top: self.y,
            right: self.x.saturating_add(self.width),
            bottom: self.y.saturating_add(self.height),
        }
    }
}

/// Pixel boundaries with exclusive right and bottom edges.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EdgeRect {
    pub left: u32,
    pub top: u32,
    pub right: u32,
    pub bottom: u32,
}

impl EdgeRect {
    pub const fn as_array(self) -> [u32; 4] {
        [self.left, self.top, self.right, self.bottom]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converting_to_edges_saturates_each_axis_independently() {
        let max = u32::MAX;
        let wide = ExtentRect::from_xywh([max - 2, 3, 10, 20]);
        assert_eq!(wide.to_edges().as_array(), [max - 2, 3, max, 23]);
        let tall = ExtentRect::from_xywh([2, max - 3, 10, 20]);
        assert_eq!(tall.to_edges().as_array(), [2, max - 3, 12, max]);
    }
}
