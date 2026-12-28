use rune_gpu::{self as gpu, win_com};
use std::ffi::c_void;

pub const WIDTH: u32 = 800;
pub const HEIGHT: u32 = 600;
const SIZE: gpu::Extent3d = extent(WIDTH, HEIGHT);
const fn extent(width: u32, height: u32) -> gpu::Extent3d {
    gpu::Extent3d {
        width,
        height,
        depth_or_array_layers: 1,
    }
}

fn descriptor(usage: gpu::TextureUsages) -> gpu::TextureDescriptor<'static> {
    gpu::TextureDescriptor {
        label: Some("CEF BGRA"),
        size: SIZE,
        dimension: gpu::TextureDimension::D2,
        format: gpu::TextureFormat::Bgra8Unorm,
        usage,
        mip_level_count: 1,
        sample_count: 1,
        view_formats: &[],
    }
}

pub struct Probe {
    device: gpu::Device,
    queue: gpu::Queue,
    output: gpu::Texture,
    upload: gpu::Texture,
}

impl Probe {
    pub fn new() -> Self {
        let mut desc = gpu::InstanceDescriptor::new_without_display_handle();
        desc.backends = gpu::Backends::DX12;
        let instance = gpu::Instance::new(desc);
        let adapter = instance
            .request_adapter(&Default::default())
            .into_inner()
            .unwrap();
        println!("adapter={}", adapter.get_info().name);
        let (device, queue) = adapter
            .request_device(&Default::default())
            .into_inner()
            .unwrap();
        let desc = descriptor(gpu::TextureUsages::COPY_SRC | gpu::TextureUsages::COPY_DST);
        let output = device.create_texture(&desc);
        let upload = device.create_texture(&desc);
        let probe = Self {
            device,
            queue,
            output,
            upload,
        };
        probe.write(&probe.output, &vec![0; (WIDTH * HEIGHT * 4) as usize]);
        probe
    }

    fn write(&self, texture: &gpu::Texture, data: &[u8]) {
        self.queue.write_texture(
            texture.as_image_copy(),
            data,
            gpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(WIDTH * 4),
                rows_per_image: None,
            },
            SIZE,
        );
    }

    pub fn cpu(&self, data: &[u8]) -> Result<[u8; 4], String> {
        self.write(&self.upload, data);
        self.check(&self.upload)
    }

    // The handle belongs to this CEF callback. Do not cache it or close it.
    pub fn shared(&self, handle: *mut c_void) -> Result<[u8; 4], String> {
        let mut resource: Option<win_com::ID3D12Resource> = None;
        // SAFETY: CEF supplies a live shared texture handle for this call.
        unsafe {
            self.device
                .raw_d3d12_device()
                .OpenSharedHandle(handle, &mut resource)
        }
        .map_err(|e| format!("OpenSharedHandle: {e:?}"))?;
        let resource = resource.ok_or("no texture")?;
        // SAFETY: OpenSharedHandle returned an owned ID3D12Resource.
        let d = unsafe { resource.GetDesc() };
        if (d.Width, d.Height, d.Format)
            != (
                u64::from(WIDTH),
                HEIGHT,
                win_com::DXGI_FORMAT_B8G8R8A8_UNORM,
            )
            || d.SampleDesc.Count != 1
            || d.MipLevels != 1
            || d.DepthOrArraySize != 1
        {
            return Err("unexpected shared texture descriptor".into());
        }
        let source = self.device.texture_from_d3d12(
            resource,
            &descriptor(gpu::TextureUsages::COPY_SRC),
            win_com::D3D12_RESOURCE_STATE_COMMON,
        );
        self.check(&source)
    }

    // Leave a 160 x 120 hole for terminal UI. Block until the readback completes
    // so the GPU is finished with CEF's source before the callback returns.
    fn check(&self, source: &gpu::Texture) -> Result<[u8; 4], String> {
        let mut encoder = self.device.create_command_encoder(&Default::default());
        for (x, y, w, h) in [
            (0, 0, 800, 240),
            (0, 240, 320, 120),
            (480, 240, 320, 120),
            (0, 360, 800, 240),
        ] {
            let mut from = source.as_image_copy();
            from.origin = gpu::Origin3d { x, y, z: 0 };
            let mut to = self.output.as_image_copy();
            to.origin = from.origin;
            encoder.copy_texture_to_texture(from, to, extent(w, h));
        }
        let stride = (WIDTH * 4).next_multiple_of(gpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let buffer = self.device.create_buffer(&gpu::BufferDescriptor {
            label: Some("OSR readback"),
            size: u64::from(stride * HEIGHT),
            usage: gpu::BufferUsages::COPY_DST | gpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        encoder.copy_texture_to_buffer(
            self.output.as_image_copy(),
            gpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: gpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(stride),
                    rows_per_image: None,
                },
            },
            SIZE,
        );
        self.queue.submit([encoder.finish()]);
        let (tx, rx) = std::sync::mpsc::channel();
        buffer
            .slice(..)
            .map_async(gpu::MapMode::Read, move |result| {
                let _ = tx.send(result);
            });
        self.device
            .poll(gpu::PollType::wait_indefinitely())
            .map_err(|e| e.to_string())?;
        rx.recv()
            .map_err(|e| e.to_string())?
            .map_err(|e| e.to_string())?;
        let bytes = buffer
            .slice(..)
            .get_mapped_range()
            .map_err(|e| e.to_string())?;
        let pixel = |x: u32, y: u32| -> [u8; 4] {
            let start = (y * stride + x * 4) as usize;
            bytes[start..start + 4].try_into().unwrap()
        };
        let color = pixel(319, 300);
        if [pixel(480, 300), pixel(400, 239), pixel(400, 360)] != [color; 3]
            || [
                pixel(320, 300),
                pixel(479, 300),
                pixel(400, 240),
                pixel(400, 359),
            ] != [[0; 4]; 4]
        {
            return Err("unexpected hole boundary".into());
        }
        Ok(color)
    }
}
