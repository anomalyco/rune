//! The outline store's texture (`text::OutlineStore`, binding 4 of the Windfoil shader): its
//! changed rows go up with each frame's uploads, and when the store outgrows it a taller one
//! replaces it and every bind group is made again.

use rune_staging::Staging;

use super::*;

#[cfg(test)]
#[path = "texture_limit_tests.rs"]
mod texture_limit_tests;

/// Rows the texture starts with (256 KB).
pub(super) const MIN_ROWS: u32 = 16;

/// On non-Apple targets (`DX12`, `Vulkan`, `WebGPU`, `GL`), outline textures already live in
/// GPU-private memory, so enabling `COPY_SRC` lets growth copy existing rows GPU-to-GPU and drop
/// the retained CPU texel shadow (`OutlineBacking::Gpu`). On Apple Silicon native Metal, omitting
/// `COPY_SRC` keeps `outline_texture` in `MTLStorageMode::Shared` for zero-blit `replaceRegion`.
const GPU_OUTLINE_BACKING: bool = !cfg!(target_vendor = "apple");

impl Renderer {
    pub(super) fn outline_texture(device: &wgpu::Device, rows: u32) -> wgpu::Texture {
        let usage = if GPU_OUTLINE_BACKING {
            wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::COPY_SRC
        } else {
            wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST
        };
        device.create_texture(&wgpu::TextureDescriptor {
            label: Some("glyph outlines"),
            size: wgpu::Extent3d { width: crate::text::outline::WIDTH, height: rows, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba32Uint,
            usage,
            view_formats: &[],
        })
    }

    /// Hands text's new outline records to the GPU, growing the texture first if they don't fit.
    /// Returns `true` when the outline texture grew or received dirty texels.
    pub(super) fn upload_outlines(&mut self, device: &wgpu::Device, staging: &Staging, atlas: &mut Atlas) -> bool {
        let store = &mut atlas.outlines;
        let max_rows = self.max_texture_dim;
        let variant::Uber::Windfoil { outlines, .. } = &mut self.uber else { return false };
        store.limit_rows(max_rows);
        // Rows past the device's limit start again next frame (`limit_rows`); none go up.
        if store.rows() > max_rows { store.clear_dirty(); return false; }
        let mut mutated = false;
        if store.rows() > outlines.height() {
            let new_rows = store.rows().next_power_of_two().min(max_rows);
            let grown = Self::outline_texture(device, new_rows);
            let old = std::mem::replace(outlines, grown);
            if store.has_full_cpu_texels() {
                store.invalidate();
            } else {
                let copy_rows = store.gpu_uploaded_rows().min(old.height());
                if copy_rows > 0 {
                    staging.copy_texture_rows(&old, outlines, copy_rows);
                }
            }
            self.rebind_all(device);
            mutated = true;
        }
        let variant::Uber::Windfoil { outlines, .. } = &self.uber else { return mutated };
        store.drain_dirty_rects(|x, y, w, h, bytes| {
            mutated = true;
            staging.write_texture_rect(outlines, x, y, w, h, bytes);
        });
        mutated
    }

    /// Transitions `OutlineStore` to [`crate::text::OutlineBacking::Gpu`] after `fill_atlas` has
    /// finished consuming CPU texels (e.g. `RUNE_FILL_RECORD`), dropping the CPU shadow to `0 B`.
    pub(super) fn release_cpu_outlines(atlas: &mut Atlas, retain_cpu: bool) {
        if GPU_OUTLINE_BACKING
            && !retain_cpu
            && !crate::text::fill_bench::is_recording()
            && atlas.outlines.backing() == crate::text::OutlineBacking::Cpu
            && atlas.outlines.has_records()
        {
            atlas.outlines.set_backing(crate::text::OutlineBacking::Gpu);
        }
    }

    /// Every bind group again, for a new shader or outline texture.
    pub(super) fn rebind_all(&mut self, device: &wgpu::Device) {
        let outlines = self.uber.outlines();
        self.bind_group = Self::bind_group(device, &self.bind_layout, &self.globals, outlines, &self.atlas, &self.stand_in, &self.image_sampler, None);
        for page in 0..self.atlas_pages.len() {
            let texture = &self.atlas_pages[page].0;
            let bind = Self::bind_group(device, &self.bind_layout, &self.globals, outlines, texture, texture, &self.image_sampler, None);
            self.atlas_pages[page].1 = bind;
        }
        for page in 0..self.images.len() {
            let Some((texture, _)) = &self.images[page] else { continue };
            let bind = Self::bind_group(device, &self.bind_layout, &self.globals, outlines, &self.atlas, texture, &self.image_sampler, None);
            if let Some(slot) = &mut self.images[page] { slot.1 = bind; }
        }
        self.disarm_pose();
        self.rebind_layers(device);
        if let variant::Uber::Windfoil { outlines, fill, .. } = &mut self.uber {
            fill.rebind(device, fill::FillBindings { layout: &self.bind_layout, globals: &self.globals, outlines, stand_in: &self.stand_in, image_sampler: &self.image_sampler });
        }
    }
}
