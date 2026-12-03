use std::collections::HashMap;
use windows::{
    Win32::Graphics::Direct2D::{Common::*, *},
    core::Result,
};
use windows_numerics::{Matrix3x2, Vector2};

pub fn rect(left: f32, top: f32, right: f32, bottom: f32) -> D2D_RECT_F {
    D2D_RECT_F {
        left,
        top,
        right,
        bottom,
    }
}

pub struct Symbols(HashMap<char, (ID2D1PathGeometry, bool)>);

impl Symbols {
    pub fn new(factory: &ID2D1Factory, w: f32, h: f32) -> Result<Self> {
        let tl = Vector2 { X: 0., Y: 0. };
        let tr = Vector2 { X: w, Y: 0. };
        let bl = Vector2 { X: 0., Y: h };
        let br = Vector2 { X: w, Y: h };
        let mr = Vector2 { X: w, Y: h * 0.5 };
        let ml = Vector2 { X: 0., Y: h * 0.5 };
        let mut shapes = HashMap::new();
        for (c, points, solid) in [
            ('\u{e0b0}', [tl, mr, bl], true),
            ('\u{e0b2}', [tr, ml, br], true),
            ('\u{e0b1}', [tl, mr, bl], false),
            ('\u{e0b3}', [tr, ml, br], false),
            ('\u{e0b8}', [tl, bl, br], true),
            ('\u{e0ba}', [tr, br, bl], true),
            ('\u{e0bc}', [tl, tr, bl], true),
            ('\u{e0be}', [tl, tr, br], true),
        ] {
            unsafe {
                let shape = factory.CreatePathGeometry()?;
                let sink = shape.Open()?;
                sink.BeginFigure(
                    points[0],
                    if solid {
                        D2D1_FIGURE_BEGIN_FILLED
                    } else {
                        D2D1_FIGURE_BEGIN_HOLLOW
                    },
                );
                sink.AddLines(&points[1..]);
                sink.EndFigure(if solid {
                    D2D1_FIGURE_END_CLOSED
                } else {
                    D2D1_FIGURE_END_OPEN
                });
                sink.Close()?;
                shapes.insert(c, (shape, solid));
            }
        }
        // The filled Powerline end caps in the shell prompt share an edge
        // with the colored segment in the adjacent cell.
        for (c, edge, tip) in [('', 0., w), ('', w, 0.)] {
            let half = h * 0.5;
            let k = 0.552_284_8;
            unsafe {
                let shape = factory.CreatePathGeometry()?;
                let sink = shape.Open()?;
                sink.BeginFigure(Vector2 { X: edge, Y: 0. }, D2D1_FIGURE_BEGIN_FILLED);
                sink.AddBezier(&D2D1_BEZIER_SEGMENT {
                    point1: Vector2 {
                        X: edge + k * (tip - edge),
                        Y: 0.,
                    },
                    point2: Vector2 {
                        X: tip,
                        Y: half * (1. - k),
                    },
                    point3: Vector2 { X: tip, Y: half },
                });
                sink.AddBezier(&D2D1_BEZIER_SEGMENT {
                    point1: Vector2 {
                        X: tip,
                        Y: half * (1. + k),
                    },
                    point2: Vector2 {
                        X: edge + k * (tip - edge),
                        Y: h,
                    },
                    point3: Vector2 { X: edge, Y: h },
                });
                sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                sink.Close()?;
                shapes.insert(c, (shape, true));
            }
        }
        // Align rounded corners to the same pixel centers as ─ and │.
        let cx = ((w - 1.) * 0.5).floor() + 0.5;
        let cy = ((h - 1.) * 0.5).floor() + 0.5;
        for (c, dx, dy) in [
            ('╭', 1., 1.),
            ('╮', -1., 1.),
            ('╰', 1., -1.),
            ('╯', -1., -1.),
        ] {
            let radius = w.min(h) * 0.35;
            let turn = 0.552_284_8 * radius;
            let pos = |x: f32, y: f32| Vector2 {
                X: cx + x * dx,
                Y: cy + y * dy,
            };
            unsafe {
                let shape = factory.CreatePathGeometry()?;
                let sink = shape.Open()?;
                sink.BeginFigure(
                    Vector2 {
                        X: if dx > 0. { w } else { 0. },
                        Y: cy,
                    },
                    D2D1_FIGURE_BEGIN_HOLLOW,
                );
                sink.AddLine(pos(radius, 0.));
                sink.AddBezier(&D2D1_BEZIER_SEGMENT {
                    point1: pos(radius - turn, 0.),
                    point2: pos(0., radius - turn),
                    point3: pos(0., radius),
                });
                sink.AddLine(Vector2 {
                    X: cx,
                    Y: if dy > 0. { h } else { 0. },
                });
                sink.EndFigure(D2D1_FIGURE_END_OPEN);
                sink.Close()?;
                shapes.insert(c, (shape, false));
            }
        }
        Ok(Self(shapes))
    }

