use crate::{KittyKeyboardFlags, Scrollbar, Terminal, selection::SelectionSnapshot, vt};
use std::{marker::PhantomData, ptr::from_mut};

struct Property<T> {
    field: vt::TerminalData::Type,
    output: PhantomData<T>,
}

impl<T: Default> Property<T> {
    /// `T` must match the output type documented for `field` in terminal.h.
    const unsafe fn new(field: vt::TerminalData::Type) -> Self {
        Self {
            field,
            output: PhantomData,
        }
    }

    fn read(&self, terminal: &Terminal) -> (vt::Result::Type, T) {
        let mut value = T::default();
        // SAFETY: The selector fixes its C output type, and the borrowed
        // terminal and result storage remain live for this call.
        let result = unsafe {
            vt::ghostty_terminal_get(terminal.raw(), self.field, from_mut(&mut value).cast())
        };
        (result, value)
    }

    fn required(&self, terminal: &Terminal) -> T {
        let (result, value) = self.read(terminal);
        debug_assert_eq!(result, vt::Result::SUCCESS);
        value
    }
}

// SAFETY: Each type matches the selector's output in Ghostty's C header.
const COLS: Property<u16> = unsafe { Property::new(vt::TerminalData::COLS) };
const ROWS: Property<u16> = unsafe { Property::new(vt::TerminalData::ROWS) };
const CURSOR_X: Property<u16> = unsafe { Property::new(vt::TerminalData::CURSOR_X) };
const CURSOR_Y: Property<u16> = unsafe { Property::new(vt::TerminalData::CURSOR_Y) };
const ACTIVE_SCREEN: Property<vt::TerminalScreen::Type> =
    unsafe { Property::new(vt::TerminalData::ACTIVE_SCREEN) };
const KITTY_KEYBOARD_FLAGS: Property<vt::KittyKeyFlags> =
    unsafe { Property::new(vt::TerminalData::KITTY_KEYBOARD_FLAGS) };
const SCROLLBAR: Property<vt::TerminalScrollbar> =
    unsafe { Property::new(vt::TerminalData::SCROLLBAR) };
const SELECTION: Property<vt::Selection> = unsafe { Property::new(vt::TerminalData::SELECTION) };
const CURSOR_SGR_STYLE: Property<vt::Style> =
    unsafe { Property::new(vt::TerminalData::CURSOR_SGR_STYLE) };

impl Terminal {
    pub fn underline_color_status(&self) -> Option<String> {
        let color = CURSOR_SGR_STYLE.required(self).underline_color;
        match color.kind() {
            vt::StyleColorTag::PALETTE => {
                // SAFETY: The color tag identifies the palette union member.
                let index = unsafe { color.value.palette };
                Some(format!(";58:5:{index}"))
            }
            vt::StyleColorTag::RGB => {
                // SAFETY: The color tag identifies the RGB union member.
                let vt::ColorRgb { r, g, b } = unsafe { color.value.rgb };
                Some(format!(";58:2::{r}:{g}:{b}"))
            }
            _ => None,
        }
    }

    pub fn cols(&self) -> u16 {
        COLS.required(self)
    }

    pub fn rows(&self) -> u16 {
        ROWS.required(self)
    }

    pub fn cursor_position(&self) -> (u16, u16) {
        (CURSOR_X.required(self), CURSOR_Y.required(self))
    }

    pub fn alternate(&self) -> bool {
        ACTIVE_SCREEN.required(self) == vt::TerminalScreen::ALTERNATE
    }

    pub fn kitty_keyboard_flags(&self) -> KittyKeyboardFlags {
        KittyKeyboardFlags(KITTY_KEYBOARD_FLAGS.required(self))
    }

    pub fn scrollbar(&self) -> Scrollbar {
        let vt::TerminalScrollbar { total, offset, len } = SCROLLBAR.required(self);
        Scrollbar { total, offset, len }
    }

    pub fn native_selection(&self) -> Option<SelectionSnapshot<'_>> {
        let (result, selection) = SELECTION.read(self);
        // SAFETY: On success, Ghostty returned endpoints from this screen.
        (result == vt::Result::SUCCESS)
            .then(|| unsafe { SelectionSnapshot::from_native(self, selection) })
    }
}
