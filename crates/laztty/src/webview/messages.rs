use webview2_com::CoTaskMemPWSTR;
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
