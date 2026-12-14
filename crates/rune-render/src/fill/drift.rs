//! Diagnostic fill-pass stats and GPU-vs-CPU atlas mask drift readback.

#[cfg(not(target_arch = "wasm32"))]
use crate::{ATLAS_SIZE, Renderer};

/// Whether `RUNE_FILL_STATS` is set, read once per process instead of every frame.
pub(super) fn fill_stats_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("RUNE_FILL_STATS").is_some())
}

/// How far the GPU's atlas fills are from the CPU's (`Renderer::fill_drift`): texels compared,
/// and how many differ by 1, 2, and 3 or more.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Default)]
pub struct FillDrift {
    pub masks: usize,
    pub texels: u64,
    pub off_by: [u64; 3],
    pub max: u8,
}

#[cfg(not(target_arch = "wasm32"))]
impl Renderer {
    /// Reads every atlas page back and compares each mask the GPU filled with what
    /// `text::outline::fill_mask` gives for it, byte for byte. A diagnostic: it blocks on the GPU.
    ///
    /// Non-test builds require `RUNE_FILL_DRIFT=1` so Windfoil atlas pages include `COPY_SRC`.
    #[doc(hidden)]
    pub fn fill_drift(&self, device: &wgpu::Device, queue: &wgpu::Queue, atlas: &rune_text::Atlas) -> FillDrift {
        assert!(
            self.atlas.usage().contains(wgpu::TextureUsages::COPY_SRC),
            "Renderer::fill_drift requires RUNE_FILL_DRIFT=1 (or #[cfg(test)]) so atlas pages include COPY_SRC",
        );
        self.submit_uploads();
        let pages: Vec<&wgpu::Texture> = std::iter::once(self.atlas.as_ref()).chain(self.atlas_pages.iter().map(|(t, _)| t.as_ref())).collect();
        let read = |texture: &wgpu::Texture| -> Vec<u8> {
            let buffer = device.create_buffer(&wgpu::BufferDescriptor { label: Some("fill drift"), size: u64::from(ATLAS_SIZE * ATLAS_SIZE), usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ, mapped_at_creation: false });
            let rows = texture.height();
            let mut encoder = device.create_command_encoder(&Default::default());
            encoder.copy_texture_to_buffer(texture.as_image_copy(), wgpu::TexelCopyBufferInfo { buffer: &buffer, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(ATLAS_SIZE), rows_per_image: Some(rows) } }, wgpu::Extent3d { width: ATLAS_SIZE, height: rows, depth_or_array_layers: 1 });
            queue.submit([encoder.finish()]);
            // A callback never panics: one that did while a failed wait unwinds (wgpu aborts the map
            // then) would abort the process. A failed map shows as `get_mapped_range`'s error.
            let slice = buffer.slice(..);
            slice.map_async(wgpu::MapMode::Read, |_| {});
            rune_gpu::health::poll(device, wgpu::PollType::wait_indefinitely()).expect("poll");
            let out = slice.get_mapped_range().expect("mapped").to_vec();
            buffer.unmap();
            out
        };
        let data: Vec<Vec<u8>> = pages.iter().map(|t| read(t)).collect();
        let mut d = FillDrift::default();
        for (page, [x, y, w, h], cpu) in atlas.gpu_fills() {
            let Some(gpu) = data.get(page as usize) else { continue };
            d.masks += 1;
            for row in 0..h {
                for col in 0..w {
                    let g = gpu[((y + row) * ATLAS_SIZE + x + col) as usize];
                    let c = cpu[(row * w + col) as usize];
                    let off = g.abs_diff(c);
                    d.texels += 1;
                    d.max = d.max.max(off);
                    if off > 0 { d.off_by[usize::from(off.min(3)) - 1] += 1; }
                }
            }
        }
        d
    }
}
