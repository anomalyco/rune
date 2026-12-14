//! Non-blocking shelf-page texture ring for Apple Silicon `MTLStorageMode::Shared` textures.
//!
//! When an in-place `Pixels` or animated write targets a shelf page currently sampled by an
//! in-flight GPU frame, rotating to an idle `(Texture, BindGroup)` slot (lazily grown up to
//! `MAX_RING_SLOTS = 4` = `frames_in_flight + 1`) avoids calling `wait_idle` or opening an
//! `MTLBlitCommandEncoder`. A bounded `(write_seq, [x, y, w, h])` log tracks missed rectangles
//! per spare and subtracts this frame's incoming writes so full-slot `Pixels::set` copies `0`
//! extra bytes while sub-rect `Pixels::update_rects` catches up only missed rects directly in
//! unified RAM.

use rune_image::pixels::ImageAtlas;
use rune_staging::Staging;

use crate::Renderer;

/// Steady-state ring slot target per shelf page (`IN_FLIGHT (3) + 1 = 4`: 1 active + up to 3 spares).
/// Transient deep bursts > 4 frames in flight allocate an overflow slot rather than blocking on
/// `wait_idle`, and excess idle spares immediately trim back to `<= STEADY_RING_SPARES`.
pub(crate) const STEADY_RING_SPARES: usize = 3;
/// Maximum distinct write rectangles kept in the catch-up log before falling back to used-rows.
const MAX_WRITE_LOG: usize = 64;
/// Upper bound on split sub-rectangles during 2D subtraction before falling back to used-rows.
const MAX_SPLIT_RECTS: usize = 64;

struct RingSpare {
    texture: super::ImageSlotTexture,
    bind: wgpu::BindGroup,
    bind_gen: u64,
    synced_seq: u64,
}

/// Per-shelf-page spare ring and bounded write-rect log for non-blocking Shared Metal updates.
pub(crate) struct PageTextureRing {
    width: u32,
    height: u32,
    active_seq: u64,
    spares: Vec<RingSpare>,
    write_log: Vec<(u64, [u32; 4])>,
    log_base_seq: u64,
}

