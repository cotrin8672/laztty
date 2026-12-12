//! Temporary ConPTY stall diagnostics. Not for merge.
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

pub static READ_BYTES: AtomicU64 = AtomicU64::new(0);
pub static PARSED_BYTES: AtomicU64 = AtomicU64::new(0);
pub static WRITTEN_BYTES: AtomicU64 = AtomicU64::new(0);
pub static READER_SENDING: AtomicBool = AtomicBool::new(false);
pub static READER_READING: AtomicBool = AtomicBool::new(false);
pub static WRITER_WRITING: AtomicBool = AtomicBool::new(false);
pub static PTY_RESIZING: AtomicBool = AtomicBool::new(false);
pub static LAST_RESIZE_US: AtomicU64 = AtomicU64::new(0);
static TAIL: Mutex<Vec<u8>> = Mutex::new(Vec::new());
static WRITES: Mutex<Vec<String>> = Mutex::new(Vec::new());

pub(crate) fn read(bytes: &[u8]) {
    READ_BYTES.fetch_add(bytes.len() as u64, Relaxed);
    let mut tail = TAIL.lock().unwrap_or_else(|e| e.into_inner());
    tail.extend_from_slice(bytes);
    let excess = tail.len().saturating_sub(600);
    tail.drain(..excess);
}

pub(crate) fn wrote(bytes: &[u8]) {
    WRITTEN_BYTES.fetch_add(bytes.len() as u64, Relaxed);
    let mut writes = WRITES.lock().unwrap_or_else(|e| e.into_inner());
    writes.push(escape(&bytes[..bytes.len().min(80)]));
    let excess = writes.len().saturating_sub(20);
    writes.drain(..excess);
}

fn escape(bytes: &[u8]) -> String {
    bytes
        .iter()
        .flat_map(|b| std::ascii::escape_default(*b))
        .map(char::from)
        .collect()
}

pub fn reset() {
    TAIL.lock().unwrap_or_else(|e| e.into_inner()).clear();
    WRITES.lock().unwrap_or_else(|e| e.into_inner()).clear();
}

pub fn report() -> String {
    format!(
        "read={} parsed={} written={} reader_reading={} reader_sending={} writer_writing={} pty_resizing={} last_resize_us={}\n  tail={}\n  writes={:?}",
        READ_BYTES.load(Relaxed),
        PARSED_BYTES.load(Relaxed),
        WRITTEN_BYTES.load(Relaxed),
        READER_READING.load(Relaxed),
        READER_SENDING.load(Relaxed),
        WRITER_WRITING.load(Relaxed),
        PTY_RESIZING.load(Relaxed),
        LAST_RESIZE_US.load(Relaxed),
        escape(&TAIL.lock().unwrap_or_else(|e| e.into_inner())),
        WRITES.lock().unwrap_or_else(|e| e.into_inner()),
    )
}
