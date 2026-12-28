//! Convert host coordinates and button state at the Windows attachment boundary.
use super::WebView;
use anyhow::{Result, bail};
use laztty_webview_protocol::{
    Input,
    input::{Button, Modifiers, Pointer},
};
use windows_sys::Win32::{
    System::SystemServices::{MK_CONTROL, MK_LBUTTON, MK_MBUTTON, MK_RBUTTON, MK_SHIFT},
    UI::{
        Controls::WM_MOUSELEAVE,
        WindowsAndMessaging::{
            WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEHWHEEL,
            WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_RBUTTONDOWN, WM_RBUTTONUP,
        },
    },
};

fn pointer(kind: u32, data: u32) -> Result<Pointer> {
    let button = match kind {
        WM_MOUSEMOVE => return Ok(Pointer::Move),
        WM_MOUSELEAVE => return Ok(Pointer::Leave),
        WM_MOUSEHWHEEL => {
            return Ok(Pointer::Wheel {
                x: data.cast_signed(),
                y: 0,
            });
        }
        WM_MOUSEWHEEL => {
            return Ok(Pointer::Wheel {
                x: 0,
                y: data.cast_signed(),
            });
        }
        WM_LBUTTONDOWN | WM_LBUTTONUP => Button::Left,
        WM_MBUTTONDOWN | WM_MBUTTONUP => Button::Middle,
        WM_RBUTTONDOWN | WM_RBUTTONUP => Button::Right,
        _ => bail!("unknown page mouse event {kind}"),
    };
    Ok(Pointer::Button {
        button,
        down: matches!(kind, WM_LBUTTONDOWN | WM_MBUTTONDOWN | WM_RBUTTONDOWN),
    })
}

impl WebView {
    pub(crate) fn mouse(&self, kind: u32, keys: u32, data: u32, x: i32, y: i32) -> Result<()> {
        let event = pointer(kind, data)?;
        // A newly presented frame can remove the placement before the GUI
        // cancels the old page's drag. Clear CEF's button/hover state anyway.
        if self.placement().is_none()
            && !matches!(event, Pointer::Leave | Pointer::Button { down: false, .. })
        {
            return Ok(());
        }
        self.input(Input::Pointer {
            x,
            y,
            event,
            left: keys & MK_LBUTTON != 0,
            middle: keys & MK_MBUTTON != 0,
            right: keys & MK_RBUTTON != 0,
            modifiers: Modifiers {
                control: keys & MK_CONTROL != 0,
                shift: keys & MK_SHIFT != 0,
                ..Modifiers::default()
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wheel_and_release_keep_signed_axes_and_button() {
        assert_eq!(
            pointer(WM_MOUSEHWHEEL, (-30_i32).cast_unsigned()).unwrap(),
            Pointer::Wheel { x: -30, y: 0 }
        );
        assert_eq!(
            pointer(WM_MOUSEWHEEL, 120).unwrap(),
            Pointer::Wheel { x: 0, y: 120 }
        );
        assert_eq!(
            pointer(WM_MBUTTONUP, 0).unwrap(),
            Pointer::Button {
                button: Button::Middle,
                down: false
            }
        );
    }
}
