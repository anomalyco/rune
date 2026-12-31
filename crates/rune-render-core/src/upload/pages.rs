//! Glyph atlas page growth, shrink, and coalesced CPU/sparse texture uploads.

use rune_staging::Staging;

use crate::{ATLAS_PAGE0_START_ROWS, ATLAS_SIZE, ATLAS_START_ROWS, GlyphAtlas, Renderer};

/// Largest rectangle gathered into rows for a glyph atlas upload before the whole dirty row band
/// goes up instead: the scratch stays under a megabyte, and a page-sized update copies no more.
pub(super) const RECT_GATHER_MAX: usize = 1 << 20;

/// Outcome of syncing glyph atlas page textures and sparse/CPU uploads for one `prepare` pass.
pub(super) struct GlyphPageSync {
    pub(super) atlas_mutated: bool,
    pub(super) atlas_overwrote: bool,
    pub(super) glyph_dropped_or_replaced: bool,
    pub(super) atlas_changed: bool,
    pub(super) existing_atlas_changed: bool,
    pub(super) pre_pages: [(u64, u64, bool); 8],
}

/// Computes `(y0, byte_range)` for rows `y0..y1` of a tightly packed `width × height` texture
/// with `block` bytes per row element, returning `None` on zero dimensions, overflow, or an empty
/// clamped range.
#[inline]
pub(crate) fn checked_row_byte_range(
    width: u32,
    height: u32,
    block: u32,
    data_len: usize,
    (y0, y1): (u32, u32),
) -> Option<(u32, std::ops::Range<usize>)> {
    if width == 0 || height == 0 || block == 0 {
        return None;
    }
    let width_usize = usize::try_from(width).ok()?;
    let block_usize = usize::try_from(block).ok()?;
    let stride = width_usize.checked_mul(block_usize)?;
    let avail_rows = u32::try_from(data_len / stride).unwrap_or(u32::MAX);
    let y1 = y1.min(height).min(avail_rows);
    if y1 <= y0 {
        return None;
    }
    let start = usize::try_from(y0).ok()?.checked_mul(stride)?;
    let end = usize::try_from(y1).ok()?.checked_mul(stride)?;
    if end > data_len {
        return None;
    }
    Some((y0, start..end))
}

/// Rounds `rows` up to the next power of two and clamps to `min_rows..=ATLAS_SIZE` without
/// overflowing `u32::next_power_of_two` for inputs above `1 << 31`.
#[inline]
pub(crate) fn checked_atlas_rows_pow2(rows: u32, min_rows: u32) -> u32 {
    let floor = min_rows.min(ATLAS_SIZE);
    rows.checked_next_power_of_two()
        .unwrap_or(ATLAS_SIZE)
        .clamp(floor, ATLAS_SIZE)
}

impl Renderer {
    /// Writes rows `y0..y1` of `texture` from its tightly packed CPU copy `data`.
    pub fn write_rows(
        staging: &Staging,
        texture: &rune_gpu::Texture,
        data: &[u8],
        (y0, y1): (u32, u32),
    ) {
        let block = texture.format().block_copy_size(None).unwrap_or(0);
        let Some((y0, bytes)) =
            checked_row_byte_range(texture.width(), texture.height(), block, data.len(), (y0, y1))
        else {
            return;
        };
        staging.write_texture_rows(texture, y0, &data[bytes]);
    }

