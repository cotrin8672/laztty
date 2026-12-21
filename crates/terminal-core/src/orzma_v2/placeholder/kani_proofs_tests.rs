//! Kani harnesses for the production Orzma Unicode marker module.
use super::*;

const N: usize = diacritics::CODEPOINTS.len();

/// Heap-free text builder: chars are UTF-8 encoded into a fixed buffer.
struct Text {
    buf: [u8; 24],
    len: usize,
}
impl Text {
    fn new() -> Self {
        Self {
            buf: [0; 24],
            len: 0,
        }
    }
    fn push(&mut self, ch: char) {
        let n = ch.encode_utf8(&mut self.buf[self.len..]).len();
        self.len += n;
    }
    fn as_str(&self) -> &str {
        // SAFETY: only whole chars are ever encoded into buf[..len].
        unsafe { core::str::from_utf8_unchecked(&self.buf[..self.len]) }
    }
}

/// Model of index() over a contiguous range. index() itself is proved equal
/// to the table inverse in diacritic_index_is_table_inverse, so the decode
/// logic can be checked against this cheaper, order-preserving stand-in. The
/// two real-table proofs below do not use this stub.
const MODEL_BASE: u32 = 0x305;
fn index_model(ch: char) -> Result<u16, ()> {
    let v = u32::from(ch);
    if (MODEL_BASE..MODEL_BASE + N as u32).contains(&v) {
        Ok((v - MODEL_BASE) as u16)
    } else {
        Err(())
    }
}
fn mark_model(i: usize) -> char {
    char::from_u32(MODEL_BASE + i as u32).unwrap()
}

fn mark(index: usize) -> char {
    char::from_u32(diacritics::CODEPOINTS[index]).unwrap()
}

fn colors_any() -> Colors {
    let foreground: u32 = kani::any();
    let underline: u32 = kani::any();
    Colors {
        foreground,
        underline,
    }
}

/// A left neighbour as decode itself can produce it.
fn realistic_left() -> Marker {
    let colors = colors_any();
    kani::assume(colors.foreground <= 0xff_ffff && colors.underline <= 0xff_ffff);
    let row: u16 = kani::any();
    let col: u16 = kani::any();
    kani::assume(row < MAX_VIRTUAL_COLS && col < MAX_VIRTUAL_COLS);
    let hi: u8 = kani::any();
    let content = NonZeroU32::new(colors.foreground | (u32::from(hi) << 24));
    kani::assume(content.is_some());
    Marker {
        content: content.unwrap(),
        placement: NonZeroU32::new(colors.underline),
        row,
        col,
        colors,
    }
}

/// Every content id (32 bits), placement id (24 bits), row and column round-trips.
#[kani::proof]
#[kani::unwind(12)]
fn explicit_marker_roundtrips() {
    let row: usize = kani::any();
    let col: usize = kani::any();
    let hi: u8 = kani::any();
    kani::assume(row < N && col < N);
    let colors = colors_any();
    kani::assume(colors.foreground <= 0xff_ffff && colors.underline <= 0xff_ffff);
    let id = colors.foreground | (u32::from(hi) << 24);
    kani::assume(id != 0);
    let mut text = Text::new();
    for ch in [BASE, mark(row), mark(col), mark(usize::from(hi))] {
        text.push(ch);
    }
    let m = Marker::decode(text.as_str(), colors, None).unwrap();
    assert_eq!(m.content.get(), id);
    assert_eq!(m.placement, NonZeroU32::new(colors.underline));
    assert_eq!((usize::from(m.row), usize::from(m.col)), (row, col));
}

/// No panic for any short sequence of any scalar values, and any accepted
/// marker is in range and carries exactly the colour-coded ids.
#[kani::proof]
#[kani::stub(index, index_model)]
#[kani::unwind(8)]
fn any_sequence_is_safe_and_well_formed() {
    let len: usize = kani::any();
    kani::assume(len <= 5);
    let mut text = Text::new();
    for i in 0..5 {
        if i < len {
            let raw: u32 = kani::any();
            let ch = char::from_u32(raw);
            kani::assume(ch.is_some());
            text.push(ch.unwrap());
        }
    }
    let text = text.as_str();
    let colors = colors_any();
    let left = if kani::any() {
        Some(realistic_left())
    } else {
        None
    };
    if let Some(m) = Marker::decode(text, colors, left) {
        assert!(text.starts_with(BASE));
        assert!(m.row < MAX_VIRTUAL_COLS && m.col < MAX_VIRTUAL_COLS);
        assert_eq!(m.content.get() & 0xff_ffff, colors.foreground);
        assert_eq!(m.placement, NonZeroU32::new(colors.underline));
    }
}

