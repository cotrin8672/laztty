//! Cell fills, decorations and the pixel-positioned caret share the terminal grid's scissor.
use super::{
    GridCursor, GridCursors, GridPlacement,
    rows::{active, color},
};
use bytemuck::Zeroable;
use laztty_core::{Cell, Cursor, CursorShape, Rgb, UnderlineStyle};
use rune::render::Instance;

fn rect(list: &mut Vec<Instance>, rect: [f32; 4], fill: [f32; 4], clip: [f32; 4]) {
    if rect[2] > 0. && rect[3] > 0. && clip[2] > clip[0] && clip[3] > clip[1] {
        list.push(Instance {
            rect,
            fill,
            params: [0., 0., 0., 1.],
            clip,
            ..Instance::zeroed()
        });
    }
}
fn intersection(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    [
        a[0].max(b[0]),
        a[1].max(b[1]),
        a[2].min(b[2]),
        a[3].min(b[3]),
    ]
}
fn outline(list: &mut Vec<Instance>, [x, y, w, h]: [f32; 4], fill: [f32; 4], clip: [f32; 4]) {
    for edge in [
        [x, y, w, 1.],
        [x, y + h - 1., w, 1.],
        [x, y, 1., h],
        [x + w - 1., y, 1., h],
    ] {
        rect(list, edge, fill, clip);
    }
}

#[derive(Default)]
pub(super) struct Overlays {
    pub backgrounds: Vec<Instance>,
    pub underlines: Vec<Instance>,
    pub top: Vec<Instance>,
}

