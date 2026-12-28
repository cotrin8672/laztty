//! Browser views upload directly to the composition atlas on the UI thread.
mod shared;
use super::{SurfaceDevice, draw};
use shared::SharedTexture;
use std::rc::{Rc, Weak};
use windows::{
    Win32::{
        Foundation::{E_INVALIDARG, POINT},
        Graphics::{
            Direct3D11::D3D11_BOX,
            DirectComposition::{IDCompositionSurface, IDCompositionVisual},
            Dxgi::Common::{DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM},
        },
    },
    core::Result,
};

pub(crate) struct BgraSurface {
    surface: IDCompositionSurface,
    device: Weak<SurfaceDevice>,
    size: (u32, u32),
    shared: Option<SharedTexture>,
}

pub(crate) enum BgraSource<'a> {
    Pixels(&'a [u8]),
    Shared(&'a str),
}

impl BgraSurface {
    pub(crate) fn belongs_to(&self, device: &Rc<SurfaceDevice>) -> bool {
        self.device.as_ptr() == Rc::as_ptr(device)
    }

    pub(crate) fn upload(
        slot: &mut Option<Self>,
        device: &Rc<SurfaceDevice>,
        visual: &IDCompositionVisual,
        width: u32,
        height: u32,
        source: BgraSource<'_>,
    ) -> Result<()> {
        let pitch = match source {
            BgraSource::Pixels(pixels) => row_pitch(width, height, pixels.len())?,
            BgraSource::Shared(_) if width == 0 || height == 0 => return Err(E_INVALIDARG.into()),
            BgraSource::Shared(_) => 0,
        };
        let size = (width, height);
        if let Some(current) = slot
            && current.size == size
            && current.belongs_to(device)
        {
            return current.write(device, source, pitch);
        }
        // SAFETY: The factory belongs to this visual's composition device.
        let surface = unsafe {
            device.factory.CreateSurface(
                width,
                height,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                DXGI_ALPHA_MODE_PREMULTIPLIED,
            )?
        };
        let mut next = Self {
            surface,
            device: Rc::downgrade(device),
            size,
            shared: None,
        };
        next.write(device, source, pitch)?;
        // SAFETY: Publish only a fully initialized surface. Keep the old one
        // attached if the upload or the replacement fails.
        unsafe { visual.SetContent(&next.surface)? };
        *slot = Some(next);
        Ok(())
    }

    fn write(&mut self, device: &SurfaceDevice, source: BgraSource<'_>, pitch: u32) -> Result<()> {
        let pixels = match source {
            BgraSource::Shared(name) => {
                let texture = match self.shared.take() {
                    Some(texture) if texture.name == name => texture,
                    _ => SharedTexture::open(device, name, self.size)?,
                };
                texture.copy(device, &self.surface)?;
                self.shared = Some(texture);
                return Ok(());
            }
            BgraSource::Pixels(pixels) => pixels,
        };
        self.shared = None;
        draw(&self.surface, |destination, offset| {
            let region = atlas_region(offset, self.size)?;
            // SAFETY: The checked buffer covers every row of this exact rectangle.
            // UpdateSubresource consumes the CPU bytes before it returns.
            unsafe {
                device.context.UpdateSubresource(
                    destination,
                    0,
                    Some(&region),
                    pixels.as_ptr().cast(),
                    pitch,
                    0,
                );
                device.context.Flush();
            }
            Ok(())
        })
    }
}

fn row_pitch(width: u32, height: u32, length: usize) -> Result<u32> {
    let pitch = width.checked_mul(4).ok_or(E_INVALIDARG)?;
    if pitch == 0 || height == 0 || u64::from(pitch) * u64::from(height) != length as u64 {
        return Err(E_INVALIDARG.into());
    }
    Ok(pitch)
}

fn atlas_region(offset: POINT, (width, height): (u32, u32)) -> Result<D3D11_BOX> {
    let left = u32::try_from(offset.x).map_err(|_| E_INVALIDARG)?;
    let top = u32::try_from(offset.y).map_err(|_| E_INVALIDARG)?;
    Ok(D3D11_BOX {
        left,
        top,
        front: 0,
        right: left.checked_add(width).ok_or(E_INVALIDARG)?,
        bottom: top.checked_add(height).ok_or(E_INVALIDARG)?,
        back: 1,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bgra_rejects_invalid_byte_counts_before_upload() {
        assert_eq!(row_pitch(3, 2, 24).unwrap(), 12);
        for (width, height, size) in [
            (0, 2, 0),
            (2, 0, 0),
            (3, 2, 23),
            (3, 2, 25),
            (1 << 30, 1, 0),
            (1 << 29, 2, 0),
        ] {
            assert_eq!(
                row_pitch(width, height, size).unwrap_err().code(),
                E_INVALIDARG
            );
        }
    }

    #[test]
    fn bgra_upload_respects_atlas_origin() {
        let region = atlas_region(POINT { x: 111, y: 73 }, (30, 14)).unwrap();
        assert_eq!((region.left, region.top, region.front), (111, 73, 0));
        assert_eq!((region.right, region.bottom, region.back), (141, 87, 1));
        assert!(atlas_region(POINT { x: -1, y: 0 }, (30, 14)).is_err());
    }
}
