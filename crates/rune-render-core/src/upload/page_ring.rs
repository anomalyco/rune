//! Non-blocking shelf-page texture ring for Apple Silicon `MTLStorageMode::Shared` textures.
//!
//! When an in-place `Pixels` or animated write targets a shelf page currently sampled by an
//! in-flight GPU frame, rotating to an idle `(Texture, BindGroup)` slot (lazily grown up to
//! `MAX_RING_SLOTS = 4` = `frames_in_flight + 1`) avoids calling `wait_idle` or opening an
//! `MTLBlitCommandEncoder`. A bounded `(write_seq, [x, y, w, h])` log tracks missed rectangles
//! per spare and subtracts this frame's incoming writes so full-slot `Pixels::set` copies `0`
//! extra bytes while sub-rect `Pixels::update_rects` catches up only missed rects directly in
//! unified RAM.

use std::collections::VecDeque;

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
/// Stack ping-pong buffer capacity for 2D subtraction (4-piece headroom before cap check).
const SPLIT_BUF_CAP: usize = MAX_SPLIT_RECTS + 4;

struct RingSpare {
    texture: super::ImageSlotTexture,
    bind: rune_gpu::BindGroup,
    bind_gen: u64,
    synced_seq: u64,
}

/// Per-shelf-page spare ring and bounded write-rect log for non-blocking Shared Metal updates.
pub(crate) struct PageTextureRing {
    width: u32,
    height: u32,
    active_seq: u64,
    spares: Vec<RingSpare>,
    write_log: VecDeque<(u64, [u32; 4])>,
    log_base_seq: u64,
    /// Per-page free serials paired with the real GPU submission fence captured when sealed.
    free_fences: Vec<(u64, rune_gpu::SharedTextureFence)>,
    /// Reusable buffer for budgeted pending write rects peeked ahead of an in-flight rotation.
    incoming_scratch: Vec<[u32; 4]>,
}

impl PageTextureRing {
    pub(crate) fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            active_seq: 1,
            spares: Vec::new(),
            write_log: VecDeque::new(),
            log_base_seq: 1,
            free_fences: Vec::new(),
            incoming_scratch: Vec::new(),
        }
    }

    #[inline]
    pub(crate) fn matches(&self, width: u32, height: u32) -> bool {
        self.width == width && self.height == height
    }

    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.spares.is_empty() && self.free_fences.is_empty()
    }

    pub(crate) fn spares(&self) -> impl Iterator<Item = &rune_gpu::Texture> {
        self.spares.iter().map(|s| &*s.texture)
    }

    /// Drops spares that are no longer referenced by any in-flight GPU frame and releases any
    /// retained incoming-rect scratch buffer.
    pub(crate) fn trim_idle_spares(&mut self) -> bool {
        let before = self.spares.len();
        self.spares
            .retain(|s| !rune_gpu::is_shared_texture_idle(&s.texture));
        self.incoming_scratch.clear();
        self.incoming_scratch.shrink_to_fit();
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
        if self.write_log.len() >= MAX_WRITE_LOG
            && let Some((dropped_seq, _)) = self.write_log.pop_front()
        {
            self.log_base_seq = self.log_base_seq.max(dropped_seq);
        }
        self.write_log.push_back((seq, rect));
    }

    /// Records a full-page overwrite of the currently active texture.
    pub(crate) fn record_full_overwrite(&mut self, width: u32, height: u32) {
        self.active_seq = self.active_seq.saturating_add(1);
        let seq = self.active_seq;
        self.write_log.clear();
        self.log_base_seq = seq.saturating_sub(1);
        self.write_log.push_back((seq, [0, 0, width, height]));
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

    fn compute_catchup_rects<'a>(
        &self,
        synced_seq: u64,
        incoming: &[[u32; 4]],
        used_rows: u32,
        slots_covered: bool,
        out: &'a mut [[u32; 4]; SPLIT_BUF_CAP],
    ) -> &'a [[u32; 4]] {
        if slots_covered {
            return &[];
        }
        let h = used_rows.min(self.height);
        let full_rect = (h > 0 && self.width > 0).then_some([0, 0, self.width, h]);
        let reset = synced_seq == 0 || synced_seq < self.log_base_seq;
        if reset && full_rect.is_none() {
            return &[];
        }
        let mut scratch = [[0u32; 4]; SPLIT_BUF_CAP];
        if reset {
            let len = subtract_full(out, &mut scratch, incoming, full_rect);
            return &out[..len];
        }
        let mut cur_len = 0;
        let mut in_out = true;
        for &(seq, rect) in &self.write_log {
            if seq <= synced_seq {
                continue;
            }
            if cur_len > 0 {
                let next_len = if in_out {
                    subtract_rect_list(&out[..cur_len], rect, &mut scratch, MAX_SPLIT_RECTS - 1)
                } else {
                    subtract_rect_list(&scratch[..cur_len], rect, out, MAX_SPLIT_RECTS - 1)
                };
                let Some(next_len) = next_len else {
                    let len = subtract_full(out, &mut scratch, incoming, full_rect);
                    return &out[..len];
                };
                in_out = !in_out;
                cur_len = next_len;
            }
            if in_out {
                out[cur_len] = rect;
            } else {
                scratch[cur_len] = rect;
            }
            cur_len += 1;
        }
        let len = subtract_all(out, cur_len, in_out, &mut scratch, incoming, full_rect);
        &out[..len]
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

