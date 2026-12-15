//! The outline store's texture (`text::OutlineStore`, binding 4 of the Windfoil shader): its
//! changed rows go up with each frame's uploads, and when the store outgrows it a taller one
//! replaces it and every bind group is made again.

use rune_staging::Staging;

use super::*;


/// Rows the texture starts with (64 KiB), matching [`rune_text::outline::OutlineStore::MIN_ROWS`].
pub const MIN_ROWS: u32 = rune_text::outline::OutlineStore::MIN_ROWS;

/// On non-Apple targets (`DX12`, `Vulkan`, `WebGPU`, `GL`), outline textures already live in
/// GPU-private memory, so enabling `COPY_SRC` lets growth copy existing rows GPU-to-GPU and drop
/// the retained CPU texel shadow (`OutlineBacking::Gpu`). On Apple Silicon native Metal, omitting
/// `COPY_SRC` keeps `outline_texture` in `MTLStorageMode::Shared` for zero-blit `replaceRegion`.
const GPU_OUTLINE_BACKING: bool = !cfg!(target_vendor = "apple");

/// Whether the Windfoil outline texture (`cur_rows` tall) needs growth or shrink for `rows` live
/// outline rows under `max_rows` and `gpu_outline_backing`, preserving Apple CPU-backed 4×
/// hysteresis shrink vs non-Apple GPU-backed idle-deferred shrink identically.
#[inline]
pub(crate) fn outline_resize_needed(
    cur_rows: u32,
    rows: u32,
    max_rows: u32,
    has_full_cpu_texels: bool,
    gpu_outline_backing: bool,
) -> bool {
    if rows > max_rows {
        return false;
    }
    let min_rows = MIN_ROWS.min(max_rows);
    let target_rows = rows.max(min_rows).next_power_of_two().min(max_rows);
    rows > cur_rows
        || (rows == 0 && cur_rows > min_rows)
        || (!gpu_outline_backing
            && cur_rows >= target_rows.saturating_mul(4)
            && has_full_cpu_texels)
}

/// Whether `store` has pending dirty outline texels or requires Windfoil outline texture
/// resize/shrink against `(cur_rows, max_rows, gpu_outline_backing)`.
#[inline]
pub(crate) fn outline_store_needs_upload(
    store: &rune_text::outline::OutlineStore,
    cur_rows: u32,
    max_rows: u32,
    gpu_outline_backing: bool,
    staging_lost: bool,
) -> bool {
    let rows = store.rows();
    if outline_resize_needed(
        cur_rows,
        rows,
        max_rows,
        store.has_full_cpu_texels(),
        gpu_outline_backing,
    ) {
        return true;
    }
    if store.backing() == rune_text::OutlineBacking::Gpu {
        store.has_dirty_texels()
            || store.used_len() > store.gpu_uploaded_texels()
            || store.cpu_texel_bytes() > 0
    } else {
        store.has_dirty_texels() || (staging_lost && store.has_records())
    }
}

impl Renderer {
    /// Whether `store` requires Windfoil adoption, outline texture resize/shrink, or pending
    /// dirty-texel upload on this frame. Steady frames return `false` in O(1) so
    /// `prepare_inner_impl` skips `FrameStage::GlyphAtlas`.
    #[inline]
    pub(crate) fn outlines_need_upload(
        &self,
        store: &rune_text::outline::OutlineStore,
        staging_lost: bool,
    ) -> bool {
        let Some(cur_rows) = self.uber.outlines().map(wgpu::Texture::height) else {
            return store.has_records()
                && self.uber.support() != rune_text::outline::Support::Unavailable;
        };
        outline_store_needs_upload(
            store,
            cur_rows,
            self.max_texture_dim,
            GPU_OUTLINE_BACKING,
            staging_lost,
        )
    }

