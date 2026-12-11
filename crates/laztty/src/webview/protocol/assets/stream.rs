use std::{
    ffi::c_void,
    fs::File,
    io,
    os::windows::fs::FileExt,
    ptr,
    sync::{Arc, Mutex},
};
use windows::Win32::{
    Foundation::{
        E_FAIL, E_POINTER, S_FALSE, S_OK, STG_E_ACCESSDENIED, STG_E_INVALIDFUNCTION,
        STG_E_READFAULT, STG_E_WRITEFAULT,
    },
    System::Com::{
        ISequentialStream_Impl, IStream, IStream_Impl, LOCKTYPE, STATFLAG, STATSTG, STGC,
        STGM_READ, STGTY_STREAM, STREAM_SEEK, STREAM_SEEK_CUR, STREAM_SEEK_END, STREAM_SEEK_SET,
    },
};
use windows_core::{HRESULT, Ref, Result, implement};

#[derive(Clone)]
pub(super) enum Body {
    File(Arc<File>),
    Inline(Arc<Vec<u8>>),
}

impl Body {
    pub(super) fn into_stream(self, length: u64) -> IStream {
        let length = match &self {
            Self::Inline(bytes) => length.min(bytes.len() as u64),
            Self::File(_) => length,
        };
        AssetStream {
            body: self,
            length,
            position: Mutex::new(0),
        }
        .into()
    }
}

// windows-core supplies IAgileObject and IMarshal. All state is thread-safe so
// WebView2 can read on its worker thread without marshaling I/O to the UI STA.
#[implement(IStream)]
struct AssetStream {
    body: Body,
    length: u64,
    position: Mutex<u64>,
}

impl AssetStream {
    /// # Safety
    ///
    /// `destination` must be valid for writes of at least `count` bytes, and
    /// must not overlap any internal buffer.
    unsafe fn read_into(&self, destination: *mut u8, count: usize) -> io::Result<usize> {
        let mut position = self
            .position
            .lock()
            .map_err(|_| io::Error::other("asset stream lock poisoned"))?;
        let count = self.length.saturating_sub(*position).min(count as u64) as usize;
        if count == 0 {
            return Ok(0);
        }
        let actual = match &self.body {
            Body::Inline(bytes) => {
                let start = usize::try_from(*position).unwrap_or(bytes.len());
                let slice = start
                    .checked_add(count)
                    .and_then(|end| bytes.get(start..end))
                    .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "inline bounds"))?;
                // SAFETY: caller guarantees `destination` is valid for `count` bytes.
                unsafe {
                    ptr::copy_nonoverlapping(slice.as_ptr(), destination, count);
                }
                count
            }
            Body::File(file) => {
                let mut scratch = [0u8; 16 * 1024];
                let mut written = 0;
                while written < count {
                    let want = (count - written).min(scratch.len());
                    match file.seek_read(&mut scratch[..want], *position + written as u64) {
                        Ok(0) => break,
                        Ok(size) => {
                            // SAFETY: `destination.add(written)` has `count - written >= size` bytes writable.
                            unsafe {
                                ptr::copy_nonoverlapping(
                                    scratch.as_ptr(),
                                    destination.add(written),
                                    size,
                                );
                            }
                            written += size;
                        }
                        Err(error) if error.kind() == io::ErrorKind::Interrupted => (),
                        Err(error) => return Err(error),
                    }
                }
                written
            }
        };
        *position += actual as u64;
        Ok(actual)
    }

    fn read(&self, buffer: &mut [u8]) -> io::Result<usize> {
        let mut position = self
            .position
            .lock()
            .map_err(|_| io::Error::other("asset stream lock poisoned"))?;
        // The response's length is fixed at open, including if a file grows.
        let count = self
            .length
            .saturating_sub(*position)
            .min(buffer.len() as u64) as usize;
        if count == 0 {
            return Ok(0);
        }
        let count = match &self.body {
            Body::Inline(bytes) => {
                let start = usize::try_from(*position).unwrap_or(bytes.len());
                let slice = start
                    .checked_add(count)
                    .and_then(|end| bytes.get(start..end))
                    .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "inline bounds"))?;
                buffer[..count].copy_from_slice(slice);
                count
            }
            Body::File(file) => {
                let mut read = 0;
                while read < count {
                    match file.seek_read(&mut buffer[read..count], *position + read as u64) {
                        Ok(0) => break,
                        Ok(size) => read += size,
                        Err(error) if error.kind() == io::ErrorKind::Interrupted => (),
                        Err(error) => return Err(error),
                    }
                }
                read
            }
        };
        *position += count as u64;
        Ok(count)
    }
}