impl PageTextureRing {
    pub(crate) fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            active_seq: 1,
            spares: Vec::new(),
            write_log: Vec::new(),
            log_base_seq: 1,
        }
    }

    #[inline]
    pub(crate) fn matches(&self, width: u32, height: u32) -> bool {
        self.width == width && self.height == height
    }

    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.spares.is_empty()
    }

    pub(crate) fn spares(&self) -> impl Iterator<Item = &wgpu::Texture> {
        self.spares.iter().map(|s| &*s.texture)
    }

    /// Drops spares that are no longer referenced by any in-flight GPU frame.
    pub(crate) fn trim_idle_spares(&mut self) -> bool {
        let before = self.spares.len();
        self.spares
            .retain(|s| !rune_gpu::is_shared_texture_idle(&s.texture));
        self.spares.len() != before
    }

    /// Trims excess idle spares above `STEADY_RING_SPARES` (oldest-synced first) after a deep
    /// burst so steady-state memory returns promptly to `<= 4` slots per page.
    fn trim_excess_idle_spares(&mut self) {
        while self.spares.len() > STEADY_RING_SPARES {
            let oldest_idle = self
                .spares
                .iter()
                .enumerate()
                .filter(|(_, s)| rune_gpu::is_shared_texture_idle(&s.texture))
                .min_by_key(|(_, s)| s.synced_seq)
                .map(|(i, _)| i);
            let Some(idx) = oldest_idle else {
                break;
            };
            self.spares.swap_remove(idx);
        }
    }

    /// Records a write rectangle applied to the currently active texture, dropping older entries
    /// completely covered by `rect` so full-slot streaming keeps `write_log.len() == 1`.
    pub(crate) fn record_write(&mut self, rect: [u32; 4]) {
        if rect[2] == 0 || rect[3] == 0 {
            return;
        }
        self.active_seq = self.active_seq.saturating_add(1);
        let seq = self.active_seq;
        self.write_log.retain(|&(_, old)| !rect_contains(rect, old));
        if self.write_log.len() >= MAX_WRITE_LOG {
            let (dropped_seq, _) = self.write_log.remove(0);
            self.log_base_seq = self.log_base_seq.max(dropped_seq);
        }
        self.write_log.push((seq, rect));
    }

    /// Records a full-page overwrite of the currently active texture.
    pub(crate) fn record_full_overwrite(&mut self, width: u32, height: u32) {
        self.active_seq = self.active_seq.saturating_add(1);
        let seq = self.active_seq;
        self.write_log.clear();
        self.log_base_seq = seq.saturating_sub(1);
        self.write_log.push((seq, [0, 0, width, height]));
    }

    /// Removes and returns the most recently synced idle spare texture, if any.
    fn take_best_idle_spare(&mut self) -> Option<RingSpare> {
        let mut best: Option<(usize, u64)> = None;
        for (i, spare) in self.spares.iter().enumerate() {
            if rune_gpu::is_shared_texture_idle(&spare.texture)
                && best.is_none_or(|(_, seq)| spare.synced_seq > seq)
            {
                best = Some((i, spare.synced_seq));
            }
        }
        best.map(|(idx, _)| self.spares.swap_remove(idx))
    }

    fn compute_catchup_rects(
        &self,
        synced_seq: u64,
        incoming: &[[u32; 4]],
        used_rows: u32,
        slots_covered: bool,
    ) -> Vec<[u32; 4]> {
        if slots_covered {
            return Vec::new();
        }
        if synced_seq == 0 || synced_seq < self.log_base_seq {
            let h = used_rows.min(self.height);
            if h == 0 || self.width == 0 {
                return Vec::new();
            }
            return subtract_all(vec![[0, 0, self.width, h]], incoming);
        }
        let mut missed: Vec<[u32; 4]> = Vec::new();
        for &(seq, rect) in &self.write_log {
            if seq <= synced_seq {
                continue;
            }
            if !missed.is_empty() {
                missed = subtract_rect_list(missed, rect);
            }
            missed.push(rect);
            if missed.len() > MAX_SPLIT_RECTS {
                let h = used_rows.min(self.height);
                return if h == 0 || self.width == 0 {
                    Vec::new()
                } else {
                    subtract_all(vec![[0, 0, self.width, h]], incoming)
                };
            }
        }
        subtract_all(missed, incoming)
    }
}

#[inline]
fn rect_contains(outer: [u32; 4], inner: [u32; 4]) -> bool {
    let [ox, oy, ow, oh] = outer;
    let [ix, iy, iw, ih] = inner;
    ix >= ox
        && iy >= oy
        && ix.saturating_add(iw) <= ox.saturating_add(ow)
        && iy.saturating_add(ih) <= oy.saturating_add(oh)
}

/// Subtracts `cut` from `rect`, pushing 0..=4 non-overlapping remaining sub-rectangles into `out`.
fn subtract_rect(rect: [u32; 4], cut: [u32; 4], out: &mut Vec<[u32; 4]>) {
    let [rx, ry, rw, rh] = rect;
    let [cx, cy, cw, ch] = cut;
    if rw == 0 || rh == 0 {
        return;
    }
    let rx2 = rx.saturating_add(rw);
    let ry2 = ry.saturating_add(rh);
    let cx2 = cx.saturating_add(cw);
    let cy2 = cy.saturating_add(ch);
    if cw == 0 || ch == 0 || cx2 <= rx || cx >= rx2 || cy2 <= ry || cy >= ry2 {
        out.push(rect);
        return;
    }
    let ix = rx.max(cx);
    let iy = ry.max(cy);
    let ix2 = rx2.min(cx2);
    let iy2 = ry2.min(cy2);
    if iy > ry {
        out.push([rx, ry, rw, iy - ry]);
    }
    if iy2 < ry2 {
        out.push([rx, iy2, rw, ry2 - iy2]);
    }
    if ix > rx {
        out.push([rx, iy, ix - rx, iy2 - iy]);
    }
    if ix2 < rx2 {
        out.push([ix2, iy, rx2 - ix2, iy2 - iy]);
    }
}

fn subtract_rect_list(rects: Vec<[u32; 4]>, cut: [u32; 4]) -> Vec<[u32; 4]> {
    let mut next = Vec::with_capacity(rects.len());
    for r in rects {
        subtract_rect(r, cut, &mut next);
    }
    next
}

