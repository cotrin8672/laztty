use std::{mem::ManuallyDrop, path::PathBuf};
use windows::Win32::{
    Foundation::{E_OUTOFMEMORY, GlobalFree, HGLOBAL, POINT as WinPoint},
    System::{
        Com::{DVASPECT_CONTENT, FORMATETC, IDataObject, STGMEDIUM, STGMEDIUM_0, TYMED_HGLOBAL},
        Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock},
        Ole::ReleaseStgMedium,
    },
    UI::Shell::{DragFinish, DragQueryFileW, DragQueryPoint, HDROP},
};
use windows_core::Result;
// Boundary consumed by the windows-sys `WM_DROPFILES` dispatch.
use windows_sys::Win32::Foundation::POINT;

const MAX_GLOBAL_BYTES: usize = 64 << 20;

pub(crate) fn format_etc(cf: u16, tymed: i32) -> FORMATETC {
    FORMATETC {
        cfFormat: cf,
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: tymed.cast_unsigned(),
        ..Default::default()
    }
}

pub(crate) fn hglobal_from_bytes(bytes: &[u8]) -> Result<HGLOBAL> {
    // SAFETY: Allocate, copy, and unlock a movable block owned by the returned HGLOBAL.
    unsafe {
        let handle = GlobalAlloc(GMEM_MOVEABLE, bytes.len().max(1)).map_err(|_| E_OUTOFMEMORY)?;
        let target = GlobalLock(handle);
        if target.is_null() {
            let _ = GlobalFree(Some(handle));
            return Err(E_OUTOFMEMORY.into());
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), target.cast(), bytes.len());
        let _ = GlobalUnlock(handle);
        Ok(handle)
    }
}

pub(crate) fn global_medium(bytes: &[u8]) -> Result<STGMEDIUM> {
    Ok(STGMEDIUM {
        tymed: TYMED_HGLOBAL.0 as u32,
        u: STGMEDIUM_0 {
            hGlobal: hglobal_from_bytes(bytes)?,
        },
        pUnkForRelease: ManuallyDrop::new(None),
    })
}

struct GlobalLockGuard(HGLOBAL);

impl Drop for GlobalLockGuard {
    fn drop(&mut self) {
        // SAFETY: Constructed only after a matching successful `GlobalLock`.
        let _ = unsafe { GlobalUnlock(self.0) };
    }
}

/// SAFETY: Caller must provide a valid HGLOBAL medium whose lifetime covers this call.
unsafe fn with_locked_medium<T>(
    medium: &STGMEDIUM,
    min_bytes: usize,
    read: impl FnOnce(&[u8]) -> T,
) -> Option<T> {
    if medium.tymed != TYMED_HGLOBAL.0 as u32 {
        return None;
    }
    // SAFETY: We verified `medium.tymed == TYMED_HGLOBAL`.
    let handle = unsafe { medium.u.hGlobal };
    if handle.is_invalid() {
        return None;
    }
    // SAFETY: `handle` is non-null and owned/borrowed for the duration of the call.
    let size = unsafe { GlobalSize(handle) };
    if size < min_bytes || size > MAX_GLOBAL_BYTES {
        return None;
    }
    // SAFETY: Locking a non-null HGLOBAL returns null on failure or `size` readable bytes.
    let start = unsafe { GlobalLock(handle) }.cast::<u8>();
    if start.is_null() {
        return None;
    }
    let _guard = GlobalLockGuard(handle);
    // SAFETY: `[start..start + size]` stays pinned until `_guard` drops.
    Some(read(unsafe { std::slice::from_raw_parts(start, size) }))
}

pub(crate) fn read_dword(medium: &STGMEDIUM) -> Option<u32> {
    // SAFETY: Caller supplies a live medium returned by OLE.
    unsafe {
        with_locked_medium(medium, 4, |bytes| {
            u32::from_le_bytes(bytes[..4].try_into().unwrap())
        })
    }
}

pub(crate) fn with_global<T>(
    data: &IDataObject,
    format_id: u16,
    read: impl FnOnce(&[u8]) -> T,
) -> Option<T> {
    // SAFETY: `GetData` transfers an owned medium; `ReleaseStgMedium` always releases it.
    unsafe {
        let mut medium = data.GetData(&format_etc(format_id, TYMED_HGLOBAL.0)).ok()?;
        let result = with_locked_medium(&medium, 1, read);
        ReleaseStgMedium(&mut medium);
        result
    }
}

