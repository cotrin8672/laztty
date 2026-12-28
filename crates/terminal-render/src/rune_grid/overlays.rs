//! Cell fills, decorations and the pixel-positioned caret share the terminal grid's scissor.
use super::{
    GridCursor, GridCursors, GridPlacement,
    rows::{active, color},
};
use bytemuck::Zeroable;
use laztty_display::{Cell, Cursor, CursorShape, Rgb, UnderlineStyle};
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
fn intersects(rect: [f32; 4], clip: [f32; 4]) -> bool {
    let [x, y, w, h] = rect;
    !(x >= clip[2] || y >= clip[3] || x + w <= clip[0] || y + h <= clip[1])
}
fn invert_source(source: Instance, cursor_clip: [f32; 4], foreground: Rgb) -> Option<Instance> {
    if !intersects(source.rect, cursor_clip) {
        return None;
    }
    let mut selected = source;
    selected.clip = intersection(source.clip, cursor_clip);
    if selected.clip[2] <= selected.clip[0] || selected.clip[3] <= selected.clip[1] {
        return None;
    }
    selected.fill = color(foreground, true).premul_srgb(source.fill[3]);
    Some(selected)
}
fn push_inverted_sources(
    over: &mut Vec<Instance>,
    underlines: &[Instance],
    glyphs: &[Instance],
    decorations: usize,
    cursor_clip: [f32; 4],
    foreground: Rgb,
) {
    for &source in underlines.iter().chain(glyphs) {
        if let Some(selected) = invert_source(source, cursor_clip, foreground) {
            over.push(selected);
        }
    }
    for index in 0..decorations {
        if let Some(selected) = invert_source(over[index], cursor_clip, foreground) {
            over.push(selected);
        }
    }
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

#[derive(Clone, Copy)]
struct OverlayMetrics {
    origin: [f32; 2],
    cell: [f32; 2],
    clip: [f32; 4],
    grid: (u16, u16),
}

#[derive(Clone, Copy)]
struct PreparedCursor {
    cursor: GridCursor,
    bounds: [f32; 4],
    scope: [f32; 4],
    block_index: Option<usize>,
}

#[derive(Default)]
pub(super) struct Overlays {
    pub backgrounds: Vec<Instance>,
    pub underlines: Vec<Instance>,
    pub top: Vec<Instance>,
    prepared_cursors: Vec<PreparedCursor>,
    block_clips: Vec<([f32; 4], Rgb)>,
    block_outputs: Vec<Vec<Instance>>,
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
    ) -> usize {
        self.backgrounds.clear();
        self.underlines.clear();
        self.top.clear();
        let metrics = OverlayMetrics {
            origin: [p.origin.0 as f32, p.origin.1 as f32],
            cell: [cw as f32, ch as f32],
            clip: [0., 0., p.viewport.0 as f32, p.viewport.1 as f32],
            grid,
        };
        self.push_backgrounds(cells, cursors, metrics);
        self.push_decorations(cells, cursors, metrics);
        let decorations = self.top.len();
        self.push_cursors(glyphs, cells, cursors, metrics, decorations);
        decorations
    }

    fn push_backgrounds(&mut self, cells: &[Cell], cursors: GridCursors<'_>, m: OverlayMetrics) {
        let (cols, rows) = m.grid;
        let [cw, ch] = m.cell;
        let [ox, oy] = m.origin;
        for (row, line) in cells
            .chunks_exact(usize::from(cols))
            .take(usize::from(rows))
            .enumerate()
        {
            let y = oy + row as f32 * ch;
            if y >= m.clip[3] || y + ch <= 0. {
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
                        &mut self.backgrounds,
                        [ox + start as f32 * cw, y, (end - start) as f32 * cw, ch],
                        color(c.bg, on).premul_srgb(1.),
                        m.clip,
                    );
                    start = end;
                } else {
                    start += 1;
                }
            }
        }
    }

    fn push_decorations(&mut self, cells: &[Cell], cursors: GridCursors<'_>, m: OverlayMetrics) {
        let Self {
            underlines, top, ..
        } = self;
        let (cols, rows) = m.grid;
        let [cw, ch] = m.cell;
        let [ox, oy] = m.origin;
        for (row, line) in cells
            .chunks_exact(usize::from(cols))
            .take(usize::from(rows))
            .enumerate()
        {
            let y = oy + row as f32 * ch;
            if y >= m.clip[3] || y + ch <= 0. {
                continue;
            }
            for (col, c) in line
                .iter()
                .enumerate()
                .filter(|(_, c)| !c.wide_spacer && (c.underline.is_some() || c.strikeout))
            {
                let x = ox + col as f32 * cw;
                let on = active(
                    cursors,
                    col as u16,
                    row as u16,
                    row * usize::from(cols) + col,
                );
                let width = cw * (1. + u8::from(c.wide) as f32);
                if c.strikeout {
                    rect(
                        top,
                        [x, y + (ch / 2.).floor(), width, 1.],
                        color(c.fg, on).premul_srgb(1.),
                        m.clip,
                    );
                }
                if c.underline.is_some() {
                    push_underline_cell(underlines, x, y, c, on, m);
                }
            }
        }
    }

    fn push_cursors(
        &mut self,
        glyphs: &[Instance],
        cells: &[Cell],
        cursors: GridCursors<'_>,
        m: OverlayMetrics,
        decorations: usize,
    ) {
        self.prepare_cursors(cells, cursors, m);
        self.push_trail(cursors, m);
        self.collect_multi_block_inversions(glyphs, decorations);
        self.push_inactive_cursors(cells, cursors, m);
        self.draw_prepared_cursors(glyphs, decorations);
    }

    fn push_trail(&mut self, cursors: GridCursors<'_>, m: OverlayMetrics) {
        let (Some(trail), Some(active)) = (cursors.trail, cursors.active) else {
            return;
        };
        if !active.focused || active.cursor.col >= m.grid.0 || active.cursor.row >= m.grid.1 {
            return;
        }
        // The valid primary caret is prepared last. Reuse its pane/viewport scissor.
        let Some(caret) = self.prepared_cursors.last() else {
            return;
        };
        let [x, y, _, _] = caret.bounds;
        let [w, h] = m.cell;
        let ink = color(active.border, true);
        for fraction in [1., 0.65, 0.32] {
            let scale = 0.62 - 0.32 * fraction;
            let left = x + (1. - scale) * w / 2. + trail.offset[0] * fraction;
            let top = y + (1. - scale) * h / 2. + trail.offset[1] * fraction;
            rect(
                &mut self.top,
                [left, top, w * scale, h * scale],
                ink.premul_srgb((0.35 - 0.18 * fraction) * trail.strength),
                caret.scope,
            );
        }
    }

    fn prepare_cursors(&mut self, cells: &[Cell], cursors: GridCursors<'_>, m: OverlayMetrics) {
        let Self {
            prepared_cursors,
            block_clips,
            ..
        } = self;
        prepared_cursors.clear();
        block_clips.clear();
        let aligned_extras = cursors.extra_positions.len() == cursors.extra.len();
        let extra_cursors = cursors
            .extra
            .iter()
            .enumerate()
            .filter_map(|(index, extra)| {
                if extra.col >= m.grid.0 || extra.row >= m.grid.1 {
                    return None;
                }
                Some((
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
                    aligned_extras.then(|| cursors.extra_positions[index]),
                ))
            });
        let active_cursor = cursors
            .active
            .filter(|c| c.cursor.col < m.grid.0 && c.cursor.row < m.grid.1)
            .map(|c| (c, cursors.active_position));
        for (cursor, animated_position) in extra_cursors.chain(active_cursor) {
            let (bounds, scope) = cursor_geometry(cursor, animated_position, cells, cursors, m);
            let block_index = if cursor.focused && cursor.cursor.shape == CursorShape::Block {
                let [x, y, w, h] = bounds;
                let cursor_clip = intersection(scope, [x, y, x + w, y + h]);
                let index = block_clips.len();
                block_clips.push((cursor_clip, cursor.foreground));
                Some(index)
            } else {
                None
            };
            prepared_cursors.push(PreparedCursor {
                cursor,
                bounds,
                scope,
                block_index,
            });
        }
    }

    fn collect_multi_block_inversions(&mut self, glyphs: &[Instance], decorations: usize) {
        let Self {
            underlines,
            top: over,
            block_clips,
            block_outputs,
            ..
        } = self;
        let block_count = block_clips.len();
        if block_count <= 1 {
            return;
        }
        if block_outputs.len() < block_count {
            block_outputs.resize_with(block_count, Vec::new);
        }
        for bucket in &mut block_outputs[..block_count] {
            bucket.clear();
        }
        if let Some(union_clip) = clip_union(block_clips) {
            // The union only rejects sources that miss every block cursor clip. A source
            // inside it is still tested against each cursor clip below.
            for &source in underlines.iter().chain(glyphs).chain(&over[..decorations]) {
                if !intersects(source.rect, union_clip) {
                    continue;
                }
                for (index, &(cursor_clip, foreground)) in block_clips.iter().enumerate() {
                    if let Some(selected) = invert_source(source, cursor_clip, foreground) {
                        block_outputs[index].push(selected);
                    }
                }
            }
        }
    }

    fn push_inactive_cursors(
        &mut self,
        cells: &[Cell],
        cursors: GridCursors<'_>,
        m: OverlayMetrics,
    ) {
        let Self { top: over, .. } = self;
        for &(c, border) in cursors.inactive {
            if c.col < m.grid.0 && c.row < m.grid.1 {
                outline(
                    over,
                    cursor_bounds(cells, cursors, c.col, c.row, m),
                    color(border, true).premul_srgb(1.),
                    m.clip,
                );
            }
        }
    }

    fn draw_prepared_cursors(&mut self, glyphs: &[Instance], decorations: usize) {
        let Self {
            underlines,
            top: over,
            prepared_cursors,
            block_clips,
            block_outputs,
            ..
        } = self;
        let block_count = block_clips.len();
        for prepared in prepared_cursors.iter() {
            let c = prepared.cursor;
            let bounds = prepared.bounds;
            let scope = prepared.scope;
            let [x, y, w, h] = bounds;
            let ink = |c: Rgb| color(c, true).premul_srgb(1.);
            if !c.focused {
                outline(over, bounds, ink(c.border), scope);
                continue;
            }
            match c.cursor.shape {
                CursorShape::Block => {
                    rect(over, bounds, ink(c.background), scope);
                    let block_index = prepared
                        .block_index
                        .expect("focused Block cursor has a prepared block index");
                    if block_count == 1 {
                        let (cursor_clip, foreground) = block_clips[block_index];
                        push_inverted_sources(
                            over,
                            underlines,
                            glyphs,
                            decorations,
                            cursor_clip,
                            foreground,
                        );
                    } else {
                        over.extend_from_slice(&block_outputs[block_index]);
                    }
                    if c.border != c.background {
                        outline(over, bounds, ink(c.border), scope);
                    }
                }
                CursorShape::Beam => rect(over, [x, y, 2f32.min(w), h], ink(c.border), scope),
                CursorShape::Underline => rect(over, [x, y + h - 2., w, 2.], ink(c.border), scope),
            }
        }
    }
}

