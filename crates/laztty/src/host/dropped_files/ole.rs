use super::read_paths;
use crate::host::{Host, WindowDispatch};
use std::{
    cell::Cell,
    path::PathBuf,
    rc::{Rc, Weak},
};
use windows::Win32::{
    Foundation::{E_POINTER, HWND, POINTL, S_OK},
    System::{
        Com::{DVASPECT_CONTENT, FORMATETC, IDataObject, TYMED_HGLOBAL},
        Ole::{
            CF_HDROP, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_NONE, IDropTarget, IDropTarget_Impl,
            OleInitialize, OleUninitialize, RegisterDragDrop, ReleaseStgMedium, RevokeDragDrop,
        },
        SystemServices::MODIFIERKEYS_FLAGS,
    },
};
use windows_core::{Ref, Result, implement};
use windows_sys::Win32::{Foundation::POINT, Graphics::Gdi::ScreenToClient};

struct OleApartment;

impl Drop for OleApartment {
    fn drop(&mut self) {
        // SAFETY: Registration owns one matching OleInitialize on this UI thread.
        unsafe { OleUninitialize() };
    }
}

pub(in crate::host) struct Registration {
    hwnd: HWND,
    #[cfg(test)]
    pub(in crate::host) target: IDropTarget,
    _apartment: OleApartment,
}

impl Registration {
    pub(in crate::host) fn register(
        hwnd: windows_sys::Win32::Foundation::HWND,
        dispatch: &Rc<WindowDispatch>,
    ) -> Result<Self> {
        // SAFETY: winit pumps the STA's messages on this live HWND's owning thread.
        unsafe { OleInitialize(None)? };
        let apartment = OleApartment;
        let hwnd = HWND(hwnd);
        let target: IDropTarget = FileDropTarget {
            hwnd,
            dispatch: Rc::downgrade(dispatch),
            file_offer: Cell::new(false),
        }
        .into();
        // SAFETY: OLE keeps a COM reference until the registration is revoked.
        unsafe { RegisterDragDrop(hwnd, &target)? };
        Ok(Self {
            hwnd,
            #[cfg(test)]
            target,
            _apartment: apartment,
        })
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        // SAFETY: The window and initialized apartment both outlive registration.
        let _ = unsafe { RevokeDragDrop(self.hwnd) };
    }
}

// The generated COM object stays in the HWND's STA and can borrow its UI state.
#[implement(IDropTarget, Agile = false)]
struct FileDropTarget {
    hwnd: HWND,
    dispatch: Weak<WindowDispatch>,
    file_offer: Cell<bool>,
}

impl FileDropTarget {
    fn client_point(&self, point: &POINTL) -> Option<POINT> {
        let mut point = POINT {
            x: point.x,
            y: point.y,
        };
        // SAFETY: The receiver has a live HWND and writes only to this local POINT.
        (unsafe { ScreenToClient(self.hwnd.0, &mut point) } != 0).then_some(point)
    }

    fn with_host<T>(&self, update: impl FnOnce(&mut Host) -> anyhow::Result<T>) -> Option<T> {
        let dispatch = self.dispatch.upgrade()?;
        let mut model = dispatch.model.try_borrow_mut().ok()?;
        let crate::host::Model::Direct(host) = &mut *model else {
            return None;
        };
        let result = update(host);
        drop(model);
        dispatch.drain();
        match result {
            Ok(value) => Some(value),
            Err(error) => {
                eprintln!("laztty: handle file drop: {error:#}");
                None
            }
        }
    }
}

impl IDropTarget_Impl for FileDropTarget_Impl {
    fn DragEnter(
        &self,
        data: Ref<IDataObject>,
        _: MODIFIERKEYS_FLAGS,
        point: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> Result<()> {
        update_effect(effect, |copy| {
            let files = data.as_ref().is_some_and(has_file_offer);
            self.file_offer.set(files);
            let point = (copy && files).then(|| self.client_point(point)).flatten();
            self.with_host(|host| {
                host.end_file_drag()?;
                host.move_file_drag(point)
            })
            .unwrap_or(false)
        })
    }

    fn DragOver(
        &self,
        _: MODIFIERKEYS_FLAGS,
        point: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> Result<()> {
        update_effect(effect, |copy| {
            let point = (copy && self.file_offer.get())
                .then(|| self.client_point(point))
                .flatten();
            self.with_host(|host| host.move_file_drag(point))
                .unwrap_or(false)
        })
    }

    fn DragLeave(&self) -> Result<()> {
        self.file_offer.set(false);
        self.with_host(Host::end_file_drag);
        Ok(())
    }

    fn Drop(
        &self,
        data: Ref<IDataObject>,
        _: MODIFIERKEYS_FLAGS,
        point: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> Result<()> {
        update_effect(effect, |copy| {
            let files = self.file_offer.replace(false);
            let drop = if copy && files {
                self.client_point(point)
                    .zip(data.as_ref().and_then(file_paths))
            } else {
                None
            };
            self.with_host(|host| match drop {
                Some((point, paths)) => host.finish_file_drop(point, &paths),
                None => host.end_file_drag().map(|()| false),
            })
            .unwrap_or(false)
        })
    }
}

fn update_effect(effect: *mut DROPEFFECT, update: impl FnOnce(bool) -> bool) -> Result<()> {
    // SAFETY: OLE provides the writable effect parameter for this callback.
    let effect = unsafe { effect.as_mut() }.ok_or(E_POINTER)?;
    let copy = effect.contains(DROPEFFECT_COPY);
    *effect = DROPEFFECT_NONE;
    if update(copy) {
        *effect = DROPEFFECT_COPY;
    }
    Ok(())
}

fn format() -> FORMATETC {
    FORMATETC {
        cfFormat: CF_HDROP.0,
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
        ..Default::default()
    }
}

fn has_file_offer(data: &IDataObject) -> bool {
    // SAFETY: Query only the supported format while the data object is borrowed.
    (unsafe { data.QueryGetData(&format()) }) == S_OK
}

fn file_paths(data: &IDataObject) -> Option<Vec<PathBuf>> {
    // SAFETY: GetData transfers a medium for the format. Release it after the
    // HGLOBAL names have been copied, regardless of the returned medium type.
    unsafe {
        let mut medium = data.GetData(&format()).ok()?;
        let paths = if medium.tymed == TYMED_HGLOBAL.0 as u32 && !medium.u.hGlobal.0.is_null() {
            Some(read_paths(medium.u.hGlobal.0))
        } else {
            None
        };
        ReleaseStgMedium(&mut medium);
        paths
    }
}
