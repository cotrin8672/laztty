//! Ask once per SSH attachment. Closing the dialog or failing to create it
//! keeps the terminal usable with remote pages disabled.
use std::{mem, ptr};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, S_OK, WPARAM},
    UI::Controls::{
        TASKDIALOGCONFIG, TDCBF_NO_BUTTON, TDCBF_YES_BUTTON, TDF_ALLOW_DIALOG_CANCELLATION,
        TDF_CALLBACK_TIMER, TDF_POSITION_RELATIVE_TO_WINDOW, TDN_CREATED, TDN_TIMER,
        TaskDialogIndirect,
    },
    UI::WindowsAndMessaging::{IDNO, IDYES, IsWindowVisible, SW_SHOW, ShowWindow},
};

const TITLE: &str = "laztty - SSH WebView";
const MESSAGE: &str = "Allow this shared SSH session to run HTML and JavaScript in WebView2 on this PC?\r\n\r\nOnly allow a trusted session. This applies to all its shared pages for this attachment. Choose No to continue with the terminal only.";

fn approved(hr: i32, button: i32) -> bool {
    hr == S_OK && button == IDYES
}

unsafe extern "system" fn created(hwnd: HWND, msg: u32, _: WPARAM, _: LPARAM, _: isize) -> i32 {
    // Windows can leave or put the DirectUI task dialog back into a hidden
    // state during its modal loop. Show it on creation and recheck on timers,
    // matching Chromium's task dialog workaround.
    if u32::try_from(TDN_CREATED) == Ok(msg) {
        // SAFETY: `hwnd` is the live task dialog passed to the callback.
        unsafe {
            ShowWindow(hwnd, SW_SHOW);
        }
    } else if u32::try_from(TDN_TIMER) == Ok(msg) {
        // SAFETY: `hwnd` is the live task dialog passed to the callback.
        unsafe {
            if IsWindowVisible(hwnd) == 0 {
                ShowWindow(hwnd, SW_SHOW);
            }
        }
    }
    S_OK
}

pub(super) fn ask(owner: HWND) -> bool {
    let title: Vec<u16> = TITLE.encode_utf16().chain(Some(0)).collect();
    let message: Vec<u16> = MESSAGE.encode_utf16().chain(Some(0)).collect();
    // SAFETY: TASKDIALOGCONFIG is packed; zeroing initializes all padding and
    // unions. Every populated pointer refers to a live null-terminated string.
    let mut config: TASKDIALOGCONFIG = unsafe { mem::zeroed() };
    config.cbSize = mem::size_of::<TASKDIALOGCONFIG>() as u32;
    config.hwndParent = owner;
    config.dwFlags = TDF_ALLOW_DIALOG_CANCELLATION
        | TDF_POSITION_RELATIVE_TO_WINDOW
        | TDF_CALLBACK_TIMER;
    config.pfCallback = Some(created);
    config.dwCommonButtons = TDCBF_YES_BUTTON | TDCBF_NO_BUTTON;
    config.pszWindowTitle = title.as_ptr();
    config.pszContent = message.as_ptr();
    config.nDefaultButton = IDNO;
    let mut button = IDNO;
    // SAFETY: The synchronous call reads config and its strings only while
    // they are alive; optional out-parameters are null except the button ID.
    let hr = unsafe { TaskDialogIndirect(&config, &mut button, ptr::null_mut(), ptr::null_mut()) };
    if hr != S_OK {
        tracing::warn!("SSH WebView consent failed: HRESULT {hr:#010x}");
    }
    approved(hr, button)
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::UI::WindowsAndMessaging::IDCANCEL;

    #[test]
    fn only_yes_with_success_approves() {
        assert!(approved(S_OK, IDYES));
        assert!(!approved(S_OK, IDNO));
        assert!(!approved(S_OK, IDCANCEL));
        assert!(!approved(S_OK, 0));
        assert!(!approved(-1, IDYES));
    }
}
