//! Browser views upload directly to the composition atlas on the UI thread.
mod shared;
use super::{SurfaceDevice, draw};
use laztty_geometry::PixelRect;
use shared::SharedTexture;
use std::rc::{Rc, Weak};
use windows::{
    Win32::{
        Foundation::{E_INVALIDARG, POINT, RECT},
        Graphics::{
            Direct3D11::{D3D11_BOX, ID3D11Resource},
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
        tiles: &[PixelRect],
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
            return current.write(device, source, pitch, tiles);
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
        next.write(device, source, pitch, tiles)?;
        // SAFETY: Publish only a fully initialized surface. Keep the old one
        // attached if the upload or the replacement fails.
        unsafe { visual.SetContent(&next.surface)? };
        *slot = Some(next);
        Ok(())
    }

    fn write(
        &mut self,
        device: &SurfaceDevice,
        source: BgraSource<'_>,
        pitch: u32,
        tiles: &[PixelRect],
    ) -> Result<()> {
        let pixels = match source {
            BgraSource::Shared(name) => {
                let texture = match self.shared.take() {
                    Some(texture) if texture.name == name => texture,
                    _ => SharedTexture::open(device, name, self.size)?,
                };
                texture.copy(device, &self.surface, self.size, tiles)?;
                self.shared = Some(texture);
                return Ok(());
            }
            BgraSource::Pixels(pixels) => pixels,
        };
        self.shared = None;
        draw_tiles(
            device,
            &self.surface,
            self.size,
            tiles,
            |destination, region, source| {
                let start = u64::from(source.top) * u64::from(pitch) + u64::from(source.left) * 4;
                let bytes = &pixels[usize::try_from(start).map_err(|_| E_INVALIDARG)?..];
                // SAFETY: source is clipped to the checked buffer, with full row pitch.
                unsafe {
                    device.context.UpdateSubresource(
                        destination,
                        0,
                        Some(&region),
                        bytes.as_ptr().cast(),
                        pitch,
                        0,
                    );
                }
                Ok(())
            },
        )
    }
}

/// A virtual page is a set of runs cut from one full-size texture. Initialize
/// only this allocation in the shared atlas, never the neighboring surfaces.
fn draw_tiles(
    device: &SurfaceDevice,
    surface: &IDCompositionSurface,
    size: (u32, u32),
    tiles: &[PixelRect],
    mut copy: impl FnMut(&ID3D11Resource, D3D11_BOX, D3D11_BOX) -> Result<()>,
) -> Result<()> {
    draw(surface, |destination, offset| {
        let atlas = atlas_region(offset, size)?;
        if tiles.is_empty() {
            copy(destination, atlas, atlas_region(POINT::default(), size)?)?;
        } else {
            let mut view = None;
            let rect = RECT {
                left: offset.x,
                top: offset.y,
                right: i32::try_from(atlas.right).map_err(|_| E_INVALIDARG)?,
                bottom: i32::try_from(atlas.bottom).map_err(|_| E_INVALIDARG)?,
            };
            // SAFETY: BeginDraw supplies a live render target until EndDraw.
            unsafe {
                device
                    .device11
                    .CreateRenderTargetView(destination, None, Some(&mut view))?;
                device
                    .context
                    .ClearView(&view.ok_or(E_INVALIDARG)?, &[0.; 4], Some(&[rect]));
            }
            for tile in tiles {
                let src = D3D11_BOX {
                    left: tile.left.cast_unsigned(),
                    top: tile.top.cast_unsigned(),
                    front: 0,
                    right: tile.right.cast_unsigned().min(size.0),
                    bottom: tile.bottom.cast_unsigned().min(size.1),
                    back: 1,
                };
                if src.left >= src.right || src.top >= src.bottom {
                    continue;
                }
                let dst = D3D11_BOX {
                    left: atlas.left + src.left,
                    top: atlas.top + src.top,
                    right: atlas.left + src.right,
                    bottom: atlas.top + src.bottom,
                    ..src
                };
                copy(destination, dst, src)?;
            }
        }
        // SAFETY: all copies have been submitted on this device's UI context.
        unsafe { device.context.Flush() };
        Ok(())
    })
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
