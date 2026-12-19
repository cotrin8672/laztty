//! Title bar backdrop shapes and Windows 11 caption button glyphs.
use super::{WindowButton, layout::BUTTONS};
use laztty_render::ChromeShape;
use laztty_terminal_api::Rgb;

/// Windows 11 caption button glyph size in DIPs.
const BUTTON_ICON_DIP: f32 = 10.;
/// The caption hover fill (`SubtleFillColorSecondary`) over the backdrop.
pub(super) const BUTTON_HOVER_ALPHA: f32 = 0.08;
pub(super) const CLOSE_HOVER: Rgb = Rgb {
    r: 196,
    g: 43,
    b: 28,
};
pub(super) const CLOSE_HOVER_ICON: Rgb = Rgb {
    r: 255,
    g: 255,
    b: 255,
};

/// Inputs of the window button shapes; they are rebuilt only when it changes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct ButtonsKey {
    pub(super) hover: Option<WindowButton>,
    pub(super) maximized: bool,
    pub(super) foreground: Rgb,
    pub(super) width: u32,
    pub(super) band: u32,
    pub(super) dpi: u32,
}

/// Swapchain backdrop band drawn above terminal cards and images, and under the
/// caption buttons, clipped to the current reveal height.
pub(super) fn title_bar_shapes(width: u32, height: u32) -> Vec<ChromeShape> {
    if width == 0 || height == 0 {
        return Vec::new();
    }
    vec![ChromeShape::Backdrop {
        rect: [0., 0., width as f32, height as f32],
    }]
}

/// The Windows 11 caption buttons: Segoe Fluent `ChromeMinimize`,
/// `ChromeMaximize`, `ChromeRestore`, and `ChromeClose` glyphs drawn as 1 DIP
/// strokes in the theme foreground, one `width` x `band` slot per button,
/// relative to the layer origin. Hover fills the whole slot, red for Close.
pub(super) fn button_shapes(key: ButtonsKey) -> Vec<ChromeShape> {
    let scale = key.dpi as f32 / 96.;
    let (w, h) = (key.width as f32, key.band as f32);
    let size = (BUTTON_ICON_DIP * scale).round();
    let half = size * 0.5;
    let stroke = scale.max(1.);
    // Centre odd-width strokes on a pixel so they stay crisp.
    #[expect(clippy::cast_sign_loss, reason = "stroke width is non-negative")]
    let snap = |v: f32| v.floor() + 0.5 * (stroke.round() as u32 % 2) as f32;
    let mut shapes = Vec::with_capacity(BUTTONS.len() * 3);
    for (index, button) in BUTTONS.into_iter().enumerate() {
        let x = index as f32 * w;
        let mut icon = key.foreground;
        if key.hover == Some(button) {
            let (color, alpha) = if button == WindowButton::Close {
                icon = CLOSE_HOVER_ICON;
                (CLOSE_HOVER, 1.)
            } else {
                (key.foreground, BUTTON_HOVER_ALPHA)
            };
            shapes.push(ChromeShape::Box {
                rect: [x, 0., w, h],
                radius: 0.,
                stroke: 0.,
                color,
                alpha,
            });
        }
        let alpha = 1.;
        let line = |from: [f32; 2], to: [f32; 2]| ChromeShape::Line {
            from,
            to,
            width: stroke,
            color: icon,
            alpha,
        };
        let outline = |left: f32, top: f32, side: f32| ChromeShape::Box {
            rect: [left, top, side, side],
            radius: scale,
            stroke,
            color: icon,
            alpha,
        };
        let (cx, cy) = (snap(x + w * 0.5), snap(h * 0.5));
        let (left, top) = ((x + w * 0.5 - half).round(), (h * 0.5 - half).round());
        match button {
            WindowButton::Minimize => shapes.push(line([cx - half, cy], [cx + half, cy])),
            WindowButton::Maximize if key.maximized => {
                // Restore: a front window and the corner of the one behind it.
                let back = (2. * scale).round();
                let front = size - back;
                shapes.push(outline(left, top + back, front));
                let (bx, by) = (snap(left + back), snap(top));
                let right = snap(left + size - stroke);
                let bottom = snap(top + front - stroke);
                shapes.push(line([bx, by], [right, by]));
                shapes.push(line([right, by], [right, bottom]));
            }
            WindowButton::Maximize => shapes.push(outline(left, top, size)),
            WindowButton::Close => {
                let reach = half * 0.9;
                shapes.push(line([cx - reach, cy - reach], [cx + reach, cy + reach]));
                shapes.push(line([cx + reach, cy - reach], [cx - reach, cy + reach]));
            }
        }
    }
    shapes
}
