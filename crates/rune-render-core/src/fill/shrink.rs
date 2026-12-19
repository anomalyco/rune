//! Hysteresis and empty-atlas shrink passes for glyph atlas GPU pages.

#[cfg(any(target_arch = "wasm32", test, feature = "test-hooks"))]
use super::GlyphAtlas;
use super::{ATLAS_START_ROWS, GPU_ATLAS_COPY_ON_SHRINK, Renderer, variant};

impl Renderer {
    /// 4× hysteresis shrink of oversized glyph atlas GPU pages during `trim_unused` / `give_back`:
    /// copies live rows `0..used_rows` into a smaller power-of-two page
    /// (`ATLAS_START_ROWS..=ATLAS_SIZE`), rebinds, and releases the oversized texture immediately.
    ///
    /// On native non-Apple backends, copies GPU-to-GPU via `COPY_SRC`. On physical Apple Silicon
    /// native Metal (`rune_gpu::uses_shared_textures`), copies live rows directly in unified
    /// `MTLStorageMode::Shared` memory via `staging.try_copy_texture_rows` (`getBytes` +
    /// `replaceRegion`, zero `COPY_SRC`, zero `MTLBlitCommandEncoder`) once the source texture is
    /// idle, leaving the existing page intact if the GPU is still reading it.
    pub(crate) fn shrink_oversized_glyph_atlas(&mut self) -> bool {
        let Some(staging) = self.uploads.staging.clone() else { return false };
        let Some(device) = self.live_device_for_trim() else { return false };
        let shared_textures = rune_gpu::uses_shared_textures(&device);
        let allow_gpu_copy = GPU_ATLAS_COPY_ON_SHRINK && self.allow_atlas_t2t_copy;
        if !allow_gpu_copy && !shared_textures {
            return false;
        }
        let mut rebind_page0 = false;
        let mut page_replaced = false;
        let mut copied = false;

        if let Some(&used0) = self.uploads.atlas_used_rows.first() {
            let target0 = variant::windfoil_warm::checked_atlas_rows_pow2(used0, ATLAS_START_ROWS);
            let can_gpu_copy = self.allow_atlas_t2t_copy
                && self.atlas.usage().contains(rune_gpu::TextureUsages::COPY_SRC);
            if self.atlas.height() >= target0.saturating_mul(4) && (can_gpu_copy || shared_textures) {
                self.submit_fills();
                if can_gpu_copy || used0 == 0 || rune_gpu::is_shared_texture_idle(&self.atlas) {
                    let shrunk = rune_staging::OwnedTexture::from(self.new_atlas_texture(&device, target0));
                    if used0 == 0 {
                        self.atlas = shrunk;
                        self.uploads.set_atlas_page_state(0, (0, 0));
                        rebind_page0 = true;
                    } else if staging.try_copy_texture_rows(&self.atlas, &shrunk, used0) {
                        self.atlas = shrunk;
                        copied |= staging.busy();
                        rebind_page0 = true;
                    }
                }
            }
        }
        for index in 0..self.atlas_pages.len() {
            let Some(&used) = self.uploads.atlas_used_rows.get(index + 1) else { continue };
            let target = variant::windfoil_warm::checked_atlas_rows_pow2(used, ATLAS_START_ROWS);
            let can_gpu_copy = self.allow_atlas_t2t_copy
                && self.atlas_pages[index].0.usage().contains(rune_gpu::TextureUsages::COPY_SRC);
            if self.atlas_pages[index].0.height() >= target.saturating_mul(4)
                && (can_gpu_copy || shared_textures)
            {
                self.submit_fills();
                if can_gpu_copy
                    || used == 0
                    || rune_gpu::is_shared_texture_idle(&self.atlas_pages[index].0)
                {
                    let texture = rune_staging::OwnedTexture::from(self.new_atlas_texture(&device, target));
                    let ok = used == 0
                        || staging.try_copy_texture_rows(&self.atlas_pages[index].0, &texture, used);
                    if ok {
                        let bind = Self::bind_group(
                            &device,
                            &self.bind_layout,
                            &self.globals,
                            &self.spatial_buf,
                            self.uber.outlines(),
                            &texture,
                            &texture,
                            &self.image_sampler,
                            None,
                        );
                        self.atlas_pages[index] = (texture, bind);
                        if used > 0 {
                            copied |= staging.busy();
                        } else {
                            self.uploads.set_atlas_page_state(index + 1, (0, 0));
                        }
                        self.layers.bump_glyph_version(index);
                        page_replaced = true;
                    }
                }
            }
        }
        if rebind_page0 || page_replaced {
            self.disarm_pose();
        }
        if rebind_page0 {
            self.rebind_all(&device);
            self.rebind_spare_targets_for_shrink(&device);
            self.rebind_active_composites(&device);
        }
        if page_replaced {
            self.layers.prune_stale_glyph_bindings();
            if let variant::Uber::Windfoil { fill, .. } = &mut self.uber {
                fill.invalidate_stale_page_views(&self.atlas, &self.atlas_pages);
            }
        }
        if rebind_page0 || page_replaced {
            self.refresh_layer_bindings(&device);
            self.layers.bump_atlas_structural_gen();
            if copied {
                staging.submit();
            }
            return true;
        }
        false
    }

