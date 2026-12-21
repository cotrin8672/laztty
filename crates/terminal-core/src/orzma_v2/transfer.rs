//! Assemble at most one bounded transfer; callers alone publish completed data.
use super::wire::{Code, Format, Quiet, Transfer};
use base64::{Engine, engine::general_purpose::STANDARD};
use flate2::{Decompress, FlushDecompress, Status};
use std::time::{Duration, Instant};

pub(super) const MAX_DOCUMENT: usize = 4 * 1024 * 1024;
const IDLE_LIMIT: Duration = Duration::from_secs(10);
const TOTAL_LIMIT: Duration = Duration::from_secs(60);

#[derive(Debug)]
pub(super) struct Complete {
    pub(super) request: Transfer,
    pub(super) quiet: Quiet,
    pub(super) text: String,
}

#[derive(Debug)]
pub(super) struct Failure {
    pub(super) request: Option<Transfer>,
    pub(super) quiet: Quiet,
    pub(super) code: Code,
}

#[derive(Default)]
pub(super) struct Upload(Option<Pending>);

struct Pending {
    request: Transfer,
    quiet: Quiet,
    data: Vec<u8>,
    start: Instant,
    last: Instant,
}

impl Upload {
    pub(super) fn start(
        &mut self,
        request: Transfer,
        quiet: Quiet,
        more: bool,
        bytes: &[u8],
        now: Instant,
    ) -> Result<Option<Complete>, Failure> {
        self.expire(now);
        if self.0.is_some() {
            return Err(Failure {
                request: Some(request),
                quiet,
                code: Code::Busy,
            });
        }
        self.add(
            Pending {
                request,
                quiet,
                data: Vec::new(),
                start: now,
                last: now,
            },
            more,
            bytes,
            now,
        )
    }

    pub(super) fn next(
        &mut self,
        quiet: Option<Quiet>,
        more: bool,
        bytes: &[u8],
        now: Instant,
    ) -> Result<Option<Complete>, Failure> {
        self.expire(now);
        let Some(mut pending) = self.0.take() else {
            return Err(Failure {
                request: None,
                quiet: Quiet::All,
                code: Code::NotFound,
            });
        };
        if let Some(quiet) = quiet {
            pending.quiet = quiet;
        }
        self.add(pending, more, bytes, now)
    }

    pub(super) fn abort(&mut self) {
        self.0 = None;
    }

    pub(super) fn deadline(&self) -> Option<Instant> {
        self.0
            .as_ref()
            .map(|pending| (pending.last + IDLE_LIMIT).min(pending.start + TOTAL_LIMIT))
    }

    pub(super) fn expire(&mut self, now: Instant) {
        if self.deadline().is_some_and(|deadline| now >= deadline) {
            self.abort();
        }
    }

    fn add(
        &mut self,
        mut pending: Pending,
        more: bool,
        bytes: &[u8],
        now: Instant,
    ) -> Result<Option<Complete>, Failure> {
        let request = pending.request;
        let quiet = pending.quiet;
        let fail = |code| Failure {
            request: Some(request),
            quiet,
            code,
        };
        if matches!(request.reference, super::wire::Ref::Number(_)) && !quiet.allows(true) {
            return Err(fail(Code::Invalid));
        }
        append(&mut pending.data, more, bytes).map_err(fail)?;
        if more {
            pending.last = now;
            self.0 = Some(pending);
            return Ok(None);
        }
        let text = document(request.format, request.compressed, pending.data).map_err(fail)?;
        Ok(Some(Complete {
            request,
            quiet,
            text,
        }))
    }
}

fn append(data: &mut Vec<u8>, more: bool, bytes: &[u8]) -> Result<(), Code> {
    if bytes.len() > super::wire::MAX_CHUNK || (more && (bytes.is_empty() || bytes.contains(&b'=')))
    {
        return Err(Code::Invalid);
    }
    if !bytes.len().is_multiple_of(4) {
        return Err(Code::Invalid);
    }
    // One transient decoded chunk, not another buffer for the whole document.
    let decoded = STANDARD.decode(bytes).map_err(|_| Code::Invalid)?;
    if data.len().saturating_add(decoded.len()) > MAX_DOCUMENT {
        return Err(Code::Full);
    }
    data.extend_from_slice(&decoded);
    Ok(())
}

pub(super) fn document(format: Format, compressed: bool, bytes: Vec<u8>) -> Result<String, Code> {
    let bytes = if compressed { inflate(&bytes)? } else { bytes };
    let text = String::from_utf8(bytes).map_err(|_| Code::Invalid)?;
    if text.trim().is_empty() || text.contains('\0') {
        return Err(Code::Invalid);
    }
    // SVG is still served with its own MIME by the offline document loader.
    if matches!(format, Format::Svg)
        && !text
            .trim_start_matches('\u{feff}')
            .trim_start()
            .starts_with('<')
    {
        return Err(Code::Invalid);
    }
    Ok(text)
}

fn inflate(data: &[u8]) -> Result<Vec<u8>, Code> {
    let mut stream = Decompress::new(true);
    let mut result = Vec::new();
    let mut buffer = [0; 16 * 1024];
    let mut offset = 0;
    loop {
        let previous = stream.total_out();
        let status = stream
            .decompress(
                data.get(offset..).ok_or(Code::Invalid)?,
                &mut buffer,
                FlushDecompress::None,
            )
            .map_err(|_| Code::Invalid)?;
        let next = usize::try_from(stream.total_in()).map_err(|_| Code::Invalid)?;
        let written = usize::try_from(stream.total_out() - previous).map_err(|_| Code::Full)?;
        if result.len().saturating_add(written) > MAX_DOCUMENT {
            return Err(Code::Full);
        }
        result.extend_from_slice(buffer.get(..written).ok_or(Code::Invalid)?);
        if status == Status::StreamEnd {
            return (next == data.len()).then_some(result).ok_or(Code::Invalid);
        }
        if stalled(offset, next, written) {
            return Err(Code::Invalid);
        }
        offset = next;
    }
}

fn stalled(offset: usize, next: usize, written: usize) -> bool {
    next == offset && written == 0
}

#[cfg(test)]
mod tests;
