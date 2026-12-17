//! Diagnostic fill-pass stats and GPU-vs-CPU atlas mask drift readback.

#[cfg(not(target_arch = "wasm32"))]
use rune_paint::atlas::FillDriftSource;

#[cfg(not(target_arch = "wasm32"))]
use crate::{ATLAS_SIZE, GlyphAtlas, Renderer};

/// Whether `RUNE_FILL_STATS` is set, read once per process instead of every frame.
pub(super) fn fill_stats_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("RUNE_FILL_STATS").is_some())
}

/// Whether `RUNE_FILL_DRIFT` is set, read once per process instead of every frame.
pub(crate) fn fill_drift_enabled() -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        false
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ENABLED.get_or_init(|| std::env::var_os("RUNE_FILL_DRIFT").is_some())
    }
}

/// How far the GPU's atlas fills are from the CPU's (`Renderer::fill_drift` /
/// `Renderer::fill_drift_with_text`): masks and texels compared, how many differ by 1, 2, and 3 or
/// more, maximum per-texel difference, and how many GPU-filled masks had no available CPU
/// reference.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FillDrift {
    pub masks: usize,
    pub texels: u64,
    pub off_by: [u64; 3],
    pub max: u8,
    /// GPU-filled masks whose CPU reference could not be produced (for example because
    /// `OutlineBacking::Gpu` dropped CPU outline texels or a settled `Residency::GpuMask`
    /// released its outline epoch).
    pub unavailable: usize,
}

impl FillDrift {
    /// Whether at least one GPU-filled mask was compared against a CPU reference.
    #[inline]
    pub const fn has_comparisons(&self) -> bool {
        self.masks > 0
    }

    /// Whether every GPU-filled mask had a valid CPU reference to compare against.
    #[inline]
    pub const fn is_complete(&self) -> bool {
        self.unavailable == 0
    }

    /// Whether at least one mask was compared, none were unavailable, and every compared texel
    /// matched with zero drift.
    #[inline]
    pub const fn is_exact(&self) -> bool {
        self.masks > 0 && self.unavailable == 0 && self.max == 0
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Renderer {
    /// Reads every atlas page back and compares each mask the GPU filled with what
    /// `text::outline::fill_mask` gives for it, byte for byte. A diagnostic: it blocks on the GPU.
    ///
    /// Non-test builds require `RUNE_FILL_DRIFT=1` so Windfoil atlas pages include `COPY_SRC` and
    /// CPU outline texels stay retained after upload. Masks whose CPU outline texels were dropped
    /// (`OutlineBacking::Gpu`) or promoted to settled `Residency::GpuMask` are counted in
    /// [`FillDrift::unavailable`] rather than compared against blank masks; call
    /// [`Self::fill_drift_with_text`] to reconstruct them on demand from font blobs.
    #[doc(hidden)]
    pub fn fill_drift(&self, device: &rune_gpu::Device, queue: &rune_gpu::Queue, atlas: &dyn GlyphAtlas) -> FillDrift {
        let (fills, unavailable) = atlas.gpu_fills_with_unavailable();
        self.compare_gpu_fills(device, queue, fills, unavailable)
    }

    /// Like [`Self::fill_drift`], reconstructing CPU reference masks from `text`'s font blobs when
    /// `OutlineBacking::Gpu` dropped CPU outline texels or an idle epoch promoted
    /// `Residency::Filled` entries to settled `Residency::GpuMask`.
    #[doc(hidden)]
    pub fn fill_drift_with_text(
        &self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        text: &dyn FillDriftSource,
    ) -> FillDrift {
        let (fills, unavailable) = text.gpu_fills_reconstructed();
        self.compare_gpu_fills(device, queue, fills, unavailable)
    }

    fn compare_gpu_fills(
        &self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        fills: Vec<(u16, [u32; 4], Vec<u8>)>,
        unavailable: usize,
    ) -> FillDrift {
        assert!(
            self.atlas.usage().contains(rune_gpu::TextureUsages::COPY_SRC),
            "Renderer::fill_drift requires RUNE_FILL_DRIFT=1 (or #[cfg(test)]) so atlas pages include COPY_SRC",
        );
        self.submit_uploads();
        if fills.is_empty() {
            return FillDrift {
                unavailable,
                ..FillDrift::default()
            };
        }
        let pages: Vec<&rune_gpu::Texture> = std::iter::once(self.atlas.as_ref())
            .chain(self.atlas_pages.iter().map(|(t, _)| t.as_ref()))
            .collect();
        let read = |texture: &rune_gpu::Texture| -> (u32, Vec<u8>) {
            let rows = texture.height();
            let size = u64::from(ATLAS_SIZE) * u64::from(rows);
            let buffer = device.create_buffer(&rune_gpu::BufferDescriptor {
                label: Some("fill drift"),
                size,
                usage: rune_gpu::BufferUsages::COPY_DST | rune_gpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            });
            let mut encoder = device.create_command_encoder(&Default::default());
            encoder.copy_texture_to_buffer(
                texture.as_image_copy(),
                rune_gpu::TexelCopyBufferInfo {
                    buffer: &buffer,
                    layout: rune_gpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(ATLAS_SIZE),
                        rows_per_image: Some(rows),
                    },
                },
                rune_gpu::Extent3d {
                    width: ATLAS_SIZE,
                    height: rows,
                    depth_or_array_layers: 1,
                },
            );
            queue.submit([encoder.finish()]);
            // A callback never panics: one that did while a failed wait unwinds (wgpu aborts the map
            // then) would abort the process. A failed map shows as `get_mapped_range`'s error.
            let slice = buffer.slice(..);
            slice.map_async(rune_gpu::MapMode::Read, |_| {});
            rune_gpu::health::poll(device, rune_gpu::PollType::wait_indefinitely()).expect("poll");
            let out = slice.get_mapped_range().expect("mapped").to_vec();
            buffer.unmap();
            (rows, out)
        };
        let data: Vec<(u32, Vec<u8>)> = pages.iter().map(|t| read(t)).collect();
        let mut d = FillDrift {
            unavailable,
            ..FillDrift::default()
        };
        for (page, [x, y, w, h], cpu) in fills {
            let Some((page_rows, gpu)) = data.get(page as usize) else {
                d.unavailable += 1;
                continue;
            };
            if w == 0
                || h == 0
                || x.checked_add(w).is_none_or(|end| end > ATLAS_SIZE)
                || y.checked_add(h).is_none_or(|end| end > *page_rows)
                || (w as usize).checked_mul(h as usize) != Some(cpu.len())
            {
                d.unavailable += 1;
                continue;
            }
            d.masks += 1;
            for row in 0..h {
                for col in 0..w {
                    let g = gpu[((y + row) * ATLAS_SIZE + x + col) as usize];
                    let c = cpu[(row * w + col) as usize];
                    let off = g.abs_diff(c);
                    d.texels += 1;
                    d.max = d.max.max(off);
                    if off > 0 {
                        d.off_by[usize::from(off.min(3)) - 1] += 1;
                    }
                }
            }
        }
        d
    }
}

#[cfg(test)]
#[path = "drift_tests.rs"]
mod drift_tests;