/// The left neighbour changes the result only when its colours are equal and
/// the cell continues it on the same row at the next column.
#[kani::proof]
#[kani::stub(index, index_model)]
#[kani::unwind(8)]
fn inheritance_only_from_equal_contiguous_neighbour() {
    let count: u8 = kani::any();
    kani::assume(count <= 3);
    let a: usize = kani::any();
    let b: usize = kani::any();
    let c: usize = kani::any();
    kani::assume(a < N && b < N && c < N);
    let mut text = Text::new();
    text.push(BASE);
    for (i, index) in [a, b, c].into_iter().enumerate() {
        if i < usize::from(count) {
            text.push(mark_model(index));
        }
    }
    let text = text.as_str();
    let colors = colors_any();
    let left = realistic_left();
    let alone = Marker::decode(text, colors, None);
    let with = Marker::decode(text, colors, Some(left));
    if with != alone {
        assert_eq!(colors, left.colors);
        match with {
            Some(m) => {
                assert_eq!(m.row, left.row);
                assert_eq!(Some(m.col), left.col.checked_add(1));
            }
            // Fail closed: the only way a neighbour removes a marker is that
            // continuing it would run past the last encodable column.
            None => assert_eq!(left.col + 1, MAX_VIRTUAL_COLS),
        }
    }
    if colors != left.colors {
        assert_eq!(with, alone);
    }
}

/// index() is the exact inverse of the table: any scalar maps to i only if
/// it is CODEPOINTS[i], and every entry maps back to its own position.
#[kani::proof]
#[kani::unwind(12)]
fn diacritic_index_is_table_inverse() {
    let i: usize = kani::any();
    kani::assume(i < N);
    assert_eq!(index(mark(i)), Ok(i as u16));
    let raw: u32 = kani::any();
    let ch = char::from_u32(raw);
    kani::assume(ch.is_some());
    if let Ok(j) = index(ch.unwrap()) {
        assert_eq!(diacritics::CODEPOINTS[usize::from(j)], raw);
    }
}

const COLS: usize = 3;
const ROWS: usize = 2;

/// Shape accepts a candidate iff the marked cells are exactly the visible
/// part of one placement rectangle, given the renderer's filter that every
/// marker lies inside the placement size.
#[kani::proof]
#[kani::unwind(10)]
fn rectangle_is_accepted_iff_exactly_filled() {
    let preceding: bool = kani::any();
    let pw: u16 = kani::any();
    let ph: u16 = kani::any();
    kani::assume((1..=3).contains(&pw) && (1..=3).contains(&ph));
    let first = -i32::from(preceding);
    let mut marked = [[false; COLS]; ROWS + 1];
    let mut origin_of = [[(0i32, 0i32); COLS]; ROWS + 1];
    let mut shape = Shape::default();
    for r in 0..=ROWS {
        let y = r as i32 - 1;
        if y < first {
            continue;
        }
        for x in 0..COLS {
            if kani::any() {
                let mr: u16 = kani::any();
                let mc: u16 = kani::any();
                kani::assume(mr < ph && mc < pw);
                let m = Marker {
                    content: NonZeroU32::MIN,
                    placement: None,
                    row: mr,
                    col: mc,
                    colors: Colors {
                        foreground: 1,
                        underline: 0,
                    },
                };
                shape.add((x as i32, y), m);
                marked[r][x] = true;
                origin_of[r][x] = (x as i32 - i32::from(mc), y - i32::from(mr));
            }
        }
    }
    let got = shape.rectangle(COLS as u16, ROWS as u16, preceding, (pw, ph));
    // Specification: one shared origin, and marked == visible ∩ rectangle.
    let mut origin = None;
    let mut same = true;
    for r in 0..=ROWS {
        for x in 0..COLS {
            if marked[r][x] {
                if origin.is_some_and(|o| o != origin_of[r][x]) {
                    same = false;
                }
                origin = Some(origin_of[r][x]);
            }
        }
    }
    let exact = same
        && origin.is_some_and(|(ox, oy)| {
            let mut ok = true;
            for r in 0..=ROWS {
                let y = r as i32 - 1;
                if y < first {
                    continue;
                }
                for x in 0..COLS {
                    let inside = (ox..ox + i32::from(pw)).contains(&(x as i32))
                        && (oy..oy + i32::from(ph)).contains(&y);
                    if inside != marked[r][x] {
                        ok = false;
                    }
                }
            }
            ok
        });
    assert_eq!(got.is_some(), exact);
    if exact {
        assert_eq!(got, origin);
    }
}