    /// Writes rectangle `(x0, y0, x1, y1)` of `texture` from its full-width CPU copy `data`. A
    /// narrow rectangle's rows are gathered into `scratch` so only the changed texels go up;
    /// full-width rows or a rectangle past [`RECT_GATHER_MAX`] copy the rows as they are.
    pub(super) fn write_rect(
        staging: &Staging,
        texture: &rune_gpu::Texture,
        data: &[u8],
        (x0, y0, x1, y1): (u32, u32, u32, u32),
        scratch: &mut Vec<u8>,
    ) {
        let width = texture.width();
        let height = texture.height();
        let block = texture.format().block_copy_size(None).unwrap_or(0);
        if width == 0 || height == 0 || block == 0 {
            return;
        }
        let (Some(width_usize), Some(block_usize)) =
            (usize::try_from(width).ok(), usize::try_from(block).ok())
        else {
            return;
        };
        let Some(stride) = width_usize.checked_mul(block_usize) else {
            return;
        };
        let avail_rows = u32::try_from(data.len() / stride).unwrap_or(u32::MAX);
        let y1 = y1.min(height).min(avail_rows);
        let (x0, x1) = (x0.min(width), x1.min(width));
        if y1 <= y0 || x1 <= x0 {
            return;
        }
        if x0 == 0 && x1 == width {
            return Self::write_rows(staging, texture, data, (y0, y1));
        }
        let rect_w = x1 - x0;
        let rect_h = y1 - y0;
        let Some(row) = usize::try_from(rect_w)
            .ok()
            .and_then(|w| w.checked_mul(block_usize))
        else {
            return;
        };
        let Some(bytes) = usize::try_from(rect_h)
            .ok()
            .and_then(|h| row.checked_mul(h))
        else {
            return;
        };
        if bytes > isize::MAX as usize {
            return;
        }
        if bytes > RECT_GATHER_MAX {
            return Self::write_rows(staging, texture, data, (y0, y1));
        }
        let Some(x_off) = usize::try_from(x0)
            .ok()
            .and_then(|x| x.checked_mul(block_usize))
        else {
            return;
        };
        scratch.clear();
        scratch.reserve(bytes);
        for y in y0..y1 {
            let Some(at) = usize::try_from(y)
                .ok()
                .and_then(|y| y.checked_mul(stride))
                .and_then(|base| base.checked_add(x_off))
            else {
                scratch.clear();
                return;
            };
            let Some(end) = at.checked_add(row).filter(|&end| end <= data.len()) else {
                scratch.clear();
                return;
            };
            scratch.extend_from_slice(&data[at..end]);
        }
        staging.write_texture_rect(texture, x0, y0, rect_w, rect_h, scratch);
    }

    /// Uploads pending writes for glyph atlas `page` into `texture`, draining flat `page.data`
    /// when present (CPU-backed / external callers) or coalesced sparse strips in GPU-backed mode.
    /// Returns `(wrote, non_append_overwrite)` where `non_append_overwrite` is `true` whenever
    /// existing texels may have been overwritten (flat CPU / external `dirty` writes, in-place
    /// bordered icon updates, or full-page resends).
    pub(super) fn upload_atlas_page(
        staging: &Staging,
        texture: &rune_gpu::Texture,
        atlas: &mut dyn GlyphAtlas,
        page: usize,
        force_full: bool,
        scratch: &mut Vec<u8>,
    ) -> (bool, bool) {
        let mut wrote = false;
        let overwrote = if atlas.page_data(page).is_some_and(|d| !d.is_empty()) {
            atlas.merge_sparse_into_cpu_page(page);
            if force_full {
                atlas.resend_page(page);
            }
            if let Some(rect) = atlas.take_dirty_rect(page) {
                atlas.rows_uploaded(page, (rect.1, rect.3));
                let data = atlas.page_data(page).unwrap_or(&[]);
                Self::write_rect(staging, texture, data, rect, scratch);
                wrote = true;
                true
            } else {
                false
            }
        } else {
            atlas.drain_sparse_uploads(page, force_full, scratch, &mut |x, y, w, h, bytes| {
                wrote = true;
                staging.write_texture_rect(texture, x, y, w, h, bytes);
            })
        };
        if scratch.capacity() > RECT_GATHER_MAX {
            *scratch = Vec::new();
        }
        (wrote, overwrote)
    }

