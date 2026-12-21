use super::PaneImage;

#[derive(PartialEq)]
pub(super) struct Projection {
    // Visible bounds of the placement, in physical pixels.
    bounds: [i64; 4],
    pub(super) linear_safe: bool,
    // Destination origin of source texel [0, 0] and pixels per source texel.
    origin: [f64; 2],
    scale: [f64; 2],
}

impl Projection {
    pub(super) fn clipped(image: &PaneImage, (width, height): (u32, u32)) -> Option<Self> {
        let [sw, sh] = image.placement.size;
        let [sx, sy, crop_w, crop_h] = image.placement.source;
        let bitmap = &image.placement.image;
        if sw == 0
            || sh == 0
            || crop_w == 0
            || crop_h == 0
            || sx.checked_add(crop_w)? > bitmap.width
            || sy.checked_add(crop_h)? > bitmap.height
        {
            return None;
        }
        let [x, y, w, h] = image.clip;
        let (ox, oy) = image.origin;
        let left = ox.max(i64::from(x));
        let top = oy.max(i64::from(y));
        let right = ox
            .saturating_add(i64::from(sw))
            .min(i64::from(x) + i64::from(w))
            .min(i64::from(width));
        let bottom = oy
            .saturating_add(i64::from(sh))
            .min(i64::from(y) + i64::from(h))
            .min(i64::from(height));
        if left >= right || top >= bottom {
            return None;
        }
        let scale = [
            f64::from(sw) / f64::from(crop_w),
            f64::from(sh) / f64::from(crop_h),
        ];
        let origin = [
            ox as f64 - f64::from(sx) * scale[0],
            oy as f64 - f64::from(sy) * scale[1],
        ];
        Some(Self {
            bounds: [left, top, right, bottom],
            linear_safe: (crop_w == bitmap.width || sw <= crop_w)
                && (crop_h == bitmap.height || sh <= crop_h),
            origin,
            scale,
        })
    }

    pub(super) fn tile(&self, [x, y, w, h]: [u32; 4]) -> Option<([f32; 4], [f32; 4])> {
        let map_x = |x| self.origin[0] + f64::from(x) * self.scale[0];
        let map_y = |y| self.origin[1] + f64::from(y) * self.scale[1];
        let texel_x = map_x(x);
        let texel_y = map_y(y);
        let tile_w = f64::from(w) * self.scale[0];
        let tile_h = f64::from(h) * self.scale[1];
        // Assign each destination pixel by its center. Adjacent atlas tiles
        // share this boundary even when an image scales by a fractional ratio.
        let edge = |v: f64| (v - 0.5).ceil() as i64;
        let left = self.bounds[0].max(edge(texel_x));
        let top = self.bounds[1].max(edge(texel_y));
        let right = self.bounds[2].min(edge(map_x(x + w)));
        let bottom = self.bounds[3].min(edge(map_y(y + h)));
        if left >= right || top >= bottom {
            return None;
        }
        let rect = [
            left as f32,
            top as f32,
            (right - left) as f32,
            (bottom - top) as f32,
        ];
        // Rune maps its atlas image into this rectangle relative to the
        // visible element. The pane crop keeps the whole-image mapping intact.
        let whole = [
            (texel_x - left as f64) as f32,
            (texel_y - top as f64) as f32,
            tile_w as f32,
            tile_h as f32,
        ];
        Some((rect, whole))
    }
}