fn subtract_all(mut rects: Vec<[u32; 4]>, cuts: &[[u32; 4]]) -> Vec<[u32; 4]> {
    for &cut in cuts {
        if rects.is_empty() {
            break;
        }
        rects = subtract_rect_list(rects, cut);
    }
    rects
}

#[inline]
fn write_shared_rgba_rect(
    staging: &Staging,
    texture: &wgpu::Texture,
    x: u32,
    y: u32,
    w: u32,
    h: u32,
    bytes: &[u8],
) {
    let origin = wgpu::Origin3d { x, y, z: 0 };
    let layout = wgpu::TexelCopyBufferLayout {
        offset: 0,
        bytes_per_row: Some(w * 4),
        rows_per_image: Some(h),
    };
    let size = wgpu::Extent3d {
        width: w,
        height: h,
        depth_or_array_layers: 1,
    };
    if rune_gpu::write_shared_texture_disjoint(texture, 0, origin, bytes, layout, size) {
        staging.record_direct_write(bytes.len() as u64);
    } else {
        staging.write_texture_rect(texture, x, y, w, h, bytes);
    }
}

impl Renderer {
    /// Non-blocking Shared Metal shelf-page upload: writes freshly allocated disjoint slots
    /// directly via `replaceRegion`, and rotates through a lazily grown `PageTextureRing`
    /// (`<= 4` slots) whenever an in-place `Pixels` or animation write targets an in-flight page.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn upload_shared_shelf_page(
        &mut self,
        device: &wgpu::Device,
        staging: &Staging,
        images: &mut ImageAtlas,
        index: usize,
        width: u32,
        height: u32,
        recreated: bool,
        force_full: bool,
        budget_remaining: &mut usize,
        any_uploaded: &mut bool,
        deferred_budgeted: &mut bool,
        dropped_or_replaced: &mut bool,
    ) -> bool {
        if !recreated && !force_full && !images.page_needs_upload(index) {
            return false;
        }

        // Brand-new / resized texture (`uses == 0`, mip 0 eagerly zeroed): write directly.
        if recreated {
            let texture = &self.images[index].as_ref().unwrap().0;
            let mut uploaded = false;
            *deferred_budgeted |= images.drain_page_uploads_budgeted(
                index,
                force_full,
                budget_remaining,
                any_uploaded,
                |x, y, w, h, bytes| {
                    uploaded = true;
                    #[cfg(any(test, feature = "test-hooks"))]
                    crate::upload::worker::note_texture_write();
                    write_shared_rgba_rect(staging, texture, x, y, w, h, bytes);
                },
            );
            return uploaded;
        }

        // Disjoint freshly allocated or cooled shelf writes: direct `replaceRegion` with 0 waits & 0 rotations.
        if !force_full && images.page_writes_all_disjoint(index) {
            let texture = &self.images[index].as_ref().unwrap().0;
            let track_ring = self.uploads.block_images.page_rings[index].is_some();
            let mut uploaded = false;
            let mut written_rects: Vec<[u32; 4]> = Vec::new();
            *deferred_budgeted |= images.drain_page_uploads_budgeted(
                index,
                false,
                budget_remaining,
                any_uploaded,
                |x, y, w, h, bytes| {
                    uploaded = true;
                    #[cfg(any(test, feature = "test-hooks"))]
                    crate::upload::worker::note_texture_write();
                    write_shared_rgba_rect(staging, texture, x, y, w, h, bytes);
                    if track_ring {
                        written_rects.push([x, y, w, h]);
                    }
                },
            );
            if track_ring {
                if let Some(ring) = self.uploads.block_images.page_rings[index].as_mut() {
                    for r in written_rects {
                        ring.record_write(r);
                    }
                }
                rune_gpu::reap_shared_device(device);
                if rune_gpu::is_shared_texture_idle(&self.images[index].as_ref().unwrap().0) {
                    self.trim_idle_ring_spares(index);
                }
            }
            return uploaded;
        }

        // Non-disjoint in-place write: reap completed command buffers (non-blocking) first.
        rune_gpu::reap_shared_device(device);
        let active_idle = rune_gpu::is_shared_texture_idle(&self.images[index].as_ref().unwrap().0);
        if active_idle {
            let texture = &self.images[index].as_ref().unwrap().0;
            let mut uploaded = false;
            let mut written_rects: Vec<[u32; 4]> = Vec::new();
            let track_ring = self.uploads.block_images.page_rings[index].is_some();
            *deferred_budgeted |= images.drain_page_uploads_budgeted(
                index,
                force_full,
                budget_remaining,
                any_uploaded,
                |x, y, w, h, bytes| {
                    uploaded = true;
                    #[cfg(any(test, feature = "test-hooks"))]
                    crate::upload::worker::note_texture_write();
                    write_shared_rgba_rect(staging, texture, x, y, w, h, bytes);
                    if track_ring && !force_full {
                        written_rects.push([x, y, w, h]);
                    }
                },
            );
            if uploaded
                && let Some(ring) = self.uploads.block_images.page_rings[index].as_mut()
            {
                if force_full {
                    ring.record_full_overwrite(width, height);
                } else {
                    for r in written_rects {
                        ring.record_write(r);
                    }
                }
            }
            if track_ring {
                self.trim_idle_ring_spares(index);
            }
            return uploaded;
        }

        // Active texture is in flight on the GPU: rotate to an idle ring slot (lazily growing up
        // to `MAX_RING_SLOTS = 4`) so we never call `wait_idle`.
        let mut incoming_rects = Vec::new();
        let has_incremental = !force_full && images.peek_pending_write_rects(index, &mut incoming_rects);
        if !self.uploads.block_images.page_rings[index]
            .as_ref()
            .is_some_and(|r| r.matches(width, height))
        {
            self.uploads.block_images.page_rings[index] = Some(PageTextureRing::new(width, height));
        }

        let current_bind_gen = self.uploads.block_images.bind_gen;
        let next = {
            let ring = self.uploads.block_images.page_rings[index].as_mut().unwrap();
            if let Some(mut s) = ring.take_best_idle_spare() {
                if s.bind_gen != current_bind_gen {
                    s.bind = Self::image_bind_group(
                        device,
                        &self.bind_layout,
                        &self.globals,
                        self.uber.outlines(),
                        &self.atlas,
                        &s.texture,
                        &self.image_sampler,
                        None,
                    );
                    s.bind_gen = current_bind_gen;
                }
                s
            } else {
                // Lazily allocate a fresh idle slot (normally up to 4 total slots on frames 1..3;
                // transient bursts > 4 frames in flight overflow here rather than blocking on
                // `wait_idle`, and `trim_excess_idle_spares` trims back to <= 4 once idle).
                let texture = Self::image_texture(device, width, height);
                let bind = Self::image_bind_group(
                    device,
                    &self.bind_layout,
                    &self.globals,
                    self.uber.outlines(),
                    &self.atlas,
                    &texture,
                    &self.image_sampler,
                    None,
                );
                RingSpare {
                    texture: super::ImageSlotTexture::Owned(texture.into()),
                    bind,
                    bind_gen: current_bind_gen,
                    synced_seq: 0,
                }
            }
        };

        // Catch up any missed rects from the previous active texture into the idle `next` texture
        // directly in unified RAM (zero GPU waits, zero blits).
        let mut effective_force_full = force_full;
        if has_incremental {
            let slots_covered = images.page_slots_covered_by(index, &incoming_rects);
            let used_rows = images.page_used_rows(index);
            let catchup = self.uploads.block_images.page_rings[index]
                .as_ref()
                .unwrap()
                .compute_catchup_rects(next.synced_seq, &incoming_rects, used_rows, slots_covered);
            let prev_tex = &self.images[index].as_ref().unwrap().0;
            for [cx, cy, cw, ch] in catchup {
                if rune_gpu::copy_shared_texture_rect(prev_tex, &next.texture, cx, cy, cw, ch) {
                    #[cfg(any(test, feature = "test-hooks"))]
                    crate::upload::worker::note_ring_catchup_bytes(u64::from(cw) * u64::from(ch) * 4);
                } else {
                    effective_force_full = true;
                    break;
                }
            }
        } else {
            effective_force_full = true;
        }

        // Swap the idle slot into `self.images[index]` and park the in-flight slot in `ring.spares`.
        let (prev_tex, prev_bind) = self.images[index]
            .replace((next.texture, next.bind))
            .expect("active shelf page texture");
        {
            let ring = self.uploads.block_images.page_rings[index].as_mut().unwrap();
            let prev_seq = ring.active_seq;
            ring.spares.push(RingSpare {
                texture: prev_tex,
                bind: prev_bind,
                bind_gen: current_bind_gen,
                synced_seq: prev_seq,
            });
            ring.trim_excess_idle_spares();
        }
        #[cfg(any(test, feature = "test-hooks"))]
        crate::upload::worker::note_ring_rotation();
        self.layers.bump_image_version_preserving_uvs(index);
        *dropped_or_replaced = true;

        // Write this frame's rectangles directly into the now-active idle texture.
        let texture = &self.images[index].as_ref().unwrap().0;
        let mut uploaded = false;
        let mut written_rects = Vec::new();
        images.drain_page_uploads(index, effective_force_full, |x, y, w, h, bytes| {
            uploaded = true;
            *budget_remaining = budget_remaining.saturating_sub(bytes.len());
            *any_uploaded = true;
            #[cfg(any(test, feature = "test-hooks"))]
            crate::upload::worker::note_texture_write();
            write_shared_rgba_rect(staging, texture, x, y, w, h, bytes);
            if !effective_force_full {
                written_rects.push([x, y, w, h]);
            }
        });
        if uploaded
            && let Some(ring) = self.uploads.block_images.page_rings[index].as_mut()
        {
            if effective_force_full {
                ring.record_full_overwrite(width, height);
            } else {
                for r in written_rects {
                    ring.record_write(r);
                }
            }
        }
        uploaded
    }

    /// Proactively trims idle temporary ring spares for shelf page `index` once the active
    /// texture is idle again, clearing the ring slot when no spares remain.
    fn trim_idle_ring_spares(&mut self, index: usize) {
        let empty = if let Some(ring) = self.uploads.block_images.page_rings[index].as_mut() {
            ring.trim_idle_spares();
            ring.is_empty()
        } else {
            false
        };
        if empty {
            self.uploads.block_images.page_rings[index] = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_slot_streaming_copies_zero_catchup_bytes_and_keeps_log_at_len_one() {
        let mut ring = PageTextureRing::new(512, 512);
        let slot = [0, 0, 512, 512];
        for frame in 0..600u64 {
            let synced = frame.saturating_sub(3);
            let catchup = ring.compute_catchup_rects(synced, &[slot], 512, true);
            assert!(catchup.is_empty(), "full-slot Pixels overwrite must copy 0 extra bytes");
            ring.record_write(slot);
            assert_eq!(ring.write_log.len(), 1, "covered older full-slot writes must coalesce");
        }
    }

    #[test]
    fn sub_rect_catchup_copies_only_missed_uncovered_rects() {
        let mut ring = PageTextureRing::new(256, 256);
        let r1 = [0, 0, 32, 32];
        let r2 = [32, 0, 32, 32];
        let r3 = [64, 0, 32, 32];
        let r4 = [96, 0, 32, 32];

        ring.record_write(r1);
        let seq_after_1 = ring.active_seq;
        ring.record_write(r2);
        ring.record_write(r3);

        // Spare synced at seq_after_1 rotates in while r4 arrives -> must catch up ONLY r2 and r3.
        let catchup = ring.compute_catchup_rects(seq_after_1, &[r4], 32, false);
        assert_eq!(catchup, vec![r2, r3]);

        // If r2 is completely overwritten by incoming r2, only r3 needs catch-up!
        let catchup_overwrite = ring.compute_catchup_rects(seq_after_1, &[r2], 32, false);
        assert_eq!(catchup_overwrite, vec![r3]);
    }

    #[test]
    fn subtract_rect_handles_partial_overlap_without_gaps_or_duplicates() {
        let mut out = Vec::new();
        subtract_rect([0, 0, 100, 100], [25, 25, 50, 50], &mut out);
        // Area of 100x100 minus 50x50 = 7500 pixels across 4 disjoint strips.
        let area: u32 = out.iter().map(|r| r[2] * r[3]).sum();
        assert_eq!(out.len(), 4);
        assert_eq!(area, 7500);
    }
}