    pub fn handles(&self, text: &str) -> bool {
        let mut chars = text.chars();
        let Some(c) = chars.next() else { return false };
        chars.next().is_none()
            && (self.0.contains_key(&c)
                || ('\u{2581}'..='\u{2588}').contains(&c)
                || "─━│┃┌┏┐┓└┗┘┛├┣┤┫┬┳┴┻┼╋".contains(c))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn draw(
        &self,
        target: &ID2D1RenderTarget,
        brush: &ID2D1SolidColorBrush,
        text: &str,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
    ) -> bool {
        if text.is_ascii() {
            return false;
        }
        let mut chars = text.chars();
        let Some(c) = chars.next() else { return false };
        if chars.next().is_some() {
            return false;
        }
        if let Some((shape, solid)) = self.0.get(&c) {
            let identity = Matrix3x2 {
                M11: 1.,
                M22: 1.,
                ..Default::default()
            };
            unsafe {
                target.PushAxisAlignedClip(&rect(x, y, x + w, y + h), D2D1_ANTIALIAS_MODE_ALIASED);
                target.SetTransform(&Matrix3x2 {
                    M31: x,
                    M32: y,
                    ..identity
                });
                if *solid {
                    target.FillGeometry(shape, brush, None);
                } else {
                    target.DrawGeometry(shape, brush, 1., None);
                }
                target.SetTransform(&identity);
                target.PopAxisAlignedClip();
            }
            return true;
        }
        if ('\u{2581}'..='\u{2588}').contains(&c) {
            let eighths = c as u32 - 0x2580;
            let top = y + (h * (8 - eighths) as f32 / 8.).round();
            unsafe { target.FillRectangle(&rect(x, top, x + w, y + h), brush) };
            return true;
        }
        let (north, east, south, west) = match c {
            '─' | '━' => (false, true, false, true),
            '│' | '┃' => (true, false, true, false),
            '┌' | '┏' => (false, true, true, false),
            '┐' | '┓' => (false, false, true, true),
            '└' | '┗' => (true, true, false, false),
            '┘' | '┛' => (true, false, false, true),
            '├' | '┣' => (true, true, true, false),
            '┤' | '┫' => (true, false, true, true),
            '┬' | '┳' => (false, true, true, true),
            '┴' | '┻' => (true, true, false, true),
            '┼' | '╋' => (true, true, true, true),
            _ => return false,
        };
        let weight = if "━┃┏┓┗┛┣┫┳┻╋".contains(c) {
            2.
        } else {
            1.
        };
        let cx = x + ((w - weight) * 0.5).floor();
        let cy = y + ((h - weight) * 0.5).floor();
        unsafe {
            if north || south {
                target.FillRectangle(
                    &rect(
                        cx,
                        if north { y } else { cy },
                        cx + weight,
                        if south { y + h } else { cy + weight },
                    ),
                    brush,
                );
            }
            if east || west {
                target.FillRectangle(
                    &rect(
                        if west { x } else { cx },
                        cy,
                        if east { x + w } else { cx + weight },
                        cy + weight,
                    ),
                    brush,
                );
            }
        }
        true
    }
}
