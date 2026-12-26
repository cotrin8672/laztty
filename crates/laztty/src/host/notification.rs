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

fn wide_text<const N: usize>(text: &str) -> [u16; N] {
    let mut dst = [0; N];
    let mut pos = 0;
    for ch in text.chars() {
        if pos + ch.len_utf16() >= dst.len() {
            break;
        }
        pos += ch.encode_utf16(&mut dst[pos..]).len();
    }
    dst
}

fn notification(hwnd: HWND, title: &str, body: &str) -> NOTIFYICONDATAW {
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
    data.szInfoTitle = wide_text(&heading);
    data.szInfo = wide_text(message);
    data
}

pub(crate) fn show(hwnd: HWND, title: &str, body: &str) {
    let data = notification(hwnd, title, body);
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
    fn native_notification_keeps_plain_text_and_identifies_laztty() {
        fn text(buf: &[u16]) -> String {
            String::from_utf16(buf.split(|&ch| ch == 0).next().unwrap()).unwrap()
        }
        for (title, body, heading, message) in [
            ("", "<done>", "laztty", "<done>"),
            ("完成", "", "laztty", "完成"),
            ("test", "OK", "laztty: test", "OK"),
        ] {
            let data = notification(std::ptr::null_mut(), title, body);
            assert_eq!(text(&{ data.szInfoTitle }), heading);
            assert_eq!(text(&{ data.szInfo }), message);
            assert_eq!(
                data.dwInfoFlags & NIIF_RESPECT_QUIET_TIME,
                NIIF_RESPECT_QUIET_TIME
            );
        }
    }

    #[test]
    fn native_text_never_splits_a_surrogate_or_uses_markup() {
        assert_eq!(wide_text::<5>("<😀>X"), [60, 0xd83d, 0xde00, 62, 0]);
        assert_eq!(wide_text::<3>("X😀"), [88, 0, 0]);
    }
}