fn clip_union(block_clips: &[([f32; 4], Rgb)]) -> Option<[f32; 4]> {
    let mut union: Option<[f32; 4]> = None;
    for &(clip, _) in block_clips {
        union = Some(match union {
            None => clip,
            Some(u) => [
                u[0].min(clip[0]),
                u[1].min(clip[1]),
                u[2].max(clip[2]),
                u[3].max(clip[3]),
            ],
        });
    }
    union
}

fn push_underline_cell(
    underlines: &mut Vec<Instance>,
    x: f32,
    y: f32,
    c: &Cell,
    on: bool,
    m: OverlayMetrics,
) {
    let Some(line) = c.underline else {
        return;
    };
    let [cw, ch] = m.cell;
    let tint = color(line.color.unwrap_or(c.fg), on).premul_srgb(1.);
    let stroke = (ch / 18.).round().max(1.);
    for i in 0..=u8::from(c.wide) {
        let x = x + f32::from(i) * cw;
        let mut draw = |dx, w, lift| {
            rect(
                underlines,
                [x + dx, y + ch - stroke - lift, w, stroke],
                tint,
                m.clip,
            )
        };
        match line.style {
            UnderlineStyle::Single => draw(0., cw, 0.),
            UnderlineStyle::Double => {
                draw(0., cw, 0.);
                draw(0., cw, stroke * 2.);
            }
            UnderlineStyle::Curly => {
                #[expect(
                    clippy::cast_sign_loss,
                    reason = "cell width is a non-negative pixel size"
                )]
                let steps = cw as u32;
                for dx in 0..steps {
                    draw(
                        dx as f32,
                        1.,
                        (std::f32::consts::TAU * dx as f32 / cw).sin().max(0.) * stroke,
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

fn cursor_bounds(
    cells: &[Cell],
    cursors: GridCursors<'_>,
    col: u16,
    row: u16,
    m: OverlayMetrics,
) -> [f32; 4] {
    let (cols, _) = m.grid;
    let [cw, ch] = m.cell;
    let [ox, oy] = m.origin;
    let x = ox + f32::from(col) * cw;
    let y = oy + f32::from(row) * ch;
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
            ox + left as f32 * cw,
            oy + top as f32 * ch,
            (right - left) as f32 * cw,
            (bottom - top) as f32 * ch,
        ];
    }
    let wide = cells[usize::from(row) * usize::from(cols) + usize::from(col)].wide;
    [x, y, cw * (1. + u8::from(wide) as f32), ch]
}

fn cursor_geometry(
    c: GridCursor,
    animated_position: Option<[f32; 2]>,
    cells: &[Cell],
    cursors: GridCursors<'_>,
    m: OverlayMetrics,
) -> ([f32; 4], [f32; 4]) {
    let mut bounds = cursor_bounds(cells, cursors, c.cursor.col, c.cursor.row, m);
    if c.focused
        && let Some([x, y]) = animated_position
    {
        bounds[0] += x - (m.origin[0] + f32::from(c.cursor.col) * m.cell[0]);
        bounds[1] += y - (m.origin[1] + f32::from(c.cursor.row) * m.cell[1]);
    }
    let mut scope = m.clip;
    if c.focused
        && animated_position.is_some()
        && let Some(pane) = cursors.pane
    {
        let [col, row, w, h] = pane.focus.active;
        let px = m.origin[0] + f32::from(col) * m.cell[0];
        let py = m.origin[1] + f32::from(row) * m.cell[1];
        scope = intersection(
            scope,
            [
                px,
                py,
                px + f32::from(w) * m.cell[0],
                py + f32::from(h) * m.cell[1],
            ],
        );
    }
    (bounds, scope)
}