/// Subtracts `cut` from `rect`, writing `0..=4` non-overlapping remaining sub-rectangles into
/// `out` and returning the count written.
fn subtract_rect(rect: [u32; 4], cut: [u32; 4], out: &mut [[u32; 4]; 4]) -> usize {
    let [rx, ry, rw, rh] = rect;
    let [cx, cy, cw, ch] = cut;
    if rw == 0 || rh == 0 {
        return 0;
    }
    let rx2 = rx.saturating_add(rw);
    let ry2 = ry.saturating_add(rh);
    let cx2 = cx.saturating_add(cw);
    let cy2 = cy.saturating_add(ch);
    if cw == 0 || ch == 0 || cx2 <= rx || cx >= rx2 || cy2 <= ry || cy >= ry2 {
        out[0] = rect;
        return 1;
    }
    let ix = rx.max(cx);
    let iy = ry.max(cy);
    let ix2 = rx2.min(cx2);
    let iy2 = ry2.min(cy2);
    let mut n = 0;
    if iy > ry {
        out[n] = [rx, ry, rw, iy - ry];
        n += 1;
    }
    if iy2 < ry2 {
        out[n] = [rx, iy2, rw, ry2 - iy2];
        n += 1;
    }
    if ix > rx {
        out[n] = [rx, iy, ix - rx, iy2 - iy];
        n += 1;
    }
    if ix2 < rx2 {
        out[n] = [ix2, iy, rx2 - ix2, iy2 - iy];
        n += 1;
    }
    n
}

fn subtract_rect_list(
    rects: &[[u32; 4]],
    cut: [u32; 4],
    out: &mut [[u32; 4]; SPLIT_BUF_CAP],
    limit: usize,
) -> Option<usize> {
    let cap = limit.min(SPLIT_BUF_CAP);
    let mut len = 0;
    for &r in rects {
        let mut pieces = [[0u32; 4]; 4];
        let count = subtract_rect(r, cut, &mut pieces);
        if len + count > cap {
            return None;
        }
        out[len..len + count].copy_from_slice(&pieces[..count]);
        len += count;
    }
    Some(len)
}

fn subtract_all(
    out: &mut [[u32; 4]; SPLIT_BUF_CAP],
    mut len: usize,
    mut in_out: bool,
    scratch: &mut [[u32; 4]; SPLIT_BUF_CAP],
    cuts: &[[u32; 4]],
    full_rect: Option<[u32; 4]>,
) -> usize {
    for &cut in cuts {
        if len == 0 {
            return 0;
        }
        let next_len = if in_out {
            subtract_rect_list(&out[..len], cut, scratch, MAX_SPLIT_RECTS)
        } else {
            subtract_rect_list(&scratch[..len], cut, out, MAX_SPLIT_RECTS)
        };
        let Some(next_len) = next_len else {
            return if let Some(r) = full_rect {
                out[0] = r;
                1
            } else {
                0
            };
        };
        in_out = !in_out;
        len = next_len;
    }
    if len > 0 && !in_out {
        out[..len].copy_from_slice(&scratch[..len]);
    }
    len
}