impl Overlays {
    pub(super) fn prepare(
        &mut self,
        glyphs: &[Instance],
        cells: &[Cell],
        grid: (u16, u16),
        p: GridPlacement,
        (cw, ch): (u32, u32),
        cursors: GridCursors<'_>,
    ) {
        let Self {
            backgrounds,
            underlines,
            top: over,
        } = self;
        backgrounds.clear();
        underlines.clear();
        over.clear();
        let (cols, rows) = grid;
        let (cw, ch) = (cw as f32, ch as f32);
        let origin = [p.origin.0 as f32, p.origin.1 as f32];
        let clip = [0., 0., p.viewport.0 as f32, p.viewport.1 as f32];
        for mark in cursors.command_results {
            if mark.col >= cols || !(0..i32::from(rows)).contains(&mark.row) {
                continue;
            }
            let (tint, height) = if mark.exit_code == 0 {
                (
                    Rgb {
                        r: 154,
                        g: 215,
                        b: 148,
                    },
                    (ch / 3.).ceil(),
                )
            } else {
                (
                    Rgb {
                        r: 240,
                        g: 120,
                        b: 120,
                    },
                    (ch * 2. / 3.).ceil(),
                )
            };
            let x = origin[0] + f32::from(mark.col) * cw;
            let y = origin[1] + mark.row as f32 * ch + ((ch - height) / 2.).floor();
            rect(
                underlines,
                [x, y, (cw / 4.).floor().clamp(1., 3.), height],
                color(tint, true).premul_srgb(1.),
                clip,
            );
        }
        for (row, line) in cells
            .chunks_exact(usize::from(cols))
            .take(usize::from(rows))
            .enumerate()
        {
            let y = origin[1] + row as f32 * ch;
            if y >= clip[3] || y + ch <= 0. {
                continue;
            }
            let mut start = 0;
            while start < line.len() {
                let c = &line[start];
                let is_active =
                    |i: usize| active(cursors, i as u16, row as u16, row * usize::from(cols) + i);
                if !c.default_background {
                    let on = is_active(start);
                    let mut end = start + 1;
                    while end < line.len()
                        && !line[end].default_background
                        && line[end].bg == c.bg
                        && is_active(end) == on
                    {
                        end += 1;
                    }
                    rect(
                        backgrounds,
                        [
                            origin[0] + start as f32 * cw,
                            y,
                            (end - start) as f32 * cw,
                            ch,
                        ],
                        color(c.bg, on).premul_srgb(1.),
                        clip,
                    );
                    start = end;
                } else {
                    start += 1;
                }
            }
            for (col, c) in line
                .iter()
                .enumerate()
                .filter(|(_, c)| !c.wide_spacer && (c.underline.is_some() || c.strikeout))
            {
                let x = origin[0] + col as f32 * cw;
                let on = active(
                    cursors,
                    col as u16,
                    row as u16,
                    row * usize::from(cols) + col,
                );
                let width = cw * (1. + u8::from(c.wide) as f32);
                if c.strikeout {
                    rect(
                        over,
                        [x, y + (ch / 2.).floor(), width, 1.],
                        color(c.fg, on).premul_srgb(1.),
                        clip,
                    );
                }
                if let Some(line) = c.underline {
                    let tint = color(line.color.unwrap_or(c.fg), on).premul_srgb(1.);
                    let stroke = (ch / 18.).round().max(1.);
                    for i in 0..=u8::from(c.wide) {
                        let x = x + f32::from(i) * cw;
                        let mut draw = |dx, w, lift| {
                            rect(
                                underlines,
                                [x + dx, y + ch - stroke - lift, w, stroke],
                                tint,
                                clip,
                            )
                        };
                        match line.style {
                            UnderlineStyle::Single => draw(0., cw, 0.),
                            UnderlineStyle::Double => {
                                draw(0., cw, 0.);
                                draw(0., cw, stroke * 2.);
                            }
                            UnderlineStyle::Curly => {
                                for dx in 0..cw as u32 {
                                    draw(
                                        dx as f32,
                                        1.,
                                        (std::f32::consts::TAU * dx as f32 / cw).sin().max(0.)
                                            * stroke,
                                    );
                                }
                            }
                            UnderlineStyle::Dotted | UnderlineStyle::Dashed => {
                                let parts = if line.style == UnderlineStyle::Dotted {
                                    4.
                                } else {
                                    2.
                                };
                                let len = (cw / parts).floor().max(1.);
                                let mut dx = 0.;
                                while dx < cw {
                                    draw(dx, len.min(cw - dx), 0.);
                                    dx += len * 2.;
                                }
                            }
                        }
                    }
                }
            }
        }
        let decorations = over.len();
        let box_at = |col: u16, row: u16| {
            let x = origin[0] + f32::from(col) * cw;
            let y = origin[1] + f32::from(row) * ch;
            if let Some(block) = cursors
                .sized_text
                .iter()
                .find(|block| block.contains(col, row))
                && let Some([left, top, right, bottom]) = block.rectangles().reduce(|a, b| {
                    [
                        a[0].min(b[0]),
                        a[1].min(b[1]),
                        a[2].max(b[2]),
                        a[3].max(b[3]),
                    ]
                })
            {
                return [
                    origin[0] + left as f32 * cw,
                    origin[1] + top as f32 * ch,
                    (right - left) as f32 * cw,
                    (bottom - top) as f32 * ch,
                ];
            }
            let wide = cells[usize::from(row) * usize::from(cols) + usize::from(col)].wide;
            [x, y, cw * (1. + u8::from(wide) as f32), ch]
        };
        for &(c, border) in cursors.inactive {
            if c.col < cols && c.row < rows {
                outline(
                    over,
                    box_at(c.col, c.row),
                    color(border, true).premul_srgb(1.),
                    clip,
                );
            }
        }
        let mut draw_cursor = |c: GridCursor, animated_position: Option<[f32; 2]>| {
            let mut bounds = box_at(c.cursor.col, c.cursor.row);
            if c.focused
                && let Some([x, y]) = animated_position
            {
                bounds[0] += x - (origin[0] + f32::from(c.cursor.col) * cw);
                bounds[1] += y - (origin[1] + f32::from(c.cursor.row) * ch);
            }
            let [x, y, w, h] = bounds;
            let mut scope = clip;
            if c.focused
                && animated_position.is_some()
                && let Some(pane) = cursors.pane
            {
                let [col, row, w, h] = pane.focus.active;
                let px = origin[0] + f32::from(col) * cw;
                let py = origin[1] + f32::from(row) * ch;
                scope = intersection(
                    scope,
                    [px, py, px + f32::from(w) * cw, py + f32::from(h) * ch],
                );
            }
            let ink = |c: Rgb| color(c, true).premul_srgb(1.);
            if !c.focused {
                outline(over, bounds, ink(c.border), scope);
                return;
            }
            match c.cursor.shape {
                CursorShape::Block => {
                    rect(over, bounds, ink(c.background), scope);
                    let cursor_clip = intersection(scope, [x, y, x + w, y + h]);
                    for i in 0..underlines.len() + glyphs.len() + decorations {
                        let g = if i < underlines.len() {
                            underlines[i]
                        } else if i < underlines.len() + glyphs.len() {
                            glyphs[i - underlines.len()]
                        } else {
                            over[i - underlines.len() - glyphs.len()]
                        };
                        let [gx, gy, gw, gh] = g.rect;
                        if gx >= cursor_clip[2]
                            || gy >= cursor_clip[3]
                            || gx + gw <= cursor_clip[0]
                            || gy + gh <= cursor_clip[1]
                        {
                            continue;
                        }
                        let mut selected = g;
                        selected.clip = intersection(g.clip, cursor_clip);
                        if selected.clip[2] <= selected.clip[0]
                            || selected.clip[3] <= selected.clip[1]
                        {
                            continue;
                        }
                        selected.fill = color(c.foreground, true).premul_srgb(g.fill[3]);
                        over.push(selected);
                    }
                    if c.border != c.background {
                        outline(over, bounds, ink(c.border), scope);
                    }
                }
                CursorShape::Beam => rect(over, [x, y, 2f32.min(w), h], ink(c.border), scope),
                CursorShape::Underline => rect(over, [x, y + h - 2., w, 2.], ink(c.border), scope),
            }
        };
        let aligned_extras = cursors.extra_positions.len() == cursors.extra.len();
        for (index, extra) in cursors.extra.iter().enumerate() {
            if extra.col >= cols || extra.row >= rows {
                continue;
            }
            let position = aligned_extras.then(|| cursors.extra_positions[index]);
            draw_cursor(
                GridCursor {
                    cursor: Cursor {
                        col: extra.col,
                        row: extra.row,
                        shape: extra.shape,
                        blinking: extra.blinking,
                    },
                    foreground: extra.fg,
                    background: extra.bg,
                    border: extra.border,
                    focused: cursors.extra_focused,
                },
                position,
            );
        }
        if let Some(c) = cursors
            .active
            .filter(|c| c.cursor.col < cols && c.cursor.row < rows)
        {
            draw_cursor(c, cursors.active_position);
        }
    }
}