pub(crate) fn file_paths(data: &IDataObject, cf_hdrop: u16) -> Option<Vec<PathBuf>> {
    // SAFETY: `GetData` transfers an owned HDROP medium; `ReleaseStgMedium` releases it.
    unsafe {
        let mut medium = data.GetData(&format_etc(cf_hdrop, TYMED_HGLOBAL.0)).ok()?;
        let paths = if medium.tymed == TYMED_HGLOBAL.0 as u32 && !medium.u.hGlobal.is_invalid() {
            Some(read_paths(HDROP(medium.u.hGlobal.0)))
        } else {
            None
        };
        ReleaseStgMedium(&mut medium);
        paths
    }
}

/// Copy the names from a borrowed CF_HDROP. The caller still owns the medium.
pub(crate) unsafe fn read_paths(drop: HDROP) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    // SAFETY: The caller guarantees `drop` is a live `HDROP` handle.
    unsafe {
        let count = DragQueryFileW(drop, u32::MAX, None);
        for index in 0..count {
            let len = DragQueryFileW(drop, index, None);
            let Some(capacity) = len.checked_add(1).filter(|&capacity| capacity > 1) else {
                continue;
            };
            let mut buf = vec![0; capacity as usize];
            if DragQueryFileW(drop, index, Some(&mut buf)) != len {
                continue;
            }
            if let Ok(path) = String::from_utf16(&buf[..len as usize])
                && !path.chars().any(char::is_control)
            {
                paths.push(PathBuf::from(path));
            }
        }
    }
    paths
}

/// A `WM_DROPFILES` message transfers ownership to the window procedure.
pub(crate) unsafe fn take_drop(raw_drop: isize) -> Option<(POINT, Vec<PathBuf>)> {
    let drop = HDROP(raw_drop as *mut std::ffi::c_void);
    let mut point = WinPoint::default();
    // SAFETY: `drop` is owned by this `WM_DROPFILES` dispatch and freed via `DragFinish`.
    let paths = unsafe {
        let paths = if DragQueryPoint(drop, &mut point).as_bool() {
            read_paths(drop)
        } else {
            Vec::new()
        };
        DragFinish(drop);
        paths
    };
    (!paths.is_empty()).then_some((
        POINT {
            x: point.x,
            y: point.y,
        },
        paths,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn global_medium_roundtrips_dword_and_releases_cleanly() {
        let bytes = 0x1234_5678u32.to_le_bytes();
        let mut medium = global_medium(&bytes).expect("allocate HGLOBAL medium");
        assert_eq!(read_dword(&medium), Some(0x1234_5678));

        let mut short = global_medium(&[1, 2, 3]).expect("allocate short medium");
        assert_eq!(read_dword(&short), None);

        // SAFETY: `medium` and `short` are owned HGLOBAL mediums created above.
        unsafe {
            ReleaseStgMedium(&mut medium);
            ReleaseStgMedium(&mut short);
        }
    }

    #[test]
    fn format_etc_populates_hglobal_content_descriptor() {
        let fmt = format_etc(15, TYMED_HGLOBAL.0);
        assert_eq!(fmt.cfFormat, 15);
        assert_eq!(fmt.dwAspect, DVASPECT_CONTENT.0);
        assert_eq!(fmt.lindex, -1);
        assert_eq!(fmt.tymed, TYMED_HGLOBAL.0 as u32);
    }

    #[test]
    fn drop_files_roundtrips_through_shell32_drag_query_and_invalid_mediums_return_none() {
        // Non-HGLOBAL, null handle, and empty mediums must be rejected cleanly.
        assert_eq!(read_dword(&STGMEDIUM::default()), None);
        let null_medium = STGMEDIUM {
            tymed: TYMED_HGLOBAL.0 as u32,
            ..Default::default()
        };
        assert_eq!(read_dword(&null_medium), None);

        let expected = vec![
            PathBuf::from(r"C:\a.txt"),
            PathBuf::from(r"C:\日本語\b.txt"),
        ];
        let payload = crate::dnd::outgoing::drop_files(&expected);
        let mut hdrop_medium = global_medium(&payload).expect("allocate HDROP medium");
        // SAFETY: `hdrop_medium` holds a valid DROPFILES HGLOBAL allocated above.
        let decoded = unsafe { read_paths(HDROP(hdrop_medium.u.hGlobal.0)) };
        assert_eq!(decoded, expected);
        // SAFETY: Releases owned HGLOBAL medium.
        unsafe { ReleaseStgMedium(&mut hdrop_medium) };
    }
}
