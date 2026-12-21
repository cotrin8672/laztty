use anyhow::{Context, Result, ensure};
pub(super) const MAX_EVENT: usize = 64 * 1024;
use serde_json::Value;
use webview2_com::{
    CoTaskMemPWSTR, Microsoft::Web::WebView2::Win32::ICoreWebView2WebMessageReceivedEventArgs,
};
use windows::core::PWSTR;

fn read_com_text<T>(
    read: impl FnOnce(&mut PWSTR) -> windows::core::Result<()>,
    decode: impl FnOnce(&CoTaskMemPWSTR<'_>) -> T,
) -> windows::core::Result<T> {
    let mut raw = PWSTR::null();
    let status = read(&mut raw);
    let text = CoTaskMemPWSTR::from(raw);
    status?;
    Ok(decode(&text))
}

pub(super) fn read_string(
    read: impl FnOnce(&mut PWSTR) -> windows::core::Result<()>,
) -> windows::core::Result<String> {
    read_com_text(read, |text| text.to_string())
}

fn read_web_message<T>(
    args: &ICoreWebView2WebMessageReceivedEventArgs,
    decode: impl FnOnce(Option<&[u16]>) -> T,
) -> windows::core::Result<T> {
    read_com_text(
        |raw| {
            // SAFETY: `args` is a live COM event-args pointer and `raw` is a valid out-pointer.
            unsafe { args.WebMessageAsJson(raw) }
        },
        |text| {
            let text = text.as_ref();
            let text = text.as_pcwstr();
            decode((!text.is_null()).then(|| {
                // SAFETY: `text` is a valid null-terminated COM string owned by `read_com_text` during decoding.
                unsafe { text.as_wide() }
            }))
        },
    )
}

pub(super) fn read_json_text(
    args: &ICoreWebView2WebMessageReceivedEventArgs,
    max_units: usize,
) -> windows::core::Result<Option<String>> {
    read_web_message(args, |wide| {
        let wide = wide.filter(|wide| wide.len() <= max_units)?;
        String::from_utf16(wide).ok()
    })
}

pub(super) fn read_shortcut(args: &ICoreWebView2WebMessageReceivedEventArgs) -> Result<Value> {
    read_web_message(args, |wide| {
        decode_shortcut_message(wide.context("WebView2 shortcut submitted no JSON")?)
    })
    .context("read WebView2 shortcut message")?
}

pub(super) fn decode_shortcut_message(wide: &[u16]) -> Result<Value> {
    // UTF-8 is at least as long as UTF-16 measured in code units.
    ensure!(
        wide.len() <= MAX_EVENT,
        "message JSON exceeds {MAX_EVENT} bytes"
    );
    let json = String::from_utf16(wide).context("message JSON contains invalid Unicode")?;
    ensure!(
        json.len() <= MAX_EVENT,
        "message JSON exceeds {MAX_EVENT} bytes"
    );
    serde_json::from_str(&json).context("invalid shortcut message JSON")
}
