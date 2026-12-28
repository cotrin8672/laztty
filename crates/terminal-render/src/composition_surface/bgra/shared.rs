//! Import browser-owned NT textures on the same adapter as the composition atlas.
use super::{SurfaceDevice, draw};
use windows::{
    Win32::{
        Foundation::{E_INVALIDARG, S_OK},
        Graphics::{
            Direct3D11::{D3D11_TEXTURE2D_DESC, ID3D11Device1, ID3D11Texture2D},
            DirectComposition::IDCompositionSurface,
            Dxgi::{
                Common::DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SHARED_RESOURCE_READ, IDXGIKeyedMutex,
            },
        },
    },
    core::{Error, HRESULT, HSTRING, Interface, Result},
};

pub(super) struct SharedTexture {
    pub(super) name: String,
    texture: ID3D11Texture2D,
    mutex: IDXGIKeyedMutex,
}

impl SharedTexture {
    pub(super) fn open(device: &SurfaceDevice, name: &str, size: (u32, u32)) -> Result<Self> {
        if name.is_empty() || name.contains('\0') {
            return Err(E_INVALIDARG.into());
        }
        let opener: ID3D11Device1 = device.device11.cast()?;
        // SAFETY: The name is NUL-terminated and the device returns an owned texture reference.
        let texture: ID3D11Texture2D = unsafe {
            opener.OpenSharedResourceByName(&HSTRING::from(name), DXGI_SHARED_RESOURCE_READ.0)?
        };
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: The texture is live and the destination is a writable descriptor.
        unsafe { texture.GetDesc(&mut desc) };
        if (desc.Width, desc.Height) != size
            || desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM
            || desc.SampleDesc.Count != 1
            || desc.SampleDesc.Quality != 0
            || desc.ArraySize != 1
            || desc.MipLevels != 1
        {
            return Err(E_INVALIDARG.into());
        }
        Ok(Self {
            name: name.to_owned(),
            mutex: texture.cast()?,
            texture,
        })
    }

    pub(super) fn copy(
        &self,
        device: &SurfaceDevice,
        surface: &IDCompositionSurface,
    ) -> Result<()> {
        // SAFETY: This is a live IDXGIKeyedMutex. Preserve the raw HRESULT:
        // windows-rs maps positive WAIT_TIMEOUT and WAIT_ABANDONED to Ok(()).
        let status = unsafe { (self.mutex.vtable().AcquireSync)(self.mutex.as_raw(), 0, 8) };
        acquired(status)?;
        let copied = draw(surface, |destination, offset| {
            let x = u32::try_from(offset.x).map_err(|_| E_INVALIDARG)?;
            let y = u32::try_from(offset.y).map_err(|_| E_INVALIDARG)?;
            // SAFETY: The source matches this surface's dimensions and format;
            // the producer cannot write until ReleaseSync after submission.
            unsafe {
                device.context.CopySubresourceRegion(
                    destination,
                    0,
                    x,
                    y,
                    0,
                    &self.texture,
                    0,
                    None,
                );
                device.context.Flush();
            }
            Ok(())
        });
        // SAFETY: Release exactly once after a successful acquisition, including draw errors.
        let released = unsafe { self.mutex.ReleaseSync(0) };
        copied.and(released)
    }
}

fn acquired(status: HRESULT) -> Result<()> {
    if status == S_OK {
        return Ok(());
    }
    status.ok()?;
    Err(Error::from_hresult(HRESULT::from_win32(
        status.0.cast_unsigned(),
    )))
}

#[test]
fn shared_texture_requires_exact_mutex_success() {
    use windows::Win32::Foundation::{E_FAIL, WAIT_ABANDONED, WAIT_TIMEOUT};
    assert!(acquired(S_OK).is_ok());
    for wait in [WAIT_ABANDONED, WAIT_TIMEOUT] {
        assert!(
            acquired(HRESULT(wait.0.cast_signed()))
                .unwrap_err()
                .code()
                .is_err()
        );
    }
    assert_eq!(acquired(E_FAIL).unwrap_err().code(), E_FAIL);
}