    pub fn outline_texture(device: &wgpu::Device, rows: u32) -> wgpu::Texture {
        let usage = if GPU_OUTLINE_BACKING {
            wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::COPY_SRC
        } else {
            wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST
        };
        device.create_texture(&wgpu::TextureDescriptor {
            label: Some("glyph outlines"),
            size: wgpu::Extent3d { width: rune_text::outline::WIDTH, height: rows, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba32Uint,
            usage,
            view_formats: &[],
        })
    }

    /// Hands text's new outline records to the GPU, growing the texture if they don't fit or
    /// shrinking it when emptied / below `height / 4` (4× hysteresis). Returns `true` when the
    /// outline texture resized or received dirty texels.
    pub fn upload_outlines(&mut self, device: &wgpu::Device, staging: &Staging, atlas: &mut Atlas) -> bool {
        let store = &mut atlas.outlines;
        let max_rows = self.max_texture_dim;
        let Some(cur_rows) = self.uber.outlines().map(wgpu::Texture::height) else { return false };
        store.limit_rows(max_rows);
        // Rows past the device's limit start again next frame (`limit_rows`); none go up.
        let rows = store.rows();
        if rows > max_rows { store.clear_dirty(); return false; }
        let min_rows = MIN_ROWS.min(max_rows);
        let target_rows = rows.max(min_rows).next_power_of_two().min(max_rows);
        let needs_resize = outline_resize_needed(
            cur_rows,
            rows,
            max_rows,
            store.has_full_cpu_texels(),
            GPU_OUTLINE_BACKING,
        );
        if !needs_resize
            && !store.has_dirty_texels()
            && (store.backing() == rune_text::OutlineBacking::Cpu
                || (store.used_len() == store.gpu_uploaded_texels()
                    && store.cpu_texel_bytes() == 0))
        {
            self.uploads.outline_used_rows = rows;
            return false;
        }
        let mut mutated = false;
        if rows > cur_rows {
            self.submit_fills();
            if let variant::Uber::Windfoil { outlines, .. } = &mut self.uber {
                let grown = rune_staging::OwnedTexture::from(Self::outline_texture(device, target_rows));
                let old = std::mem::replace(outlines, grown);
                if store.has_full_cpu_texels() {
                    store.invalidate();
                } else {
                    let copy_rows = store.gpu_uploaded_rows().min(old.height());
                    if copy_rows > 0 {
                        staging.copy_texture_rows(&old, outlines, copy_rows);
                    }
                }
            }
            self.rebind_all(device);
            mutated = true;
        } else if rows == 0 && cur_rows > min_rows {
            // Emptied outline store: shrink straight back to `MIN_ROWS` on all backends with zero `COPY_SRC`.
            self.submit_fills();
            if let variant::Uber::Windfoil { outlines, .. } = &mut self.uber {
                *outlines = Self::outline_texture(device, min_rows).into();
            }
            self.rebind_all(device);
            mutated = true;
        } else if !GPU_OUTLINE_BACKING && cur_rows >= target_rows.saturating_mul(4) && store.has_full_cpu_texels() {
            // Apple / CPU-backed 4× hysteresis shrink: re-upload the smaller prefix via zero-blit
            // `replaceRegion` without adding `COPY_SRC`. Non-Apple GPU-backed stores defer
            // non-empty 4× shrink to `shrink_idle_outlines` on `trim_unused` / `give_back`.
            self.submit_fills();
            if let variant::Uber::Windfoil { outlines, .. } = &mut self.uber {
                *outlines = Self::outline_texture(device, target_rows).into();
                store.invalidate();
            }
            self.rebind_all(device);
            mutated = true;
        }
        self.uploads.outline_used_rows = rows;
        let variant::Uber::Windfoil { outlines, .. } = &self.uber else { return mutated };
        store.drain_dirty_rects(|x, y, w, h, bytes| {
            mutated = true;
            staging.write_texture_rect(outlines, x, y, w, h, bytes);
        });
        mutated
    }

    /// Shrinks an oversized Windfoil GPU outline texture during idle rest (`give_back` /
    /// `trim_unused`) when `OutlineStore::rows()` has dropped to `0` (all backends, zero
    /// `COPY_SRC`) or below `height / 4` (non-Apple `GPU_OUTLINE_BACKING`, copying live rows
    /// `0..used_rows` GPU-to-GPU before rebinding).
    pub(crate) fn shrink_idle_outlines(&mut self) -> bool {
        let Some(cur_rows) = self.uber.outlines().map(wgpu::Texture::height) else {
            return false;
        };
        let max_rows = self.max_texture_dim;
        let min_rows = MIN_ROWS.min(max_rows);
        let used_rows = self.uploads.outline_used_rows;
        let target_rows = used_rows.max(min_rows).next_power_of_two().min(max_rows);
        let shrink_empty = used_rows == 0 && cur_rows > min_rows;
        let shrink_hysteresis = GPU_OUTLINE_BACKING && cur_rows >= target_rows.saturating_mul(4);
        if !shrink_empty && !shrink_hysteresis {
            return false;
        }
        let Some(device) = self.live_device_for_trim() else { return false };
        let new_rows = if shrink_empty { min_rows } else { target_rows };
        let staging = if !shrink_empty && used_rows > 0 {
            let Some(s) = self.uploads.staging.clone() else { return false };
            Some(s)
        } else {
            None
        };
        self.submit_fills();
        let old = if let variant::Uber::Windfoil { outlines, .. } = &mut self.uber {
            let shrunk = rune_staging::OwnedTexture::from(Self::outline_texture(&device, new_rows));
            let old = std::mem::replace(outlines, shrunk);
            if let Some(s) = &staging {
                let copy_rows = used_rows.min(old.height()).min(new_rows);
                if copy_rows > 0 {
                    s.copy_texture_rows(&old, outlines, copy_rows);
                }
            }
            Some(old)
        } else {
            None
        };
        if old.is_some() {
            self.rebind_all(&device);
            self.rebind_spare_targets_for_shrink(&device);
            self.rebind_active_composites(&device);
            self.refresh_layer_bindings(&device);
            self.layers.bump_atlas_structural_gen();
            if let Some(s) = staging {
                s.submit();
            }
            drop(old);
            return true;
        }
        false
    }

    /// Syncs the last-seen [`rune_text::outline::OutlineStore::rows`] count before idle trim
    /// (`trim_unused` / `give_back`) so [`Self::shrink_idle_outlines`] immediately reclaims a
    /// settled outline store released during `TextSystem::trim_unused` or `TextSystem::rest`.
    pub fn sync_outline_used_rows(&mut self, rows: u32) {
        self.uploads.outline_used_rows = rows;
    }

    /// Shrinks oversized glyph atlas pages and idle Windfoil outline textures during `trim_unused`
    /// and `give_back`, refreshing live layer bindings and releasing stale spare views.
    pub(crate) fn shrink_idle_text_textures(&mut self) {
        self.shrink_oversized_glyph_atlas();
        self.shrink_idle_outlines();
        #[cfg(not(target_arch = "wasm32"))]
        self.trim_damage_unused();
    }

    /// Transitions `OutlineStore` to `OutlineBacking::Gpu` after `fill_atlas` has
    /// finished consuming CPU texels (e.g. `RUNE_FILL_RECORD` / `RUNE_FILL_DRIFT`), dropping the
    /// CPU shadow to `0 B`.
    pub fn release_cpu_outlines(atlas: &mut Atlas, retain_cpu: bool) {
        if GPU_OUTLINE_BACKING
            && !retain_cpu
            && !fill::fill_drift_enabled()
            && !rune_text::fill_bench::is_recording()
            && atlas.outlines.backing() == rune_text::OutlineBacking::Cpu
            && atlas.outlines.has_records()
        {
            atlas.outlines.set_backing(rune_text::OutlineBacking::Gpu);
        }
    }

    /// Every bind group again, for a new shader or outline texture.
    pub fn rebind_all(&mut self, device: &wgpu::Device) {
        self.uploads.block_images.bind_gen = self.uploads.block_images.bind_gen.wrapping_add(1);
        let outlines = self.uber.outlines();
        self.bind_group = Self::bind_group(device, &self.bind_layout, &self.globals, outlines, &self.atlas, &self.stand_in, &self.image_sampler, None);
        for page in 0..self.atlas_pages.len() {
            let texture = &self.atlas_pages[page].0;
            let bind = Self::bind_group(device, &self.bind_layout, &self.globals, outlines, texture, texture, &self.image_sampler, None);
            self.atlas_pages[page].1 = bind;
        }
        for page in 0..self.images.len() {
            let Some((texture, _)) = &self.images[page] else { continue };
            let mip = self.uploads.block_images.mip_levels.get(page).copied().unwrap_or(0);
            let bind = Self::image_bind_group_mip(device, &self.bind_layout, &self.globals, outlines, &self.atlas, texture, &self.image_sampler, None, mip);
            if let Some(slot) = &mut self.images[page] { slot.1 = bind; }
        }
        self.disarm_pose();
        self.rebind_layers(device);
        if let variant::Uber::Windfoil { outlines, fill, .. } = &mut self.uber {
            fill.rebind(device, fill::FillBindings { layout: &self.bind_layout, globals: &self.globals, outlines, stand_in: &self.stand_in, image_sampler: &self.image_sampler });
        }
    }
}

#[cfg(test)]
#[path = "outlines_tests.rs"]
mod outlines_tests;
