//! The built-in dark colors. The config defaults, the terminal before a
//! config arrives and the placeholder panes all read them from here, so they
//! cannot drift apart.
use crate::Rgb;

// A macro rather than a `const fn`: the values are only ever computed at
// compile time, and a function body would show up as never-run code.
macro_rules! rgb {
    ($n:expr) => {{
        let n: u32 = $n;
        Rgb {
            r: (n >> 16) as u8,
            g: (n >> 8) as u8,
            b: n as u8,
        }
    }};
}

pub const FOREGROUND: Rgb = rgb!(0xffffff);
pub const BACKGROUND: Rgb = rgb!(0x16181a);
/// The 16 ANSI colors: the normal eight, then the bright eight. The bright
/// colors repeat the normal ones except black, which must stay readable.
pub const ANSI: [Rgb; 16] = {
    const NORMAL: [u32; 8] = [
        0x16181a, 0xff6e5e, 0x5eff6c, 0xf1ff5e, 0x5ea1ff, 0xbd5eff, 0x5ef1ff, 0xffffff,
    ];
    let mut ansi = [rgb!(0); 16];
    let mut i = 0;
    while i < 8 {
        ansi[i] = rgb!(NORMAL[i]);
        ansi[i + 8] = rgb!(NORMAL[i]);
        i += 1;
    }
    ansi[8] = rgb!(0x3c4048);
    ansi
};
pub const CURSOR: Rgb = rgb!(0xffffff);
pub const CURSOR_TEXT: Rgb = rgb!(0x16181a);
pub const CURSOR_BORDER: Rgb = rgb!(0xffffff);
pub const SELECTION_FOREGROUND: Rgb = rgb!(0xffffff);
pub const SELECTION_BACKGROUND: Rgb = rgb!(0x3c4048);
pub const SPLIT: Rgb = rgb!(0x7b8496);
pub const COMPOSE_CURSOR: Rgb = rgb!(0xffbd5e);
