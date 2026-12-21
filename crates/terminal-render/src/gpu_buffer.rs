/// Reusable grow-only vertex/instance GPU buffer helper.
#[derive(Default)]
pub(crate) struct UploadBuffer(Option<rune_gpu::Buffer>);

impl UploadBuffer {
    pub(crate) fn upload(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        label: &'static str,
        bytes: &[u8],
    ) {
        if bytes.is_empty() {
            return;
        }
        let size = bytes.len() as u64;
        if self.0.as_ref().is_none_or(|buffer| buffer.size() < size) {
            self.0 = Some(device.create_buffer(&rune_gpu::BufferDescriptor {
                label: Some(label),
                size: size.next_power_of_two(),
                usage: rune_gpu::BufferUsages::COPY_DST | rune_gpu::BufferUsages::VERTEX,
                mapped_at_creation: false,
            }));
        }
        queue.write_buffer(self.0.as_ref().unwrap(), 0, bytes);
    }

    pub(crate) fn buffer(&self) -> Option<&rune_gpu::Buffer> {
        self.0.as_ref()
    }
}
