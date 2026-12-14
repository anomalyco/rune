//! Hysteresis and empty-atlas shrink passes for glyph atlas GPU pages.

#[cfg(any(target_arch = "wasm32", test, feature = "test-hooks"))]
use super::Atlas;
use super::{ATLAS_SIZE, ATLAS_START_ROWS, GPU_ATLAS_COPY_ON_SHRINK, Renderer, variant};

impl Renderer {
    /// Non-Apple 4× hysteresis shrink of oversized glyph atlas GPU pages during `trim_unused` /
    /// `give_back`: copies live rows `0..used_rows` GPU-to-GPU via `COPY_SRC` into a smaller
    /// power-of-two page (`ATLAS_START_ROWS..=ATLAS_SIZE`), rebinds, and submits the copy so the
    /// oversized texture drops immediately. Never runs on Apple Silicon (keeping `R8Unorm` pages
    /// off `COPY_SRC` and in `MTLStorageMode::Shared` with zero blits).
    pub(crate) fn shrink_oversized_glyph_atlas(&mut self) -> bool {
        if !GPU_ATLAS_COPY_ON_SHRINK {
            return false;
        }
        let Some(staging) = self.uploads.staging.clone() else { return false };
        let Some(device) = self.live_device_for_trim() else { return false };
        let filled = self.uber.outlines().is_some();
        let mut rebind_page0 = false;
        let mut page_replaced = false;
        let mut copied = false;

        if let Some(&used0) = self.uploads.atlas_used_rows.first() {
            let target0 = used0.next_power_of_two().clamp(ATLAS_START_ROWS, ATLAS_SIZE);
            if self.atlas.height() >= target0.saturating_mul(4)
                && self.atlas.usage().contains(wgpu::TextureUsages::COPY_SRC)
            {
                self.submit_fills();
                let shrunk = rune_staging::OwnedTexture::from(Self::atlas_texture(&device, filled, target0));
                let old = std::mem::replace(&mut self.atlas, shrunk);
                if used0 > 0 {
                    staging.copy_texture_rows(&old, &self.atlas, used0);
                    copied = true;
                } else {
                    self.uploads.set_atlas_page_state(0, (0, 0));
                }
                rebind_page0 = true;
            }
        }
        for index in 0..self.atlas_pages.len() {
            let Some(&used) = self.uploads.atlas_used_rows.get(index + 1) else { continue };
            let target = used.next_power_of_two().clamp(ATLAS_START_ROWS, ATLAS_SIZE);
            if self.atlas_pages[index].0.height() >= target.saturating_mul(4)
                && self.atlas_pages[index].0.usage().contains(wgpu::TextureUsages::COPY_SRC)
            {
                self.submit_fills();
                let texture = rune_staging::OwnedTexture::from(Self::atlas_texture(&device, filled, target));
                let bind = Self::bind_group(
                    &device,
                    &self.bind_layout,
                    &self.globals,
                    self.uber.outlines(),
                    &texture,
                    &texture,
                    &self.image_sampler,
                    None,
                );
                let (old, _) = std::mem::replace(&mut self.atlas_pages[index], (texture, bind));
                if used > 0 {
                    staging.copy_texture_rows(&old, &self.atlas_pages[index].0, used);
                    copied = true;
                } else {
                    self.uploads.set_atlas_page_state(index + 1, (0, 0));
                }
                self.layers.bump_glyph_version(index);
                page_replaced = true;
            }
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
    pub fn shrink_empty_glyph_atlas(&mut self, atlas: &Atlas) -> bool {
        if atlas.page_rows(0) != 0 || !atlas.pages.is_empty() || atlas.has_pending_fills() {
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
        let filled = self.uber.outlines().is_some();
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
            self.atlas = Self::atlas_texture(&device, filled, ATLAS_START_ROWS).into();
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
