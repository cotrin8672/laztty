use windows_sys::Win32::UI::WindowsAndMessaging::{
    BS_DEFPUSHBUTTON, DLGITEMTEMPLATE, DLGTEMPLATE, DS_CENTER, DS_MODALFRAME, DS_SETFONT,
    WS_CAPTION, WS_CHILD, WS_SYSMENU, WS_TABSTOP, WS_VISIBLE,
};

#[repr(C, align(4))]
pub(super) struct Header {
    pub(super) native: DLGTEMPLATE,
    menu_class_title: [u16; 3],
    points: u16,
    font: [u16; 9],
}

pub(super) fn header(cdit: u16, cx: i16, cy: i16) -> Header {
    Header {
        native: DLGTEMPLATE {
            style: WS_CAPTION | WS_SYSMENU | (DS_CENTER | DS_MODALFRAME | DS_SETFONT) as u32,
            cdit,
            cx,
            cy,
            ..Default::default()
        },
        menu_class_title: [0; 3],
        points: 9,
        font: wide("Segoe UI"),
    }
}

// Standard Win32 in-memory dialog templates align every item on a DWORD.
#[repr(C, align(4))]
pub(super) struct Item<const N: usize> {
    pub(super) header: DLGITEMTEMPLATE,
    pub(super) class: [u16; 2],
    pub(super) text: [u16; N],
    pub(super) extra_bytes: u16,
}

fn wide<const N: usize>(s: &str) -> [u16; N] {
    let mut value = [0; N];
    for (slot, unit) in value[..N - 1].iter_mut().zip(s.encode_utf16()) {
        *slot = unit;
    }
    value
}

pub(super) fn button<const N: usize>(
    id: u16,
    x: i16,
    y: i16,
    text: &str,
    default: bool,
) -> Item<N> {
    Item {
        header: DLGITEMTEMPLATE {
            style: WS_CHILD
                | WS_VISIBLE
                | WS_TABSTOP
                | if default { BS_DEFPUSHBUTTON as u32 } else { 0 },
            x,
            y,
            cx: 60,
            cy: 16,
            id,
            ..Default::default()
        },
        class: [0xffff, 0x80],
        text: wide(text),
        extra_bytes: 0,
    }
}