    /// Synchronizes page 0 and secondary/overflow glyph atlas GPU textures (growing via
    /// `COPY_SRC` GPU-to-GPU row copy when available, shrinking emptied pages, and uploading
    /// coalesced dirty masks).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn sync_glyph_atlas_pages(
        &mut self,
        device: &rune_gpu::Device,
        staging: &Staging,
        atlas: &mut dyn GlyphAtlas,
        staging_lost: bool,
        retain_cpu: bool,
        allow_lcd_frame: bool,
        mut atlas_mutated: bool,
        mut glyph_dropped_or_replaced: bool,
        mut atlas_changed: bool,
    ) -> GlyphPageSync {
        let mut pre_pages = Self::snapshot_atlas_page_states(atlas);
        let mut existing_atlas_changed = atlas_changed;
        let rows = atlas.page_rows(0);
        if rows > self.atlas.height() {
            let _ = self.submit_pending_fills_synchronized();
            let height = checked_atlas_rows_pow2(rows, ATLAS_PAGE0_START_ROWS);
            let grown = rune_staging::OwnedTexture::from(self.new_atlas_texture(device, height));
            let old = std::mem::replace(&mut self.atlas, grown);
            if self.can_copy_grown_atlas_page(atlas, 0, &old, staging_lost) {
                staging.copy_texture_rows(&old, &self.atlas, old.height());
            } else {
                atlas.resend_page(0);
                pre_pages[0].2 = true;
            }
            self.rebind_all(device);
            atlas_mutated = true;
        } else if rows == 0
            && self.uploads.external_atlas_rows(0) == 0
            && self.atlas.height() > ATLAS_PAGE0_START_ROWS
        {
            // Emptied shelf-managed page 0: shrink straight back to `ATLAS_PAGE0_START_ROWS` on all backends (zero `COPY_SRC`).
            let _ = self.submit_pending_fills_synchronized();
            self.atlas = self.new_atlas_texture(device, ATLAS_PAGE0_START_ROWS).into();
            self.uploads.set_atlas_page_state(0, (0, 0));
            self.rebind_all(device);
            atlas_mutated = true;
        }
        atlas.outlines_mut().set_support(self.effective_outline_support(retain_cpu));
        let lcd_ready = self.lcd_ready(device, atlas.lcd_wanted());
        self.lcd_frame = allow_lcd_frame && lcd_ready && atlas.lcd();
        let mut atlas_overwrote = false;
        let (wrote0, overwrote0) = Self::upload_atlas_page(
            staging,
            &self.atlas,
            atlas,
            0,
            false,
            &mut self.uploads.atlas_rect,
        );
        if wrote0 && atlas.page_rows(0) < rows {
            self.uploads.note_external_atlas_rows(0, rows);
        }
        atlas_mutated |= wrote0;
        atlas_overwrote |= overwrote0;
        if self.atlas_pages.len() > atlas.overflow_page_count() {
            self.atlas_pages.truncate(atlas.overflow_page_count());
            self.uploads
                .atlas_external_rows
                .truncate(1 + atlas.overflow_page_count());
            self.uploads
                .atlas_page_epochs
                .truncate(1 + atlas.overflow_page_count());
            self.layers.truncate_glyph_versions(atlas.overflow_page_count());
            glyph_dropped_or_replaced = true;
            atlas_changed = true;
            existing_atlas_changed = true;
        }
        for index in 0..atlas.overflow_page_count() {
            let page_rows = atlas.page_rows(index + 1);
            let needed = checked_atlas_rows_pow2(page_rows, ATLAS_START_ROWS);
            let mut created = false;
            if index >= self.atlas_pages.len() {
                let texture = rune_staging::OwnedTexture::from(self.new_atlas_texture(device, needed));
                let bind = Self::bind_group(
                    device,
                    &self.bind_layout,
                    &self.globals,
                    &self.spatial_buf,
                    self.uber.outlines(),
                    &texture,
                    &texture,
                    &self.image_sampler,
                    None,
                );
                self.atlas_pages.push((texture, bind));
                self.uploads.set_atlas_page_state(index + 1, (0, 0));
                if let Some(slot) = pre_pages.get_mut(index + 1) {
                    slot.2 = true;
                }
                self.layers.push_glyph_version();
                atlas_changed = true;
                created = true;
            } else if needed > self.atlas_pages[index].0.height() {
                let _ = self.submit_pending_fills_synchronized();
                let texture = rune_staging::OwnedTexture::from(self.new_atlas_texture(device, needed));
                let bind = Self::bind_group(
                    device,
                    &self.bind_layout,
                    &self.globals,
                    &self.spatial_buf,
                    self.uber.outlines(),
                    &texture,
                    &texture,
                    &self.image_sampler,
                    None,
                );
                let (old, _) = std::mem::replace(&mut self.atlas_pages[index], (texture, bind));
                if self.can_copy_grown_atlas_page(atlas, index + 1, &old, staging_lost) {
                    staging.copy_texture_rows(&old, &self.atlas_pages[index].0, old.height());
                } else {
                    atlas.resend_page(index + 1);
                    if let Some(slot) = pre_pages.get_mut(index + 1) {
                        slot.2 = true;
                    }
                }
                self.layers.bump_glyph_version(index);
                atlas_changed = true;
                existing_atlas_changed = true;
                glyph_dropped_or_replaced = true;
            } else if page_rows == 0
                && self.uploads.external_atlas_rows(index + 1) == 0
                && self.atlas_pages[index].0.height() > ATLAS_START_ROWS
            {
                let _ = self.submit_pending_fills_synchronized();
                let texture = rune_staging::OwnedTexture::from(self.new_atlas_texture(device, ATLAS_START_ROWS));
                let bind = Self::bind_group(
                    device,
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
                self.uploads.set_atlas_page_state(index + 1, (0, 0));
                self.layers.bump_glyph_version(index);
                atlas_changed = true;
                existing_atlas_changed = true;
                glyph_dropped_or_replaced = true;
            }
            let (wrote, overwrote) = Self::upload_atlas_page(
                staging,
                &self.atlas_pages[index].0,
                atlas,
                index + 1,
                created,
                &mut self.uploads.atlas_rect,
            );
            if wrote && atlas.page_rows(index + 1) < page_rows {
                self.uploads.note_external_atlas_rows(index + 1, page_rows);
            }
            atlas_mutated |= wrote;
            // Populating a newly appended overflow page leaves all existing pages untouched.
            if !created {
                atlas_overwrote |= overwrote;
            }
        }
        GlyphPageSync {
            atlas_mutated,
            atlas_overwrote,
            glyph_dropped_or_replaced,
            atlas_changed,
            existing_atlas_changed,
            pre_pages,
        }
    }
}

