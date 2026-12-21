//! Socket-independent Orzma APC envelope. Transport framing still owns ST.
use std::{collections::BTreeMap, num::NonZeroU32};

pub(super) const MAX_CHUNK: usize = 4096;
pub(super) const MAX_HEADER: usize = 256;
pub(crate) const MAX_APC: usize = 1 + MAX_HEADER + 1 + MAX_CHUNK;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Code {
    Invalid,
    Unsupported,
    NotFound,
    Full,
    Busy,
    Denied,
}

impl Code {
    pub(super) fn ascii(self) -> &'static str {
        match self {
            Self::Invalid => "EINVAL",
            Self::Unsupported => "ENOTSUP",
            Self::NotFound => "ENOENT",
            Self::Full => "ENOSPC",
            Self::Busy => "EBUSY",
            Self::Denied => "EACCES",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Quiet {
    None,
    Errors,
    All,
}

impl Quiet {
    pub(super) fn allows(self, success: bool) -> bool {
        match self {
            Self::None => true,
            Self::Errors => !success,
            Self::All => false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Ref {
    Id(NonZeroU32),
    Number(NonZeroU32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Format {
    Html,
    Svg,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Anchor {
    Virtual,
    Cursor {
        advance: bool,
    },
    Viewport,
    Relative {
        id: NonZeroU32,
        placement: NonZeroU32,
        x: i16,
        y: i16,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Placement {
    pub(super) id: Option<NonZeroU32>,
    pub(crate) cols: u16,
    pub(crate) rows: u16,
    pub(crate) anchor: Anchor,
    pub(crate) offset: (u16, u16),
    pub(crate) z: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Transfer {
    pub(super) reference: Ref,
    pub(super) format: Format,
    pub(super) compressed: bool,
    pub(super) placement: Option<Placement>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Query {
    pub(super) id: NonZeroU32,
    pub(super) action: Option<u8>,
    pub(super) stationary: bool,
    pub(super) virtual_placement: bool,
    pub(super) compressed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Delete {
    pub(super) target: Option<Ref>,
    pub(super) placement: Option<NonZeroU32>,
    pub(super) release: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Operation<'a> {
    Query(Query, &'a [u8]),
    Transfer(Transfer, bool, &'a [u8]),
    Continue(bool, &'a [u8]),
    Place(Ref, Placement),
    Delete(Delete),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Frame<'a> {
    pub(super) operation: Operation<'a>,
    // An omitted q on continuations inherits the earlier setting.
    pub(super) quiet: Option<Quiet>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Rejected {
    pub(super) code: Code,
    pub(super) reference: Option<Ref>,
    pub(super) quiet: Quiet,
}

type Fields<'a> = BTreeMap<&'a str, &'a str>;

pub(super) fn parse(payload: &[u8]) -> Result<Frame<'_>, Rejected> {
    let (controls, data) = split(payload).map_err(|code| Rejected {
        code,
        reference: None,
        quiet: Quiet::All,
    })?;
    let mut fields = controls;
    let (quiet, valid_quiet) = take_quiet(&mut fields);
    let reference = peek_ref(&fields);
    let reject = |code| Rejected {
        code,
        reference,
        quiet: quiet.unwrap_or(Quiet::None),
    };
    if !valid_quiet {
        return Err(reject(Code::Invalid));
    }
    let operation = operation(&mut fields, quiet, data).map_err(reject)?;
    if !fields.is_empty() {
        return Err(reject(Code::Invalid));
    }
    Ok(Frame { operation, quiet })
}

fn split(payload: &[u8]) -> Result<(Fields<'_>, &[u8]), Code> {
    let mut parts = payload
        .strip_prefix(b"O")
        .ok_or(Code::Invalid)?
        .splitn(2, |byte| *byte == b';');
    let header = parts.next().ok_or(Code::Invalid)?;
    let bytes = parts.next().unwrap_or_default();
    if header.len() > MAX_HEADER || bytes.len() > MAX_CHUNK {
        return Err(Code::Full);
    }
    if !header.starts_with(b"a=") && !header.starts_with(b"m=") {
        return Err(Code::Invalid);
    }
    let header = std::str::from_utf8(header).map_err(|_| Code::Invalid)?;
    let mut result = Fields::new();
    for pair in header.split(',') {
        let (key, value) = pair.split_once('=').ok_or(Code::Invalid)?;
        if key.is_empty() || value.is_empty() || result.insert(key, value).is_some() {
            return Err(Code::Invalid);
        }
    }
    // An action is never accepted late in a continuation.
    if header.starts_with("m=") && result.contains_key("a") {
        return Err(Code::Invalid);
    }
    Ok((result, bytes))
}

fn take_quiet(fields: &mut Fields<'_>) -> (Option<Quiet>, bool) {
    match fields.remove("q") {
        None => (None, true),
        Some("0") => (Some(Quiet::None), true),
        Some("1") => (Some(Quiet::Errors), true),
        Some("2") => (Some(Quiet::All), true),
        _ => (Some(Quiet::All), false),
    }
}

fn operation<'a>(
    fields: &mut Fields<'_>,
    quiet: Option<Quiet>,
    data: &'a [u8],
) -> Result<Operation<'a>, Code> {
    match fields.remove("a") {
        Some("q") => query(fields, data),
        Some("t") => transfer(fields, quiet, data, false),
        Some("T") => transfer(fields, quiet, data, true),
        Some("p") if data.is_empty() => Ok(Operation::Place(
            take_ref(fields)?.ok_or(Code::Invalid)?,
            placement(fields)?,
        )),
        Some("d") if data.is_empty() => Ok(Operation::Delete(delete(fields)?)),
        None => Ok(Operation::Continue(required_flag(fields, "m")?, data)),
        Some("e") => Err(Code::Unsupported), // Reserved; no event in this version.
        Some("p" | "d") => Err(Code::Invalid),
        _ => Err(Code::Unsupported),
    }
}

fn query<'a>(fields: &mut Fields<'_>, data: &'a [u8]) -> Result<Operation<'a>, Code> {
    let id = required_number(fields, "i")?;
    let action = match fields.remove("e") {
        None => None,
        Some(value) if value.len() == 1 && value.as_bytes()[0].is_ascii_alphabetic() => {
            Some(value.as_bytes()[0])
        }
        _ => return Err(Code::Invalid),
    };
    let virtual_placement = flag(fields, "U")?.unwrap_or(false);
    let stationary = flag(fields, "C")?.unwrap_or(false);
    let compressed = compression(fields)?;
    medium(fields)?;
    Ok(Operation::Query(
        Query {
            id,
            action,
            stationary,
            virtual_placement,
            compressed,
        },
        data,
    ))
}

fn transfer<'a>(
    fields: &mut Fields<'_>,
    quiet: Option<Quiet>,
    data: &'a [u8],
    place: bool,
) -> Result<Operation<'a>, Code> {
    let reference = take_ref(fields)?.ok_or(Code::Invalid)?;
    if matches!(reference, Ref::Number(_)) && !quiet.unwrap_or(Quiet::None).allows(true) {
        return Err(Code::Invalid);
    }
    medium(fields)?;
    let format = match fields.remove("orz_fmt") {
        None | Some("html") => Format::Html,
        Some("svg") => Format::Svg,
        _ => return Err(Code::Unsupported),
    };
    let compressed = compression(fields)?;
    let more = flag(fields, "m")?.unwrap_or(false);
    let placement = place.then(|| placement(fields)).transpose()?;
    Ok(Operation::Transfer(
        Transfer {
            reference,
            format,
            compressed,
            placement,
        },
        more,
        data,
    ))
}

fn medium(fields: &mut Fields<'_>) -> Result<(), Code> {
    match fields.remove("t") {
        None | Some("d") => Ok(()),
        _ => Err(Code::Unsupported),
    }
}

fn compression(fields: &mut Fields<'_>) -> Result<bool, Code> {
    match fields.remove("o") {
        None => Ok(false),
        Some("z") => Ok(true),
        _ => Err(Code::Unsupported),
    }
}

fn placement(fields: &mut Fields<'_>) -> Result<Placement, Code> {
    let id = optional_number::<u32>(fields, "p")?.and_then(NonZeroU32::new);
    let virtual_placement = flag(fields, "U")?.unwrap_or(false);
    let max_cols = if virtual_placement {
        super::placeholder::MAX_VIRTUAL_COLS
    } else {
        400
    };
    let cols = dimension(fields, "c", max_cols)?;
    let rows = dimension(fields, "r", 200)?;
    let x = optional_number(fields, "X")?.unwrap_or(0);
    let y = optional_number(fields, "Y")?.unwrap_or(0);
    let z = signed(fields, "z")?.unwrap_or(-1);
    if z >= 0 {
        return Err(Code::Denied);
    }
    let anchor = if virtual_placement {
        if id.is_some_and(|id| id.get() > 0xff_ffff) {
            return Err(Code::Invalid);
        }
        // Virtual views use the exact placeholder-cell rectangle as their
        // clip and hit region, so an extra pixel transform is not supported.
        if x != 0 || y != 0 {
            return Err(Code::Unsupported);
        }
        let _cursor = flag(fields, "C")?;
        Anchor::Virtual
    } else {
        anchor(fields)?
    };
    Ok(Placement {
        id,
        cols,
        rows,
        anchor,
        offset: (x, y),
        z,
    })
}

fn anchor(fields: &mut Fields<'_>) -> Result<Anchor, Code> {
    let advance = !flag(fields, "C")?.unwrap_or(false);
    let viewport = flag(fields, "orz_vp")?.unwrap_or(false);
    let parent = optional_number(fields, "P")?;
    match (viewport, parent) {
        (false, Some(id)) => Ok(Anchor::Relative {
            id,
            placement: required_number(fields, "Q")?,
            x: signed(fields, "H")?.unwrap_or(0),
            y: signed(fields, "V")?.unwrap_or(0),
        }),
        (true, None) => Ok(Anchor::Viewport),
        (false, None) => Ok(Anchor::Cursor { advance }),
        (true, Some(_)) => Err(Code::Invalid),
    }
}

fn delete(fields: &mut Fields<'_>) -> Result<Delete, Code> {
    let kind = fields.remove("d").unwrap_or("a");
    let target = match kind {
        "a" | "A" => None,
        "i" | "I" => Some(Ref::Id(required_number(fields, "i")?)),
        "n" | "N" => Some(Ref::Number(required_number(fields, "I")?)),
        _ => return Err(Code::Unsupported),
    };
    let placement = if target.is_some() {
        optional_number(fields, "p")?
    } else {
        None
    };
    Ok(Delete {
        target,
        placement,
        release: kind.as_bytes()[0].is_ascii_uppercase(),
    })
}

fn peek_ref(fields: &Fields<'_>) -> Option<Ref> {
    match (fields.get("i"), fields.get("I")) {
        (Some(id), None) => number(id).ok().map(Ref::Id),
        (None, Some(id)) => number(id).ok().map(Ref::Number),
        _ => None,
    }
}

fn take_ref(fields: &mut Fields<'_>) -> Result<Option<Ref>, Code> {
    match (optional_number(fields, "i")?, optional_number(fields, "I")?) {
        (Some(id), None) => Ok(Some(Ref::Id(id))),
        (None, Some(id)) => Ok(Some(Ref::Number(id))),
        (None, None) => Ok(None),
        _ => Err(Code::Invalid),
    }
}

fn dimension(fields: &mut Fields<'_>, key: &str, maximum: u16) -> Result<u16, Code> {
    let value = required_number(fields, key)?;
    (1..=maximum)
        .contains(&value)
        .then_some(value)
        .ok_or(Code::Invalid)
}

fn number<T: std::str::FromStr>(value: &str) -> Result<T, Code> {
    if !value.as_bytes().iter().all(u8::is_ascii_digit) {
        return Err(Code::Invalid);
    }
    value.parse().map_err(|_| Code::Invalid)
}

fn signed<T: std::str::FromStr>(fields: &mut Fields<'_>, key: &str) -> Result<Option<T>, Code> {
    fields
        .remove(key)
        .map(|value| {
            if !value
                .strip_prefix('-')
                .unwrap_or(value)
                .as_bytes()
                .iter()
                .all(u8::is_ascii_digit)
            {
                return Err(Code::Invalid);
            }
            value.parse().map_err(|_| Code::Invalid)
        })
        .transpose()
}

fn optional_number<T: std::str::FromStr>(
    fields: &mut Fields<'_>,
    key: &str,
) -> Result<Option<T>, Code> {
    fields.remove(key).map(number).transpose()
}

fn required_number<T: std::str::FromStr>(fields: &mut Fields<'_>, key: &str) -> Result<T, Code> {
    optional_number(fields, key)?.ok_or(Code::Invalid)
}

fn flag(fields: &mut Fields<'_>, key: &str) -> Result<Option<bool>, Code> {
    match fields.remove(key) {
        None => Ok(None),
        Some("0") => Ok(Some(false)),
        Some("1") => Ok(Some(true)),
        _ => Err(Code::Invalid),
    }
}

fn required_flag(fields: &mut Fields<'_>, key: &str) -> Result<bool, Code> {
    flag(fields, key)?.ok_or(Code::Invalid)
}

#[cfg(test)]
mod tests;
