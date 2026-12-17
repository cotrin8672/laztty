//! OLE COM `IDataObject` and `IDropSource` implementations for outgoing drags.
use super::{
    session::{Payload, Session},
    virtual_files::{drop_files, file_group_descriptor},
};
use crate::dnd::medium::{global_medium, read_dword};
use laztty_terminal_api::DndInput;
use std::{mem::ManuallyDrop, rc::Rc};
use windows::Win32::{
    Foundation::{
        DATA_S_SAMEFORMATETC, DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, DRAGDROP_S_USEDEFAULTCURSORS,
        DV_E_FORMATETC, E_FAIL, E_NOTIMPL, E_OUTOFMEMORY, OLE_E_ADVISENOTSUPPORTED, S_OK,
    },
    System::{
        Com::{
            DATADIR_GET, DVASPECT_CONTENT, FORMATETC, IAdviseSink, IDataObject, IDataObject_Impl,
            IEnumFORMATETC, IEnumSTATDATA, STGMEDIUM, STGMEDIUM_0, TYMED_ISTREAM,
        },
        Ole::{DROPEFFECT, DROPEFFECT_NONE, IDropSource, IDropSource_Impl, ReleaseStgMedium},
        SystemServices::{MK_LBUTTON, MODIFIERKEYS_FLAGS},
    },
    UI::Shell::{SHCreateMemStream, SHCreateStdEnumFmtEtc},
};
use windows_core::{BOOL, HRESULT, Ref, Result, implement};

#[implement(IDataObject, Agile = false)]
pub(super) struct DataObject {
    pub(super) session: Rc<Session>,
    pub(super) formats: Vec<(FORMATETC, Payload)>,
    pub(super) performed_format: u16,
    pub(super) logical_format: u16,
}

impl DataObject {
    fn find(&self, format: *const FORMATETC) -> Option<(Payload, i32)> {
        // SAFETY: OLE passes a readable FORMATETC for the call.
        let format = unsafe { format.as_ref() }?;
        self.formats.iter().find_map(|(offered, payload)| {
            (offered.cfFormat == format.cfFormat
                && offered.tymed & format.tymed != 0
                && format.dwAspect == DVASPECT_CONTENT.0)
                .then_some((*payload, format.lindex))
        })
    }
}

impl IDataObject_Impl for DataObject_Impl {
    fn GetData(&self, format: *const FORMATETC) -> Result<STGMEDIUM> {
        let (payload, index) = self.find(format).ok_or(DV_E_FORMATETC)?;
        let session = &self.session;
        if session.cancelled() {
            return Err(E_FAIL.into());
        }
        match payload {
            Payload::Files => {
                global_medium(&drop_files(&session.local_paths().ok_or(DV_E_FORMATETC)?))
            }
            Payload::Text => {
                let text = session.text().ok_or(DV_E_FORMATETC)?;
                let wide: Vec<u8> = text
                    .encode_utf16()
                    .chain(Some(0))
                    .flat_map(u16::to_le_bytes)
                    .collect();
                global_medium(&wide)
            }
            Payload::Descriptor => {
                let tree = session.tree().ok_or(E_FAIL)?;
                global_medium(&file_group_descriptor(&tree))
            }
            Payload::Contents => {
                let tree = session.tree().ok_or(E_FAIL)?;
                let file = usize::try_from(index)
                    .ok()
                    .and_then(|index| tree.get(index))
                    .filter(|file| !file.directory)
                    .ok_or(DV_E_FORMATETC)?;
                // SAFETY: The stream copies the bytes.
                let stream = unsafe { SHCreateMemStream(Some(&file.data)) }.ok_or(E_OUTOFMEMORY)?;
                Ok(STGMEDIUM {
                    tymed: TYMED_ISTREAM.0 as u32,
                    u: STGMEDIUM_0 {
                        pstm: ManuallyDrop::new(Some(stream)),
                    },
                    pUnkForRelease: ManuallyDrop::new(None),
                })
            }
            Payload::Mime(index) => {
                let data = session.mime_data(index).ok_or(DV_E_FORMATETC)?;
                global_medium(&data)
            }
        }
    }

    fn GetDataHere(&self, _: *const FORMATETC, _: *mut STGMEDIUM) -> Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn QueryGetData(&self, format: *const FORMATETC) -> HRESULT {
        if self.find(format).is_some() {
            S_OK
        } else {
            DV_E_FORMATETC
        }
    }

    fn GetCanonicalFormatEtc(&self, _: *const FORMATETC, out: *mut FORMATETC) -> HRESULT {
        // SAFETY: OLE passes a writable FORMATETC.
        if let Some(out) = unsafe { out.as_mut() } {
            out.ptd = std::ptr::null_mut();
        }
        DATA_S_SAMEFORMATETC
    }

    fn SetData(
        &self,
        format: *const FORMATETC,
        medium: *const STGMEDIUM,
        release: BOOL,
    ) -> Result<()> {
        // SAFETY: OLE passes readable arguments for the call.
        let (Some(format), Some(medium)) = (unsafe { format.as_ref() }, unsafe { medium.as_ref() })
        else {
            return Err(E_NOTIMPL.into());
        };
        let result = if format.cfFormat == self.performed_format {
            &self.session.performed
        } else if format.cfFormat == self.logical_format {
            &self.session.logical
        } else {
            return Err(E_NOTIMPL.into());
        };
        result.set(read_dword(medium));
        if release.as_bool() {
            // SAFETY: With `release`, this object owns the medium.
            unsafe { ReleaseStgMedium(medium as *const STGMEDIUM as *mut STGMEDIUM) };
        }
        Ok(())
    }

    fn EnumFormatEtc(&self, direction: u32) -> Result<IEnumFORMATETC> {
        if direction != DATADIR_GET.0 as u32 {
            return Err(E_NOTIMPL.into());
        }
        let formats: Vec<FORMATETC> = self.formats.iter().map(|(format, _)| *format).collect();
        // SAFETY: The enumerator copies the formats.
        unsafe { SHCreateStdEnumFmtEtc(&formats) }
    }

    fn DAdvise(&self, _: *const FORMATETC, _: u32, _: Ref<IAdviseSink>) -> Result<u32> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }

    fn DUnadvise(&self, _: u32) -> Result<()> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }

    fn EnumDAdvise(&self) -> Result<IEnumSTATDATA> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }
}

#[implement(IDropSource, Agile = false)]
pub(super) struct DropSource {
    pub(super) session: Rc<Session>,
}

impl IDropSource_Impl for DropSource_Impl {
    fn QueryContinueDrag(&self, escape: BOOL, keys: MODIFIERKEYS_FLAGS) -> HRESULT {
        let session = &self.session;
        if escape.as_bool() || session.cancelled() {
            return DRAGDROP_S_CANCEL;
        }
        if (keys.0 & MK_LBUTTON.0) == 0 {
            if session.effect.get() == DROPEFFECT_NONE {
                return DRAGDROP_S_CANCEL;
            }
            session.send(DndInput::Dropped {
                generation: session.plan.generation,
            });
            return DRAGDROP_S_DROP;
        }
        S_OK
    }

    fn GiveFeedback(&self, effect: DROPEFFECT) -> HRESULT {
        self.session.feedback(effect);
        DRAGDROP_S_USEDEFAULTCURSORS
    }
}