impl ISequentialStream_Impl for AssetStream_Impl {
    fn Read(&self, data: *mut c_void, count: u32, read: *mut u32) -> HRESULT {
        // COM permits a null output count when the caller does not need it.
        if !read.is_null() {
            // SAFETY: COM caller provides a valid writable `pcbRead` out-pointer when non-null.
            unsafe { read.write(0) };
        }
        if count == 0 {
            return S_OK;
        }
        if data.is_null() || count as u64 > isize::MAX as u64 {
            return E_POINTER;
        }
        // SAFETY: `data` is non-null and COM caller guarantees `count` writable bytes.
        match unsafe { self.read_into(data.cast::<u8>(), count as usize) } {
            Ok(actual) => {
                if !read.is_null() {
                    // SAFETY: COM caller provides a valid writable `pcbRead` out-pointer when non-null.
                    unsafe { read.write(actual as u32) };
                }
                if actual == count as usize {
                    S_OK
                } else {
                    S_FALSE
                }
            }
            Err(_) => STG_E_READFAULT,
        }
    }

    fn Write(&self, _data: *const c_void, _count: u32, written: *mut u32) -> HRESULT {
        if !written.is_null() {
            // SAFETY: COM caller provides a valid writable `pcbWritten` out-pointer when non-null.
            unsafe { written.write(0) };
        }
        STG_E_ACCESSDENIED
    }
}

impl IStream_Impl for AssetStream_Impl {
    fn Seek(&self, displacement: i64, origin: STREAM_SEEK, next: *mut u64) -> Result<()> {
        let mut position = self.position.lock().map_err(|_| E_FAIL)?;
        let base = match origin {
            STREAM_SEEK_SET => 0,
            STREAM_SEEK_CUR => *position,
            STREAM_SEEK_END => self.length,
            _ => return Err(STG_E_INVALIDFUNCTION.into()),
        };
        *position = base
            .checked_add_signed(displacement)
            .ok_or(STG_E_INVALIDFUNCTION)?;
        if !next.is_null() {
            // SAFETY: COM caller provides a valid writable `plibNewPosition` out-pointer when non-null.
            unsafe { next.write(*position) };
        }
        Ok(())
    }

    fn SetSize(&self, _length: u64) -> Result<()> {
        Err(STG_E_ACCESSDENIED.into())
    }

    fn CopyTo(
        &self,
        destination: Ref<IStream>,
        count: u64,
        read: *mut u64,
        written: *mut u64,
    ) -> Result<()> {
        if !read.is_null() {
            // SAFETY: COM caller provides a valid writable `pcbRead` out-pointer when non-null.
            unsafe { read.write(0) };
        }
        if !written.is_null() {
            // SAFETY: COM caller provides a valid writable `pcbWritten` out-pointer when non-null.
            unsafe { written.write(0) };
        }
        let destination = destination.as_ref().ok_or(E_POINTER)?;
        let mut buffer = [0u8; 8192];
        let mut copied = 0;
        while copied < count {
            let capacity = (count - copied).min(buffer.len() as u64) as usize;
            let actual = self
                .read(&mut buffer[..capacity])
                .map_err(|_| STG_E_READFAULT)?;
            if actual == 0 {
                break;
            }
            let mut sent = 0;
            // SAFETY: `destination` is a live COM `IStream` and `buffer` has `actual` readable bytes.
            let result = unsafe {
                destination.Write(buffer.as_ptr().cast(), actual as u32, Some(&mut sent))
            };
            if !read.is_null() {
                // SAFETY: COM caller provides a valid writable `pcbRead` out-pointer when non-null.
                unsafe { read.write(copied + actual as u64) };
            }
            copied += u64::from(sent);
            if !written.is_null() {
                // SAFETY: COM caller provides a valid writable `pcbWritten` out-pointer when non-null.
                unsafe { written.write(copied) };
            }
            result.ok()?;
            if sent != actual as u32 {
                return Err(STG_E_WRITEFAULT.into());
            }
        }
        Ok(())
    }

    fn Commit(&self, _flags: &STGC) -> Result<()> {
        Ok(())
    }
    fn Revert(&self) -> Result<()> {
        Err(STG_E_INVALIDFUNCTION.into())
    }
    fn LockRegion(&self, _offset: u64, _length: u64, _kind: &LOCKTYPE) -> Result<()> {
        Err(STG_E_INVALIDFUNCTION.into())
    }
    fn UnlockRegion(&self, _offset: u64, _length: u64, _kind: u32) -> Result<()> {
        Err(STG_E_INVALIDFUNCTION.into())
    }

    fn Stat(&self, metadata: *mut STATSTG, _flags: &STATFLAG) -> Result<()> {
        if metadata.is_null() {
            return Err(E_POINTER.into());
        }
        // SAFETY: `metadata` was verified non-null and points to a COM-supplied `STATSTG` out-parameter.
        unsafe {
            metadata.write(STATSTG {
                r#type: STGTY_STREAM.0 as u32,
                cbSize: self.length,
                grfMode: STGM_READ,
                ..STATSTG::default()
            })
        };
        Ok(())
    }

    fn Clone(&self) -> Result<IStream> {
        let position = *self.position.lock().map_err(|_| E_FAIL)?;
        Ok(AssetStream {
            body: self.body.clone(),
            length: self.length,
            position: Mutex::new(position),
        }
        .into())
    }
}
