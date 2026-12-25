//! A native Windows notification without registering an app ID or running a shell.
use windows_sys::Win32::{
    Foundation::HWND,
    UI::{Shell::*, WindowsAndMessaging::WM_APP},
};

pub(crate) const CALLBACK: u32 = WM_APP + 9;

fn icon(hwnd: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        ..Default::default()
    }
}

fn wide_text(dst: &mut [u16], text: &str) {
    let mut pos = 0;
    for ch in text.chars() {
        if pos + ch.len_utf16() >= dst.len() {
            break;
        }
        pos += ch.encode_utf16(&mut dst[pos..]).len();
    }
    dst[pos] = 0;
}

pub(crate) fn show(hwnd: HWND, title: &str, body: &str) {
    let mut data = icon(hwnd);
    data.uFlags = NIF_INFO | NIF_MESSAGE | NIF_REALTIME;
    data.uCallbackMessage = CALLBACK;
    data.dwInfoFlags = NIIF_INFO | NIIF_RESPECT_QUIET_TIME;
    let (heading, message) = if title.is_empty() || body.is_empty() {
        (
            "laztty".to_owned(),
            if body.is_empty() { title } else { body },
        )
    } else {
        (format!("laztty: {title}"), body)
    };
    wide_text(&mut data.szInfoTitle, &heading);
    wide_text(&mut data.szInfo, message);
    // SAFETY: The notification data contains bounded, terminated inline strings
    // and the HWND belongs to the GUI thread invoking this function.
    let submitted = unsafe {
        Shell_NotifyIconW(NIM_MODIFY, &data) != 0 || Shell_NotifyIconW(NIM_ADD, &data) != 0
    };
    tracing::debug!(target: "laztty::desktop_notification", submitted, "submitted to Windows");
}

pub(crate) fn remove(hwnd: HWND) {
    // SAFETY: This removes only our (HWND, id) notification area entry.
    unsafe {
        Shell_NotifyIconW(NIM_DELETE, &icon(hwnd));
    }
}

pub(crate) fn callback(hwnd: HWND, event: u32) {
    tracing::debug!(target: "laztty::desktop_notification", event, "Windows notification callback");
    if matches!(
        event,
        NIN_BALLOONHIDE | NIN_BALLOONTIMEOUT | NIN_BALLOONUSERCLICK
    ) {
        remove(hwnd);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn native_text_never_splits_a_surrogate_or_uses_markup() {
        let mut dst = [0xffff; 5];
        wide_text(&mut dst, "<😀>X");
        assert_eq!(&dst, &[60, 0xd83d, 0xde00, 62, 0]);
        wide_text(&mut dst[..3], "X😀");
        assert_eq!(&dst[..2], &[88, 0]);
    }
}
