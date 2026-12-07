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
