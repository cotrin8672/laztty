//! Ask once per SSH attachment. Closing the dialog or failing to create it
//! keeps the terminal usable with remote pages disabled.
use super::dialog::{Header, Item, button, header};
use std::ptr;
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, WPARAM},
    UI::WindowsAndMessaging::{
        DLGITEMTEMPLATE, DialogBoxIndirectParamW, EndDialog, IDCANCEL, IDNO, IDYES, SW_SHOW,
        SetDlgItemTextW, SetWindowTextW, ShowWindow, WM_CLOSE, WM_COMMAND, WM_INITDIALOG, WS_CHILD,
        WS_VISIBLE,
    },
};

const MESSAGE: u16 = 1001;

#[repr(C, align(4))]
struct Template {
    header: Header,
    no: Item<3>,
    yes: Item<4>,
    message: Item<1>,
}

pub(super) fn ask(owner: HWND) -> bool {
    let dialog = Template {
        header: header(3, 300, 108),
        no: button(IDNO as u16, 230, 82, "No", true),
        yes: button(IDYES as u16, 164, 82, "Yes", false),
        message: Item {
            header: DLGITEMTEMPLATE {
                style: WS_CHILD | WS_VISIBLE,
                x: 10,
                y: 10,
                cx: 280,
                cy: 68,
                id: MESSAGE,
                ..Default::default()
            },
            class: [0xffff, 0x82], // STATIC
            text: [0],
            extra_bytes: 0,
        },
    };
    // SAFETY: The aligned template and owner outlive the synchronous dialog.
    let result = unsafe {
        DialogBoxIndirectParamW(
            ptr::null_mut(),
            ptr::from_ref(&dialog).cast(),
            owner,
            Some(procedure),
            0,
        )
    };
    if result == -1 {
        tracing::warn!("SSH WebView consent: {}", std::io::Error::last_os_error());
    }
    result == IDYES as isize
}

unsafe extern "system" fn procedure(window: HWND, msg: u32, wp: WPARAM, _: LPARAM) -> isize {
    // SAFETY: The dialog manager provides a live HWND and both strings are static.
    unsafe {
        let result = match msg {
            WM_INITDIALOG => {
                let text = windows_sys::w!(
                    "Allow this shared SSH session to run HTML and JavaScript in WebView2 on this PC?\r\n\r\nOnly allow a trusted session. This applies to all its shared pages for this attachment. Choose No to continue with the terminal only."
                );
                if SetWindowTextW(window, windows_sys::w!("laztty - SSH WebView")) != 0
                    && SetDlgItemTextW(window, i32::from(MESSAGE), text) != 0
                {
                    // Don't wait for an idle message queue while the window is repainting.
                    ShowWindow(window, SW_SHOW);
                    return 1; // No is the default and the first tab stop.
                }
                IDNO
            }
            WM_COMMAND if wp == IDYES as usize => IDYES,
            WM_COMMAND if wp == IDNO as usize || wp == IDCANCEL as usize => IDNO,
            WM_CLOSE => IDNO,
            _ => return 0,
        };
        EndDialog(window, result as isize);
        1
    }
}
