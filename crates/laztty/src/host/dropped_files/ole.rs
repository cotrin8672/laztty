use crate::{
    dnd::{
        incoming::{DropData, DropOffer, operations},
        medium::{file_paths, format_etc, with_global},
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
    Foundation::{E_POINTER, HWND, POINT as WinPoint, POINTL, S_OK},
    Graphics::Gdi::ScreenToClient,
    System::{
        Com::{IDataObject, TYMED_HGLOBAL},
        Ole::{
            CF_HDROP, CF_UNICODETEXT, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_MOVE,
            DROPEFFECT_NONE, IDropTarget, IDropTarget_Impl, OleInitialize, OleUninitialize,
            RegisterDragDrop, RevokeDragDrop,
        },
        SystemServices::MODIFIERKEYS_FLAGS,
    },
};
use windows_core::{Ref, Result, implement};
use windows_sys::Win32::Foundation::POINT;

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
        let mut point = WinPoint {
            x: point.x,
            y: point.y,
        };
        // SAFETY: The receiver has a live HWND and writes only to this local POINT.
        unsafe { ScreenToClient(self.hwnd, &mut point) }
            .as_bool()
            .then_some(POINT {
                x: point.x,
                y: point.y,
            })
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

fn offered(data: &IDataObject) -> DropOffer {
    // SAFETY: Query only the supported formats while the data object is borrowed.
    let has = |cf: u16| {
        // SAFETY: `data` is a live `IDataObject` COM pointer and `FORMATETC` is initialized by value.
        cf != 0 && (unsafe { data.QueryGetData(&format_etc(cf, TYMED_HGLOBAL.0)) }) == S_OK
    };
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
            file_paths(data, CF_HDROP.0).unwrap_or_default()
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