/// Shared state returned by [`Renderer::prepare_atlas_preamble`] for both `prepare_inner_impl`
/// and `prepare_chunks`.
pub(super) struct PreparePreamble {
    pub(super) staging: Staging,
    pub(super) staging_lost: bool,
    pub(super) unsubmitted_flush: bool,
    pub(super) host_lost: bool,
    pub(super) atlas_reset: bool,
    pub(super) atlas_changed: bool,
    pub(super) atlas_rebound: bool,
    pub(super) atlas_structural_gen_before: u64,
    pub(super) bindings_before: u64,
}

impl Renderer {
    pub(super) fn prepare_atlas_preamble(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        atlas: &mut dyn GlyphAtlas,
        retain_cpu: bool,
        _arming_pose: bool,
        allow_lcd_frame: bool,
    ) -> PreparePreamble {
        use std::sync::atomic::Ordering;
        use rune_present::timing::stage::{FrameStage, StageGuard};

        self.uploads.bump_prepare_seq();
        let retain_cpu = retain_cpu || self.uploads.retain_cpu_for_handover;
        // The pinned pipelines (`variant::start_pinned`): asked for at the first prepare, taken once their thread has them.
        #[cfg(any(target_os = "android", target_os = "linux"))]
        {
            self.take_pinned();
            self.sync_vulkan_pinned_demand(device);
            self.take_pinned();
        }
        #[cfg(not(any(target_os = "android", target_os = "linux")))]
        {
            if self.pinned.is_none() && !self.pinned_building.is_building() {
                self.start_pinned(device);
            }
            self.take_pinned();
        }
        self.poll_effect_warm();
        #[cfg(not(target_arch = "wasm32"))]
        self.maybe_drop_startup_shader_modules(device);
        #[cfg(feature = "frame-profile")]
        crate::report_pinned();
        let unsubmitted_flush = self.uploads.unsubmitted_flush.swap(false, Ordering::AcqRel)
            || self.uploads.outstanding_encoders.load(Ordering::Acquire) > 0;
        let _ = self.submit_pending_fills_synchronized();
        #[cfg(not(target_arch = "wasm32"))]
        let host_lost = self.is_host_lost_or_terminal_failed();
        #[cfg(target_arch = "wasm32")]
        let host_lost = false;
        let staging = self.uploads.staging(device, queue);
        let staging_lost = staging.lost() != self.uploads.lost.0;
        if staging_lost {
            self.uploads.lost.0 = staging.lost();
            self.clear_damage_verified_prefix();
            self.resend_uploads(atlas);
        }
        let atlas_work = rune_present::timing::stage::active()
            && ((0..atlas.page_count()).any(|p| atlas.page_needs_upload(p))
                || atlas.has_pending_fills()
                || atlas.page_rows(0) > self.atlas.height()
                || self.atlas_pages.len() != atlas.overflow_page_count()
                || self
                    .atlas_pages
                    .iter()
                    .enumerate()
                    .any(|(i, (t, _))| atlas.page_rows(i + 1) > t.height())
                || self.outlines_need_upload(atlas.outlines(), staging_lost));
        let mut glyph_atlas_stage = if atlas_work {
            StageGuard::enter(FrameStage::GlyphAtlas)
        } else {
            StageGuard::default()
        };
        let atlas_structural_gen_before = self.layers.atlas_structural_gen;
        let bindings_before = self.layers.binding_generation();
        let prev_atlas_clock = self.uploads.atlas_clock;
        let atlas_reset = self.uploads.atlas_resets != atlas.resets();
        if atlas_reset {
            self.uploads.atlas_resets = atlas.resets();
            self.uploads.atlas_external_rows.clear();
        }
        // Flush CPU-only masks (`COVERAGE_LCD_BGR`), or all Windfoil masks when `cpu_atlas_fills`
        // is `true`, before page uploads; retain CPU outlines whenever T2T growth copy is off.
        super::flush_pre_upload_fills(atlas, self.cpu_atlas_fills);
        if !self.allow_atlas_t2t_copy {
            atlas.ensure_cpu_outlines();
        }
        let (atlas_mutated, glyph_dropped_or_replaced, atlas_changed) =
            self.adopt_windfoil_for_atlas(device, atlas);
        let GlyphPageSync {
            atlas_mutated,
            atlas_overwrote,
            glyph_dropped_or_replaced,
            atlas_changed,
            existing_atlas_changed,
            pre_pages,
        } = self.sync_glyph_atlas_pages(
            device,
            &staging,
            atlas,
            staging_lost,
            retain_cpu,
            allow_lcd_frame,
            atlas_mutated,
            glyph_dropped_or_replaced,
            atlas_changed,
        );
        self.sync_atlas_used_rows(atlas);
        if !retain_cpu {
            atlas.release_cpu_pages();
        }
        if glyph_dropped_or_replaced {
            self.layers.prune_stale_glyph_bindings();
        }
        let outlines_mutated = self.upload_outlines(device, &staging, atlas);
        let fills_mutated = !self.cpu_atlas_fills
            && atlas.has_pending_fills()
            && crate::outlines::fill_atlas_hooked(self, device, queue, &staging, atlas);
        self.sync_atlas_page_epochs(atlas, &pre_pages);
        // Sample `atlas.global_clock()` strictly AFTER uploads/fills complete so real evictions
        // trip `atlas_evicted` while pure overflow-page appends keep existing glyph pages intact.
        let atlas_clock_after = atlas.global_clock();
        let atlas_evicted = atlas_clock_after != prev_atlas_clock;
        if atlas_evicted {
            self.uploads.atlas_clock = atlas_clock_after;
        }
        let atlas_rebound = atlas_reset
            || atlas_evicted
            || existing_atlas_changed
            || glyph_dropped_or_replaced
            || atlas_overwrote
            || self.layers.binding_generation() != bindings_before;
        if atlas_rebound {
            self.layers.bump_atlas_structural_gen();
        } else if atlas_mutated || atlas_changed || outlines_mutated || fills_mutated {
            self.layers.bump_atlas_content_gen();
        }
        Self::release_cpu_outlines(atlas, retain_cpu || self.retains_cpu_outlines());
        glyph_atlas_stage.end();
        PreparePreamble {
            staging,
            staging_lost,
            unsubmitted_flush,
            host_lost,
            atlas_reset,
            atlas_changed,
            atlas_rebound,
            atlas_structural_gen_before,
            bindings_before,
        }
    }
}
#[cfg(test)]
#[path = "pages_tests.rs"]
mod pages_tests;
