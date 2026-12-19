//! Strong identity of a local stream. Compare only while both handles remain pinned.
use std::{fs::File, mem::size_of, os::windows::io::AsRawHandle};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ID_INFO, FileIdInfo, GetFileInformationByHandleEx, GetFinalPathNameByHandleW,
    VOLUME_NAME_GUID,
};

#[derive(PartialEq, Eq)]
pub struct FileIdentity {
    path: Vec<u16>,
    volume: u64,
    id: [u8; 16],
}

impl FileIdentity {
    pub fn read(file: &File) -> Option<Self> {
        let mut info = FILE_ID_INFO::default();
        // SAFETY: file is live and info is a writable FileIdInfo buffer of the specified size.
        let ok = unsafe {
            GetFileInformationByHandleEx(
                file.as_raw_handle(),
                FileIdInfo,
                (&raw mut info).cast(),
                size_of::<FILE_ID_INFO>() as u32,
            )
        };
        if ok == 0 || info.FileId.Identifier == [0; 16] {
            return None;
        }
        Some(Self {
            path: local_path(file)?,
            volume: info.VolumeSerialNumber,
            id: info.FileId.Identifier,
        })
    }
}

fn local_path(file: &File) -> Option<Vec<u16>> {
    // A volume GUID cannot be obtained for a network share. Keep the
    // resolved stream name too: file IDs alone need not distinguish streams.
    let mut path = vec![0; 260];
    loop {
        // SAFETY: file is live and path is writable for the length we pass.
        let len = unsafe {
            GetFinalPathNameByHandleW(
                file.as_raw_handle(),
                path.as_mut_ptr(),
                u32::try_from(path.len()).ok()?,
                VOLUME_NAME_GUID,
            )
        } as usize;
        if len == 0 || len > 32_768 {
            return None;
        }
        if len < path.len() {
            path.truncate(len);
            return Some(path);
        }
        path.resize(len + 1, 0);
    }
}
