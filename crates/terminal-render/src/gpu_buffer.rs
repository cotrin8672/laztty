/// Reusable grow-only vertex/instance GPU buffer helper.
#[derive(Default)]
pub(crate) struct UploadBuffer(Option<wgpu::Buffer>);

impl UploadBuffer {
    pub(crate) fn upload(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        label: &'static str,
        bytes: &[u8],
    ) {
        if bytes.is_empty() {
            return;
        }
        let size = bytes.len() as u64;
        if self.0.as_ref().is_none_or(|buffer| buffer.size() < size) {
            self.0 = Some(device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size: size.next_power_of_two(),
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::VERTEX,
                mapped_at_creation: false,
            }));
        }
        queue.write_buffer(self.0.as_ref().unwrap(), 0, bytes);
    }

    pub(crate) fn buffer(&self) -> Option<&wgpu::Buffer> {
        self.0.as_ref()
    }
}