    /// Shrinks an emptied glyph atlas GPU page 0 back to [`ATLAS_START_ROWS`] and drops overflow
    /// pages (`atlas_pages`) with zero `COPY_SRC` blits when `atlas` holds no live masks or
    /// pending fills (such as after `RuntimeCore::release_hidden` on `wasm32` tab hide).
    /// Preserves `uploads.atlas_resets` so the next `prepare` still observes the atlas reset.
    #[cfg(any(target_arch = "wasm32", test, feature = "test-hooks"))]
    pub fn shrink_empty_glyph_atlas(&mut self, atlas: &dyn GlyphAtlas) -> bool {
        if atlas.page_rows(0) != 0 || atlas.overflow_page_count() != 0 || atlas.has_pending_fills() {
            return false;
        }
        let atlas_reset = self.uploads.atlas_resets != atlas.resets();
        // Never erase externally uploaded texels (`atlas_external_rows > 0`) unless `atlas`
        // actually went through a reset (`release_masks` / `release_hidden`).
        if !atlas_reset && self.uploads.atlas_external_rows.iter().any(|&rows| rows > 0) {
            return false;
        }
        let drop_overflow = !self.atlas_pages.is_empty();
        let shrink_page0 = self.atlas.height() > ATLAS_START_ROWS;
        if !drop_overflow && !shrink_page0 {
            return false;
        }
        let Some(device) = self.live_device_for_trim() else {
            return false;
        };
        self.submit_fills();
        // Always disarm any armed GPU pose before dropping overflow pages or shrinking page 0 so
        // `pose.glyph_binds` can never retain a dropped overflow page texture.
        self.disarm_pose();
        if drop_overflow {
            self.atlas_pages.clear();
            self.uploads.atlas_external_rows.truncate(1);
            self.layers.truncate_glyph_versions(0);
            self.layers.prune_stale_glyph_bindings();
            if let variant::Uber::Windfoil { fill, .. } = &mut self.uber {
                fill.invalidate_stale_page_views(&self.atlas, &self.atlas_pages);
            }
        }
        if shrink_page0 {
            self.atlas = self.new_atlas_texture(&device, ATLAS_START_ROWS).into();
            self.uploads.atlas_external_rows.clear();
            self.rebind_all(&device);
            self.rebind_spare_targets_for_shrink(&device);
            self.rebind_active_composites(&device);
        } else if atlas_reset {
            self.uploads.atlas_external_rows.clear();
        }
        self.refresh_layer_bindings(&device);
        self.layers.bump_atlas_structural_gen();
        self.uploads.atlas_used_rows.clear();
        self.uploads.atlas_used_rows.push(0);
        true
    }
}
