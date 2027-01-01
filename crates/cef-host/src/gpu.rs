//! D3D11 bridge on CEF's UI thread. Only the client-owned destination is
//! shared with the GUI. The borrowed Chromium texture never leaves paint().
use laztty_webview_protocol::{Size, TextureId};
use std::{
    cell::RefCell,
    collections::HashMap,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
};
use windows::{
    Win32::{
        Foundation::{E_FAIL, E_INVALIDARG, HANDLE, S_OK, WAIT_OBJECT_0},
        Graphics::{
            Direct3D::D3D_DRIVER_TYPE_HARDWARE,
            Direct3D11::*,
            Dxgi::{Common::*, *},
        },
        System::Threading::{CreateEventW, WaitForSingleObject},
    },
    core::{GUID, HSTRING, Interface, Result},
};

thread_local! {
    static BRIDGE: RefCell<Option<Bridge>> = const { RefCell::new(None) };
}

struct Bridge {
    device: ID3D11Device5,
    context: ID3D11DeviceContext4,
    fence: ID3D11Fence,
    event: OwnedHandle,
    serial: u64,
    targets: HashMap<u64, Target>,
}

struct Target {
    size: Size,
    id: TextureId,
    texture: ID3D11Texture2D,
    mutex: IDXGIKeyedMutex,
    _handle: OwnedHandle,
}

pub fn shutdown() {
    // Release driver objects on the UI thread before bootstrap unloads the DLL.
    BRIDGE.take();
}

pub fn forget(page: u64) {
    BRIDGE.with_borrow_mut(|bridge| {
        let Some(bridge) = bridge else { return };
        // Drop the shared texture before flushing. Remaining pages may all be
        // hidden, so there may be no later paint to submit deferred releases.
        let removed = bridge.targets.remove(&page).is_some();
        if removed {
            // SAFETY: the CEF UI thread owns this immediate context.
            unsafe { bridge.context.Flush() };
        }
    });
}

fn busy_error() -> windows::core::Error {
    windows::core::HRESULT::from_win32(windows::Win32::Foundation::WAIT_TIMEOUT.0).into()
}

/// The GUI still held the destination. Only a timeout, never a device error.
pub fn busy(error: &windows::core::Error) -> bool {
    error.code() == busy_error().code()
}

pub fn paint(page: u64, size: Size, handle: *mut std::ffi::c_void) -> Result<Option<TextureId>> {
    BRIDGE.with_borrow_mut(|slot| {
        if slot.is_none() {
            *slot = Some(Bridge::new()?);
        }
        let bridge = slot.as_mut().ok_or(E_FAIL)?;
        let result = bridge.copy(page, size, HANDLE(handle));
        // SAFETY: the live device owns this thread's context and targets.
        if result.is_err() && unsafe { bridge.device.GetDeviceRemovedReason() }.is_err() {
            *slot = None;
        }
        result
    })
}

impl Bridge {
    fn new() -> Result<Self> {
        let mut device = None;
        let mut context = None;
        let mut fence = None;
        // SAFETY: all outputs are owned COM objects or newly created handles.
        unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                Default::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )?;
            let device: ID3D11Device5 = device.ok_or(E_FAIL)?.cast()?;
            device.CreateFence(0, D3D11_FENCE_FLAG_NONE, &mut fence)?;
            let event = OwnedHandle::from_raw_handle(CreateEventW(None, false, false, None)?.0);
            Ok(Self {
                device,
                context: context.ok_or(E_FAIL)?.cast()?,
                fence: fence.ok_or(E_FAIL)?,
                event,
                serial: 0,
                targets: HashMap::new(),
            })
        }
    }

    fn copy(&mut self, page: u64, size: Size, handle: HANDLE) -> Result<Option<TextureId>> {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: Open this callback's CEF handle once. CEF supplies no
        // keyed mutex on the source. Finish the copy before returning it.
        let source: ID3D11Texture2D = unsafe { self.device.OpenSharedResource1(handle)? };
        unsafe { source.GetDesc(&mut desc) };
        if (desc.Width, desc.Height) != (size.width, size.height) {
            return Ok(None);
        }
        if desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM
            || desc.SampleDesc.Count != 1
            || desc.MipLevels != 1
            || desc.ArraySize != 1
        {
            return Err(E_INVALIDARG.into());
        }
        if !self
            .targets
            .get(&page)
            .is_some_and(|target| target.size == size)
        {
            self.targets.insert(page, Target::new(&self.device, size)?);
        }
        let target = &self.targets[&page];
        // Both sides take key 0 and return it, so coalescing unconsumed
        // notifications cannot leave a producer waiting for a missing ack.
        // SAFETY: use the raw HRESULT because WAIT_ABANDONED and WAIT_TIMEOUT
        // are positive but grant no ownership of the texture.
        unsafe {
            let mutex = &target.mutex;
            let status = (mutex.vtable().AcquireSync)(mutex.as_raw(), 0, 8);
            if status.0.cast_unsigned() == windows::Win32::Foundation::WAIT_TIMEOUT.0 {
                return Err(busy_error());
            }
            if status != S_OK {
                return Err(E_FAIL.into());
            }
            self.context.CopyResource(&target.texture, &source);
            self.serial += 1;
            let event = HANDLE(self.event.as_raw_handle());
            let submitted = self.context.Signal(&self.fence, self.serial);
            self.context.Flush();
            let release = mutex.ReleaseSync(0);
            submitted?;
            if self.fence.GetCompletedValue() < self.serial {
                self.fence.SetEventOnCompletion(self.serial, event)?;
                // Chromium may reuse the source as soon as we return. Check
                // for device removal if the fence event stops firing.
                loop {
                    match WaitForSingleObject(event, 250) {
                        WAIT_OBJECT_0 => break,
                        windows::Win32::Foundation::WAIT_TIMEOUT => {
                            self.device.GetDeviceRemovedReason()?
                        }
                        _ => return Err(E_FAIL.into()),
                    }
                }
            }
            release?;
            self.device.GetDeviceRemovedReason()?;
        }
        Ok(Some(target.id))
    }
}

impl Target {
    fn new(device: &ID3D11Device5, size: Size) -> Result<Self> {
        let id = TextureId(GUID::new()?.to_u128().to_be_bytes());
        let desc = D3D11_TEXTURE2D_DESC {
            Width: size.width,
            Height: size.height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            MiscFlags: (D3D11_RESOURCE_MISC_SHARED_NTHANDLE | D3D11_RESOURCE_MISC_SHARED_KEYEDMUTEX)
                .0 as u32,
            ..Default::default()
        };
        let mut texture = None;
        // SAFETY: create a new named NT handle, with the default ACL and
        // read-only access for the GUI. Keep it alive across notifications.
        unsafe {
            device.CreateTexture2D(&desc, None, Some(&mut texture))?;
            let texture = texture.ok_or(E_FAIL)?;
            let resource: IDXGIResource1 = texture.cast()?;
            let handle = resource.CreateSharedHandle(
                None,
                DXGI_SHARED_RESOURCE_READ.0,
                &HSTRING::from(id.name()),
            )?;
            let _handle = OwnedHandle::from_raw_handle(handle.0);
            Ok(Self {
                size,
                id,
                mutex: texture.cast()?,
                texture,
                _handle,
            })
        }
    }
}
