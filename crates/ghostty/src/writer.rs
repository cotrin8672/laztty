use ghostty_vt_rs_sys as vt;
use std::{ffi::c_void, ptr::from_mut, slice};

struct Output {
    bytes: Vec<u8>,
    limit: usize,
}

/// Collect a synchronous Ghostty writer's output, discarding it on failure.
///
/// # Safety
///
/// `write` must use the callback only during this call and honor the Ghostty
/// writer contract for every callback invocation.
pub(super) unsafe fn collect_bytes(
    expected: usize,
    limit: usize,
    write: impl FnOnce(vt::Writer) -> vt::Result::Type,
) -> Option<Vec<u8>> {
    let mut output = Output {
        bytes: Vec::new(),
        limit,
    };
    output.bytes.try_reserve_exact(expected.min(limit)).ok()?;
    let writer = vt::Writer {
        write: Some(append),
        userdata: from_mut(&mut output).cast(),
    };
    (write(writer) == vt::Result::SUCCESS).then_some(output.bytes)
}

unsafe extern "C" fn append(context: *mut c_void, data: *const u8, len: usize) -> bool {
    if len == 0 {
        return true;
    }
    // SAFETY: collect_bytes passes this unique output buffer to the callback.
    let Output { bytes, limit } = unsafe { &mut *context.cast::<Output>() };
    if len > *limit - bytes.len() {
        return false;
    }
    let required = bytes.len() + len;
    if required > bytes.capacity() {
        let target = bytes.capacity().saturating_mul(2).max(required).min(*limit);
        if bytes.try_reserve_exact(target - bytes.len()).is_err() {
            return false;
        }
    }
    // SAFETY: The writer contract provides readable source bytes for this call.
    bytes.extend_from_slice(unsafe { slice::from_raw_parts(data, len) });
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn miri_writer_appends_through_byte_limit() {
        // SAFETY: Each nonempty chunk lives through its callback, and the
        // writer is used only while collect_bytes owns the output buffer.
        let output = unsafe {
            collect_bytes(1, 6, |writer| {
                let append = writer.write.unwrap();
                for bytes in [b"a".as_slice(), b"\0bc", b"\xffd"] {
                    assert!(append(writer.userdata, bytes.as_ptr(), bytes.len()));
                }
                vt::Result::SUCCESS
            })
        };
        assert_eq!(output.as_deref(), Some(b"a\0bc\xffd".as_slice()));
    }

    #[test]
    fn miri_writer_rejects_overflow_and_discards_partial_output() {
        // SAFETY: Both byte buffers remain live through the synchronous calls.
        // The producer stops and reports failure after the rejected chunk.
        let output = unsafe {
            collect_bytes(0, 3, |writer| {
                let append = writer.write.unwrap();
                assert!(append(writer.userdata, b"ab".as_ptr(), 2));
                assert!(!append(writer.userdata, b"cd".as_ptr(), 2));
                vt::Result::OUT_OF_SPACE
            })
        };
        assert!(output.is_none());
    }
}
