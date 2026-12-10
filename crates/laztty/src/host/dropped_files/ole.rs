use super::read_paths;
use crate::{
    dnd::{
        incoming::{DropData, DropOffer, operations},
        registered_format,
    },
    host::{Host, WindowDispatch},
};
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
            CF_HDROP, CF_UNICODETEXT, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_MOVE,
            DROPEFFECT_NONE, IDropTarget, IDropTarget_Impl, OleInitialize, OleUninitialize,
            RegisterDragDrop, ReleaseStgMedium, RevokeDragDrop,
        },
        SystemServices::MODIFIERKEYS_FLAGS,
    },
};
use windows_core::{Ref, Result, implement};
use windows_sys::Win32::{Foundation::POINT, Graphics::Gdi::ScreenToClient};

/// A window that accepts native drops on its panes.
pub(crate) trait DropHost {
    /// The operation the pane accepts: 0 none, 1 copy, 2 move.
    fn drag_over(&mut self, point: Option<POINT>, offer: DropOffer, ops: u8) -> anyhow::Result<u8>;
    fn drag_end(&mut self) -> anyhow::Result<()>;
    fn handle_drop(
        &mut self,
        point: POINT,
        offer: DropOffer,
        ops: u8,
        data: DropData,
    ) -> anyhow::Result<u8>;

    fn drop_at(
        &mut self,
        point: POINT,
        offer: DropOffer,
        ops: u8,
        data: DropData,
    ) -> anyhow::Result<u8> {
        let dropped = self.handle_drop(point, offer, ops, data);
        let end = self.drag_end();
        let operation = dropped?;
        end?;
        Ok(operation)
    }

