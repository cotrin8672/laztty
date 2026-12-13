//! Program Resume Protocol rev 0.6. The terminal core bounds the frame and strips
//! the OSC prefix and terminator. Keep the remaining bytes intact through MAC verification.
use std::{
    collections::HashMap,
    path::{Component, Path, Prefix},
};

use base64::{
    Engine as _,
    engine::general_purpose::{STANDARD, STANDARD_NO_PAD},
};
use constant_time_eq::constant_time_eq_32;
use data_encoding::HEXLOWER;
use sha2::{Digest, Sha256};

#[cfg(test)]
mod tests;

pub(super) enum Outcome {
    Ignore,
    Reject(Option<u32>, u64),
    Clear(u32, u64),
    Report(Verified),
}

pub(super) struct Verified {
    pub(super) pid: u32,
    pub(super) time: u64,
    pub(super) argv: Vec<String>,
    pub(super) cwd: Option<String>,
}

pub(super) struct Authenticated(Vec<u8>);

pub(super) fn verify(
    body: &Authenticated,
    received_at: u64,
    last_accepted: impl Fn(u32) -> Option<u64>,
) -> Outcome {
    let unsigned = &body.0;
    // Only authenticated, fresh input may invalidate an existing record. Scan
    // byte fields first so even malformed UTF-8 elsewhere respects that order.
    let Some(time) = number(unsigned, b"time=") else {
        return Outcome::Ignore;
    };
    let pid = number(unsigned, b"pid=").and_then(|v| u32::try_from(v).ok());
    if time.abs_diff(received_at) > 60
        || pid.and_then(last_accepted).is_some_and(|last| time < last)
    {
        return Outcome::Ignore;
    }
    pid.and_then(|pid| parse(unsigned, pid, time))
        .unwrap_or(Outcome::Reject(pid, time))
}

pub(super) fn authenticate(mut body: Vec<u8>, token: &[u8]) -> Option<Authenticated> {
    if token.is_empty() {
        return None;
    }
    let (unsigned, suffix) = body.split_at(body.len().checked_sub(b":mac=".len() + 64)?);
    let mut mac = [0; 32];
    HEXLOWER
        .decode_mut(suffix.strip_prefix(b":mac=")?, &mut mac)
        .ok()?;
    let digest = Sha256::new()
        .chain_update(unsigned)
        .chain_update(b":")
        .chain_update(token)
        .finalize();
    if !constant_time_eq_32(&mac, &digest.into()) {
        return None;
    }
    body.truncate(unsigned.len());
    Some(Authenticated(body))
}

fn number(body: &[u8], prefix: &[u8]) -> Option<u64> {
    let mut values = body
        .split(|&b| b == b':')
        .filter_map(|pair| pair.strip_prefix(prefix));
    let value = values.next()?;
    if values.next().is_some() || !matches!(value.first(), Some(b'1'..=b'9')) {
        return None;
    }
    str::from_utf8(value).ok()?.parse().ok()
}

fn parse(body: &[u8], pid: u32, time: u64) -> Option<Outcome> {
    let mut fields = HashMap::new();
    for pair in str::from_utf8(body).ok()?.split(':') {
        let (key, value) = pair.split_once('=')?;
        if key.is_empty()
            || key == "mac"
            || !key.bytes().all(|b| b.is_ascii_lowercase())
            || !value
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_.,+/=-".contains(&b))
            || fields.insert(key, value).is_some()
        {
            return None;
        }
    }
    if let Some(need) = fields.get("need")
        && !need.split(',').all(|key| {
            matches!(
                key,
                "pid" | "time" | "mac" | "argv" | "cwd" | "clear" | "need"
            )
        })
    {
        return None;
    }
    let cwd = match fields.get("cwd") {
        Some(value) => Some(decode(value).filter(|s| absolute(s))?),
        None => None,
    };
    match (fields.get("clear").copied(), fields.get("argv")) {
        (Some("1"), None) => Some(Outcome::Clear(pid, time)),
        (None, Some(value)) => {
            let mut argv = Vec::new();
            for arg in value.split(',') {
                if argv.len() == 64 {
                    return None;
                }
                argv.push(decode(arg)?);
            }
            argv.first().filter(|s| program(s))?;
            Some(Outcome::Report(Verified {
                pid,
                time,
                argv,
                cwd,
            }))
        }
        _ => None,
    }
}

fn decode(encoded: &str) -> Option<String> {
    let engine = if encoded.ends_with('=') {
        STANDARD
    } else {
        STANDARD_NO_PAD
    };
    let text = String::from_utf8(engine.decode(encoded).ok()?).ok()?;
    (!text.chars().any(char::is_control)).then_some(text)
}

fn program(name: &str) -> bool {
    absolute(name)
        || (!matches!(name, "" | "." | "..")
            && !name.starts_with('-')
            && !name.contains(['/', '\\', ':']))
}

fn absolute(value: &str) -> bool {
    let path = Path::new(value);
    let Some(Component::Prefix(prefix)) = path.components().next() else {
        return false;
    };
    match prefix.kind() {
        Prefix::Disk(_) => path.is_absolute(),
        Prefix::UNC(server, share) => {
            !server.is_empty() && server != "?" && server != "." && !share.is_empty()
        }
        _ => false,
    }
}
