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

impl Renderer {
    pub(super) fn outline_texture(device: &wgpu::Device, rows: u32) -> wgpu::Texture {
        device.create_texture(&wgpu::TextureDescriptor {
            label: Some("glyph outlines"),
            size: wgpu::Extent3d { width: crate::text::outline::WIDTH, height: rows, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba32Uint,
            // `COPY_SRC` enables GPU-to-GPU row copies on texture growth so `OutlineStore` can
            // drop its retained CPU texel shadow after upload (`OutlineBacking::Gpu`).
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        })
    }

    /// Hands text's new outline records to the GPU, growing the texture first if they don't fit.
    pub(super) fn upload_outlines(&mut self, device: &wgpu::Device, staging: &Staging, atlas: &mut Atlas) {
        let store = &mut atlas.outlines;
        let max_rows = self.max_texture_dim;
        let variant::Uber::Windfoil { outlines, .. } = &mut self.uber else { return };
        store.limit_rows(max_rows);
        // Rows past the device's limit start again next frame (`limit_rows`); none go up.
        if store.rows() > max_rows { store.clear_dirty(); return; }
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
        }
        let variant::Uber::Windfoil { outlines, .. } = &self.uber else { return };
        store.drain_dirty_rects(|x, y, w, h, bytes| {
            staging.write_texture_rect(outlines, x, y, w, h, bytes);
        });
        if store.backing() == crate::text::OutlineBacking::Cpu && store.has_records() {
            store.set_backing(crate::text::OutlineBacking::Gpu);
        }
    }

    /// Every bind group again, for a new shader or outline texture.
    pub(super) fn rebind_all(&mut self, device: &wgpu::Device) {
        let outlines = self.uber.outlines();
        self.bind_group = Self::bind_group(device, &self.bind_layout, &self.globals, outlines, &self.atlas, &self.stand_in, None);
        for page in 0..self.atlas_pages.len() {
            let texture = &self.atlas_pages[page].0;
            let bind = Self::bind_group(device, &self.bind_layout, &self.globals, outlines, texture, texture, None);
            self.atlas_pages[page].1 = bind;
        }
        for page in 0..self.images.len() {
            let Some((texture, _)) = &self.images[page] else { continue };
            let bind = Self::bind_group(device, &self.bind_layout, &self.globals, outlines, &self.atlas, texture, None);
            if let Some(slot) = &mut self.images[page] { slot.1 = bind; }
        }
        self.rebind_layers(device);
        if let variant::Uber::Windfoil { outlines, fill, .. } = &mut self.uber {
            fill.rebind(device, fill::FillBindings { layout: &self.bind_layout, globals: &self.globals, outlines, stand_in: &self.stand_in });
        }
    }
}
