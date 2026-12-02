use laztty_core::{Rgb, UnderlineStyle};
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

pub fn color(rgb: Rgb) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: rgb.r as f32 / 255.,
        g: rgb.g as f32 / 255.,
        b: rgb.b as f32 / 255.,
        a: 1.,
    }
}

pub struct Symbols(HashMap<char, (ID2D1PathGeometry, bool)>);

pub fn draw_underline(
    target: &ID2D1RenderTarget,
    brush: &ID2D1SolidColorBrush,
    style: UnderlineStyle,
    cell: D2D_RECT_F,
) {
    let w = cell.right - cell.left;
    let stroke = ((cell.bottom - cell.top) / 18.).round().max(1.);
    let line = |x: f32, width: f32, lift: f32| unsafe {
        let bottom = cell.bottom - lift;
        target.FillRectangle(
            &rect(
                cell.left + x,
                bottom - stroke,
                cell.left + x + width,
                bottom,
            ),
            brush,
        );
    };
    match style {
        UnderlineStyle::Single => line(0., w, 0.),
        UnderlineStyle::Double => {
            line(0., w, 0.);
            line(0., w, 2. * stroke);
        }
        UnderlineStyle::Curly => {
            for x in 0..w as u32 {
                let phase = std::f32::consts::TAU * x as f32 / w;
                line(x as f32, 1., phase.sin().max(0.) * stroke);
            }
        }
        UnderlineStyle::Dotted | UnderlineStyle::Dashed => {
            let parts = if style == UnderlineStyle::Dotted {
                4.
            } else {
                2.
            };
            let width = (w / parts).floor().max(1.);
            let mut x = 0.;
            while x < w {
                line(x, width.min(w - x), 0.);
                x += width * 2.;
            }
        }
    }
}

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
