use base64::{Engine as _, engine::general_purpose::STANDARD};
pub use laztty_display::UserVars;

pub(super) fn parse(field: &[u8]) -> Option<(String, String)> {
    let field = std::str::from_utf8(field)
        .ok()?
        .strip_prefix("SetUserVar=")?;
    let (name, encoded) = field.split_once('=')?;
    if !UserVars::valid_name(name) || encoded.len() > UserVars::MAX_VALUE.div_ceil(3) * 4 {
        return None;
    }
    let value = String::from_utf8(STANDARD.decode(encoded).ok()?).ok()?;
    (value.len() <= UserVars::MAX_VALUE).then(|| (name.to_owned(), value))
}