    fn legacy_file_drop(&mut self, point: POINT, paths: Vec<PathBuf>) -> anyhow::Result<()> {
        let data = DropData {
            paths,
            ..Default::default()
        };
        self.drop_at(point, DropOffer::FILES, 1, data).map(|_| ())
    }
}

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
            offer: Cell::default(),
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
    offer: Cell<DropOffer>,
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

    fn with_host<T>(
        &self,
        update: impl FnOnce(&mut dyn DropHost) -> anyhow::Result<T>,
    ) -> Option<T> {
        let dispatch = self.dispatch.upgrade()?;
        let mut model = dispatch.model.try_borrow_mut().ok()?;
        let result = match &mut *model {
            crate::host::Model::Direct(host) => update(&mut **host as &mut Host),
            crate::host::Model::Attached(window) => update(&mut **window),
        };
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
        update_effect(effect, |ops| {
            let offer = data.as_ref().map(offered).unwrap_or_default();
            self.offer.set(offer);
            let point = (ops != 0 && offer != DropOffer::default())
                .then(|| self.client_point(point))
                .flatten();
            self.with_host(|host| {
                host.drag_end()?;
                host.drag_over(point, offer, ops)
            })
            .unwrap_or(0)
        })
    }

    fn DragOver(
        &self,
        _: MODIFIERKEYS_FLAGS,
        point: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> Result<()> {
        update_effect(effect, |ops| {
            let offer = self.offer.get();
            let point = (ops != 0 && offer != DropOffer::default())
                .then(|| self.client_point(point))
                .flatten();
            self.with_host(|host| host.drag_over(point, offer, ops))
                .unwrap_or(0)
        })
    }

    fn DragLeave(&self) -> Result<()> {
        self.offer.set(DropOffer::default());
        self.with_host(|host| host.drag_end());
        Ok(())
    }

    fn Drop(
        &self,
        data: Ref<IDataObject>,
        _: MODIFIERKEYS_FLAGS,
        point: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> Result<()> {
        update_effect(effect, |ops| {
            let offer = self.offer.replace(DropOffer::default());
            // Read only the names and text the user released, never file contents.
            let drop = if ops != 0 && offer != DropOffer::default() {
                self.client_point(point)
                    .zip(data.as_ref().map(|data| dropped(data, offer)))
            } else {
                None
            };
            let accepted = self
                .with_host(|host| match drop {
                    Some((point, data)) => host.drop_at(point, offer, ops, data),
                    None => host.drag_end().map(|()| 0),
                })
                .unwrap_or(0);
            // A pane performs a move itself after the drop: the source must not
            // delete the data, as with an optimized shell move.
            if accepted == 2 { 0 } else { accepted }
        })
    }
}

fn update_effect(effect: *mut DROPEFFECT, update: impl FnOnce(u8) -> u8) -> Result<()> {
    // SAFETY: OLE provides the writable effect parameter for this callback.
    let effect = unsafe { effect.as_mut() }.ok_or(E_POINTER)?;
    let allowed = *effect;
    let ops = operations(
        allowed.contains(DROPEFFECT_COPY),
        allowed.contains(DROPEFFECT_MOVE),
    );
    *effect = match update(ops) {
        1 if allowed.contains(DROPEFFECT_COPY) => DROPEFFECT_COPY,
        2 if allowed.contains(DROPEFFECT_MOVE) => DROPEFFECT_MOVE,
        _ => DROPEFFECT_NONE,
    };
    Ok(())
}

fn format(format: u16) -> FORMATETC {
    FORMATETC {
        cfFormat: format,
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
        ..Default::default()
    }
}

fn offered(data: &IDataObject) -> DropOffer {
    // SAFETY: Query only the supported formats while the data object is borrowed.
    let has = |cf: u16| cf != 0 && (unsafe { data.QueryGetData(&format(cf)) }) == S_OK;
    DropOffer {
        files: has(CF_HDROP.0),
        text: has(CF_UNICODETEXT.0),
        url: has(registered_format("UniformResourceLocatorW")),
        png: has(registered_format("PNG")),
    }
}

fn dropped(data: &IDataObject, offer: DropOffer) -> DropData {
    DropData {
        paths: if offer.files {
            file_paths(data).unwrap_or_default()
        } else {
            Vec::new()
        },
        text: offer
            .text
            .then(|| unicode_text(data, CF_UNICODETEXT.0))
            .flatten(),
        url: offer
            .url
            .then(|| unicode_text(data, registered_format("UniformResourceLocatorW")))
            .flatten()
            .filter(|url| !url.chars().any(char::is_control))
            .and_then(|url| url::Url::parse(&url).ok().map(|url| url.to_string())),
        png: offer
            .png
            .then(|| with_global(data, registered_format("PNG"), <[u8]>::to_vec))
            .flatten(),
    }
}

fn file_paths(data: &IDataObject) -> Option<Vec<PathBuf>> {
    // SAFETY: GetData transfers a medium for the format. Release it after the
    // HGLOBAL names have been copied, regardless of the returned medium type.
    unsafe {
        let mut medium = data.GetData(&format(CF_HDROP.0)).ok()?;
        let paths = if medium.tymed == TYMED_HGLOBAL.0 as u32 && !medium.u.hGlobal.0.is_null() {
            Some(read_paths(medium.u.hGlobal.0))
        } else {
            None
        };
        ReleaseStgMedium(&mut medium);
        paths
    }
}

fn unicode_text(data: &IDataObject, format: u16) -> Option<String> {
    with_global(data, format, |bytes| {
        let units: Vec<_> = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .copied()
            .map(u16::from_le_bytes)
            .take_while(|unit| *unit != 0)
            .collect();
        String::from_utf16_lossy(&units)
    })
}

fn with_global<T>(data: &IDataObject, format_id: u16, read: impl FnOnce(&[u8]) -> T) -> Option<T> {
    use windows_sys::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
    const MAX_BYTES: usize = 64 << 20;
    // SAFETY: Map the returned HGLOBAL only after checking the format and size.
    // Copy its data before unlocking and releasing the medium.
    unsafe {
        let mut medium = data.GetData(&format(format_id)).ok()?;
        let result = (|| {
            if medium.tymed != TYMED_HGLOBAL.0 as u32 || medium.u.hGlobal.0.is_null() {
                return None;
            }
            let handle = medium.u.hGlobal.0;
            let size = GlobalSize(handle);
            if size == 0 || size > MAX_BYTES {
                return None;
            }
            let start = GlobalLock(handle).cast::<u8>();
            if start.is_null() {
                return None;
            }
            let result = read(std::slice::from_raw_parts(start, size));
            GlobalUnlock(handle);
            Some(result)
        })();
        ReleaseStgMedium(&mut medium);
        result
    }
}