fn subtract_full(
    out: &mut [[u32; 4]; SPLIT_BUF_CAP],
    scratch: &mut [[u32; 4]; SPLIT_BUF_CAP],
    cuts: &[[u32; 4]],
    full_rect: Option<[u32; 4]>,
) -> usize {
    let Some(full) = full_rect else {
        return 0;
    };
    out[0] = full;
    subtract_all(out, 1, true, scratch, cuts, full_rect)
}

#[inline]
fn write_shared_rgba_rect(
    staging: &Staging,
    texture: &rune_gpu::Texture,
    x: u32,
    y: u32,
    w: u32,
    h: u32,
    bytes: &[u8],
) {
    let origin = rune_gpu::Origin3d { x, y, z: 0 };
    let layout = rune_gpu::TexelCopyBufferLayout {
        offset: 0,
        bytes_per_row: Some(w * 4),
        rows_per_image: Some(h),
    };
    let size = rune_gpu::Extent3d {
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
    /// Whether any shelf page ring currently tracks uncompleted GPU free-retirement fences.
    pub(super) fn has_pending_shelf_free_fences(&self) -> bool {
        self.uploads
            .block_images
            .page_rings
            .iter()
            .flatten()
            .any(|r| !r.free_fences.is_empty())
    }

    /// Seals newly freed shelf spans against each active texture's current GPU submission fence
    /// and advances `ImageAtlas` retirement serials strictly when hardware fences complete.
    pub(super) fn poll_shared_shelf_fences(&mut self, device: &rune_gpu::Device, images: &mut ImageAtlas) {
        rune_gpu::reap_shared_device(device);
        let len = self.images.len().min(images.pages.len());
        for index in 0..len {
            let Some((tex, _)) = self.images[index].as_ref() else { continue };
            if images.page_has_unsealed_frees(index)
                && let Some(serial) = images.seal_page_free_serial(index)
            {
                let mut fence = rune_gpu::shared_texture_fence(tex);
                if rune_gpu::is_shared_texture_fence_complete(tex, &mut fence) {
                    images.advance_page_retired_serial(index, serial);
                } else {
                    let (w, h) = (tex.width(), tex.height());
                    if index < self.uploads.block_images.page_rings.len() {
                        if !self.uploads.block_images.page_rings[index]
                            .as_ref()
                            .is_some_and(|r| r.matches(w, h))
                        {
                            self.uploads.block_images.page_rings[index] =
                                Some(PageTextureRing::new(w, h));
                        }
                        if let Some(ring) = self.uploads.block_images.page_rings[index].as_mut() {
                            ring.free_fences.push((serial, fence));
                        }
                    }
                }
            }
            if let Some(ring) = self
                .uploads
                .block_images
                .page_rings
                .get_mut(index)
                .and_then(Option::as_mut)
                && !ring.free_fences.is_empty()
            {
                let mut max_completed = 0u64;
                ring.free_fences.retain_mut(|(serial, fence)| {
                    if rune_gpu::is_shared_texture_fence_complete(tex, fence) {
                        max_completed = max_completed.max(*serial);
                        false
                    } else {
                        true
                    }
                });
                if max_completed > 0 {
                    images.advance_page_retired_serial(index, max_completed);
                }
                if ring.is_empty() {
                    self.uploads.block_images.page_rings[index] = None;
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn upload_shared_shelf_page(
        &mut self,
        device: &rune_gpu::Device,
        staging: &Staging,
        images: &mut ImageAtlas,
        index: usize,
        width: u32,
        height: u32,
        recreated: bool,
        force_full: bool,
        budget_remaining: &mut usize,
        deferred_uploaded_any: &mut bool,
        deferred_budgeted: &mut bool,
        dropped_or_replaced: &mut bool,
        rects: &mut super::images::UploadedRects,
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
                deferred_uploaded_any,
                |x, y, w, h, bytes| {
                    uploaded = true;
                    #[cfg(any(test, feature = "test-hooks"))]
                    crate::upload::worker::note_texture_write();
                    write_shared_rgba_rect(staging, texture, x, y, w, h, bytes);
                },
            );
            return uploaded;
        }

        // Disjoint freshly allocated or fence-retired shelf writes: direct `replaceRegion` with 0 waits & 0 rotations.
        if !force_full && images.page_writes_all_disjoint(index) {
            let mut uploaded = false;
            let track_ring = {
                let Self { images: slot_images, uploads, .. } = self;
                let texture = &slot_images[index].as_ref().unwrap().0;
                let mut ring = uploads.block_images.page_rings[index].as_mut();
                let track_ring = ring.is_some();
                *deferred_budgeted |= images.drain_page_uploads_budgeted(
                    index,
                    false,
                    budget_remaining,
                    deferred_uploaded_any,
                    |x, y, w, h, bytes| {
                        uploaded = true;
                        rects.record([x, y, w, h]);
                        #[cfg(any(test, feature = "test-hooks"))]
                        crate::upload::worker::note_texture_write();
                        write_shared_rgba_rect(staging, texture, x, y, w, h, bytes);
                        if let Some(r) = &mut ring {
                            r.record_write([x, y, w, h]);
                        }
                    },
                );
                track_ring
            };
            if track_ring {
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
            let mut uploaded = false;
            let track_ring = {
                let Self { images: slot_images, uploads, .. } = self;
                let texture = &slot_images[index].as_ref().unwrap().0;
                let mut ring = uploads.block_images.page_rings[index].as_mut();
                let track_ring = ring.is_some();
                *deferred_budgeted |= images.drain_page_uploads_budgeted(
                    index,
                    force_full,
                    budget_remaining,
                    deferred_uploaded_any,
                    |x, y, w, h, bytes| {
                        uploaded = true;
                        rects.record([x, y, w, h]);
                        #[cfg(any(test, feature = "test-hooks"))]
                        crate::upload::worker::note_texture_write();
                        write_shared_rgba_rect(staging, texture, x, y, w, h, bytes);
                        if !force_full
                            && let Some(r) = &mut ring
                        {
                            r.record_write([x, y, w, h]);
                        }
                    },
                );
                if uploaded
                    && force_full
                    && let Some(r) = ring
                {
                    r.record_full_overwrite(width, height);
                }
                track_ring
            };
            if track_ring {
                self.trim_idle_ring_spares(index);
            }
            return uploaded;
        }

        // Active texture is in flight on the GPU: budget incoming writes FIRST so we subtract only
        // writes that will actually land this frame (and skip rotating entirely if all pending
        // writes on this page defer past this frame's budget).
        let mut incoming_rects = self.uploads.block_images.page_rings[index]
            .as_mut()
            .map_or_else(Vec::new, |r| {
                r.incoming_scratch.clear();
                std::mem::take(&mut r.incoming_scratch)
            });
        let has_incremental = !force_full
            && images.peek_budgeted_pending_write_rects(
                index,
                *budget_remaining,
                *deferred_uploaded_any,
                &mut incoming_rects,
            );
        if has_incremental && incoming_rects.is_empty() {
            if let Some(ring) = self.uploads.block_images.page_rings[index].as_mut() {
                ring.incoming_scratch = incoming_rects;
            }
            *deferred_budgeted = true;
            return false;
        }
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
                        &self.spatial_buf,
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
                    &self.spatial_buf,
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
            let mut catchup_buf = [[0u32; 4]; SPLIT_BUF_CAP];
            let catchup = self.uploads.block_images.page_rings[index]
                .as_ref()
                .unwrap()
                .compute_catchup_rects(
                    next.synced_seq,
                    &incoming_rects,
                    used_rows,
                    slots_covered,
                    &mut catchup_buf,
                );
            let prev_tex = &self.images[index].as_ref().unwrap().0;
            for &[cx, cy, cw, ch] in catchup {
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
        if effective_force_full { rects.mark_full(); }

        // Swap the idle slot into `self.images[index]` and park the in-flight slot in `ring.spares`.
        let (prev_tex, prev_bind) = self.images[index]
            .replace((next.texture, next.bind))
            .expect("active shelf page texture");
        {
            let ring = self.uploads.block_images.page_rings[index].as_mut().unwrap();
            incoming_rects.clear();
            ring.incoming_scratch = incoming_rects;
            let prev_seq = ring.active_seq;
            ring.free_fences.clear();
            ring.spares.push(RingSpare {
                texture: prev_tex,
                bind: prev_bind,
                bind_gen: current_bind_gen,
                synced_seq: prev_seq,
            });
            ring.trim_excess_idle_spares();
        }
        images.retire_all_page_frees(index);
        #[cfg(any(test, feature = "test-hooks"))]
        crate::upload::worker::note_ring_rotation();
        self.layers.bump_image_version_preserving_uvs(index);
        *dropped_or_replaced = true;

        // Write this frame's budgeted rectangles directly into the now-active idle texture.
        let Self { images: slot_images, uploads, .. } = self;
        let texture = &slot_images[index].as_ref().unwrap().0;
        let mut ring = uploads.block_images.page_rings[index].as_mut();
        let mut uploaded = false;
        *deferred_budgeted |= images.drain_page_uploads_budgeted(
            index,
            effective_force_full,
            budget_remaining,
            deferred_uploaded_any,
            |x, y, w, h, bytes| {
                uploaded = true;
                rects.record([x, y, w, h]);
                #[cfg(any(test, feature = "test-hooks"))]
                crate::upload::worker::note_texture_write();
                write_shared_rgba_rect(staging, texture, x, y, w, h, bytes);
                if !effective_force_full
                    && let Some(r) = &mut ring
                {
                    r.record_write([x, y, w, h]);
                }
            },
        );
        if uploaded
            && effective_force_full
            && let Some(r) = ring
        {
            r.record_full_overwrite(width, height);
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
        let mut out = [[0u32; 4]; SPLIT_BUF_CAP];
        let slot = [0, 0, 512, 512];
        for frame in 0..600u64 {
            let synced = frame.saturating_sub(3);
            let catchup = ring.compute_catchup_rects(synced, &[slot], 512, true, &mut out);
            assert!(catchup.is_empty(), "full-slot Pixels overwrite must copy 0 extra bytes");
            ring.record_write(slot);
            assert_eq!(ring.write_log.len(), 1, "covered older full-slot writes must coalesce");
        }
    }

    #[test]
    fn sub_rect_catchup_copies_only_missed_uncovered_rects() {
        let mut ring = PageTextureRing::new(256, 256);
        let mut out = [[9u32; 4]; SPLIT_BUF_CAP];
        let r1 = [0, 0, 32, 32];
        let r2 = [32, 0, 32, 32];
        let r3 = [64, 0, 32, 32];
        let r4 = [96, 0, 32, 32];

        ring.record_write(r1);
        let seq_after_1 = ring.active_seq;
        ring.record_write(r2);
        ring.record_write(r3);

        // Spare synced at seq_after_1 rotates in while r4 arrives -> must catch up ONLY r2 and r3.
        let catchup = ring.compute_catchup_rects(seq_after_1, &[r4], 32, false, &mut out);
        assert_eq!(catchup, [r2, r3].as_slice());

        // If r2 is completely overwritten by incoming r2, only r3 needs catch-up!
        let catchup_overwrite = ring.compute_catchup_rects(seq_after_1, &[r2], 32, false, &mut out);
        assert_eq!(catchup_overwrite, [r3].as_slice());
    }

    #[test]
    fn subtract_rect_handles_partial_overlap_without_gaps_or_duplicates() {
        let mut out = [[0u32; 4]; 4];
        let len = subtract_rect([0, 0, 100, 100], [25, 25, 50, 50], &mut out);
        // Area of 100x100 minus 50x50 = 7500 pixels across 4 disjoint strips.
        let area: u32 = out[..len].iter().map(|r| r[2] * r[3]).sum();
        assert_eq!(len, 4);
        assert_eq!(area, 7500);
    }

    #[test]
    fn write_log_eviction_and_stack_subtract_parity() {
        let mut out = [[u32::MAX; 4]; SPLIT_BUF_CAP];
        let mut ring = PageTextureRing::new(512, 512);
        for i in 0..(MAX_WRITE_LOG as u32 + 5) {
            ring.record_write([i * 2, 0, 1, 1]);
        }
        assert_eq!(ring.write_log.len(), MAX_WRITE_LOG);
        assert_eq!(ring.log_base_seq, 6);
        assert_eq!(ring.write_log.front(), Some(&(7, [10, 0, 1, 1])));
        assert_eq!(ring.write_log.back(), Some(&(70, [136, 0, 1, 1])));
        assert_eq!(
            ring.compute_catchup_rects(5, &[], 16, false, &mut out),
            [[0, 0, 512, 16]].as_slice()
        );
        let exact = ring.compute_catchup_rects(6, &[], 16, false, &mut out);
        assert_eq!(exact.len(), MAX_WRITE_LOG);
        assert_eq!(exact.first(), Some(&[10, 0, 1, 1]));
        assert_eq!(exact.last(), Some(&[136, 0, 1, 1]));
        assert!(ring.compute_catchup_rects(70, &[], 16, false, &mut out).is_empty());

        let area = |rs: &[[u32; 4]]| -> u32 { rs.iter().map(|r| r[2] * r[3]).sum() };
        let disjoint = |rs: &[[u32; 4]]| {
            rs.iter().enumerate().all(|(i, a)| {
                rs[i + 1..].iter().all(|b| {
                    a[0] + a[2] <= b[0]
                        || b[0] + b[2] <= a[0]
                        || a[1] + a[3] <= b[1]
                        || b[1] + b[3] <= a[1]
                })
            })
        };
        let mut ring = PageTextureRing::new(100, 100);
        let cuts = [[10, 10, 20, 20], [50, 50, 30, 20], [20, 20, 15, 15]];
        let rem = ring.compute_catchup_rects(0, &cuts, 100, false, &mut out);
        assert_eq!(area(rem), 8875);
        assert!(disjoint(rem));
        let even_rem = ring.compute_catchup_rects(0, &cuts[..2], 100, false, &mut out);
        assert_eq!(area(even_rem), 9000);
        assert!(disjoint(even_rem));
        assert!(
            ring.compute_catchup_rects(0, &[[0, 0, 50, 100], [50, 0, 50, 100]], 100, false, &mut out)
                .is_empty()
        );
        ring.record_write([0, 0, 100, 100]);
        ring.record_write([20, 20, 60, 60]);
        let half = ring.compute_catchup_rects(1, &[[0, 0, 100, 50]], 100, false, &mut out);
        assert_eq!(area(half), 5000);
        assert!(disjoint(half));

        let mut ring = PageTextureRing::new(256, 256);
        for i in 0..32u32 {
            ring.record_write([i * 2, 0, 1, 200]);
        }
        ring.record_write([0, 20, 200, 1]);
        assert_eq!(
            ring.compute_catchup_rects(1, &[[0, 0, 10, 200]], 200, false, &mut out),
            [[10, 0, 246, 200]].as_slice()
        );
        assert!(ring.compute_catchup_rects(1, &[], 0, false, &mut out).is_empty());

        let mut ring = PageTextureRing::new(256, 256);
        for i in 0..32u32 {
            ring.record_write([i * 2, 0, 1, 100]);
        }
        assert_eq!(
            ring.compute_catchup_rects(1, &[[0, 20, 200, 1]], 100, false, &mut out).len(),
            MAX_SPLIT_RECTS
        );
        assert_eq!(
            ring.compute_catchup_rects(1, &[[0, 20, 200, 1], [0, 50, 200, 1]], 100, false, &mut out),
            [[0, 0, 256, 100]].as_slice()
        );

        let holes: Vec<[u32; 4]> = (0..22u32).map(|i| [2 + 4 * i, 2 + 4 * i, 1, 1]).collect();
        let ring = PageTextureRing::new(256, 256);
        assert_eq!(
            ring.compute_catchup_rects(0, &holes[..21], 256, false, &mut out).len(),
            MAX_SPLIT_RECTS
        );
        assert_eq!(
            ring.compute_catchup_rects(0, &holes, 256, false, &mut out),
            [[0, 0, 256, 256]].as_slice()
        );
    }

    #[test]
    fn incoming_scratch_starts_unallocated_and_shrinks_on_trim_idle_spares() {
        let mut ring = PageTextureRing::new(128, 128);
        assert_eq!(ring.incoming_scratch.capacity(), 0);
        ring.incoming_scratch.extend([[0, 0, 8, 8], [8, 0, 8, 8]]);
        assert!(ring.incoming_scratch.capacity() > 0);
        assert!(!ring.trim_idle_spares(), "trimming only scratch must not report dropped spares");
        assert!(ring.incoming_scratch.is_empty());
        assert_eq!(ring.incoming_scratch.capacity(), 0);
    }
}
