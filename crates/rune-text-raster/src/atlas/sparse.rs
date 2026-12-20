//! Sparse CPU storage for GPU-backed glyph atlas pages (`AtlasBacking::Gpu`).
//!
//! In GPU-backed mode, full `2048 × H` flat page shadows (`Atlas::data`, `AtlasPage::data`,
//! up to 4 MiB per page) are released after upload. Windfoil GPU-filled glyphs (`Atlas::reserve`)
//! retain zero CPU pixel bytes (they regenerate from `Fill` + `OutlineStore`), while CPU-written
//! masks (`put`, `put_bordered`, `write_bordered`, `write_cpu_fill`) are stored tightly packed
//! without row gutters, aprons, shelf slack, or power-of-two rounding. Incremental GPU frames
//! drain only pending entries and drop the pending queue immediately after upload; texture growth,
//! `invalidate()`, device loss, disk mask snapshots, gradient text, and on-demand CPU captures
//! recover every live CPU mask losslessly from this compact store.

use std::mem::size_of;

use super::{ATLAS_SIZE, Atlas};

mod backing;
#[doc(hidden)] pub use backing::{clamp_rows, mark_dirty, union_rows};

/// How an [`Atlas`] stores CPU-rasterized glyph and icon masks.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AtlasBacking {
    /// Maintains flat `2048 × H` per-page byte arrays (`Atlas::data`, `AtlasPage::data`) for
    /// direct CPU rasterization and legacy callers.
    #[default]
    Cpu,
    /// Drops flat `2048 × H` page shadows after GPU upload. GPU-filled Windfoil masks hold zero
    /// CPU pixel bytes; CPU-written masks stay tightly packed for incremental uploads and
    /// lossless recovery on texture growth, device loss, or on-demand CPU readback.
    Gpu,
}

/// Coordinates of one CPU-written mask recorded while a page is in [`AtlasBacking::Cpu`], used
/// once when migrating that page to [`AtlasBacking::Gpu`] so live masks survive dropping `data`.
#[derive(Clone, Copy)]
#[doc(hidden)] pub struct CpuSlot {
    x: u16,
    y: u16,
    w: u16,
    h: u16,
    bordered: bool,
}

/// One live CPU-written mask on a GPU-backed page: tightly packed raw pixels live in
/// `SparsePage::slab[off..off + w * h]` without the 1-texel gutter or bordered icon apron.
#[derive(Clone, Copy)]
#[doc(hidden)] pub struct SparseEntry {
    x: u16,
    y: u16,
    w: u16,
    h: u16,
    /// True for `put_bordered`/`write_bordered`: shelf slot is `(w + 2) × (h + 2)` with a 1-px
    /// transparent apron inside the slot plus 1-px outer gutter (upload `(w + 4) × (h + 4)` at
    /// `(x - 1, y - 1)`). False for `put`/`write_cpu_fill`: upload `(w + 2) × (h + 2)` at
    /// `(x - 1, y - 1)`.
    bordered: bool,
    /// Whether this entry's index is already queued in `SparsePage::pending`.
    pending: bool,
    off: u32,
}

impl SparseEntry {
    #[inline]
    fn len(self) -> usize {
        usize::from(self.w) * usize::from(self.h)
    }

    #[inline]
    fn inner_origin(self) -> (u16, u16) {
        if self.bordered { (self.x + 1, self.y + 1) } else { (self.x, self.y) }
    }

    #[inline]
    fn slice(self, slab: &[u8]) -> &[u8] {
        let start = self.off as usize;
        &slab[start..start + self.len()]
    }

    #[inline]
    fn upload_rows(self) -> (u32, u32) {
        let pad: u32 = if self.bordered { 3 } else { 1 };
        (u32::from(self.y) - 1, (u32::from(self.y) + u32::from(self.h) + pad).min(ATLAS_SIZE))
    }
}

/// Per-page sparse mask store and transient GPU upload queue.
#[derive(Default)]
#[doc(hidden)] pub struct SparsePage {
    pub entries: Vec<SparseEntry>,
    pub slab: Vec<u8>,
    pending: Vec<u32>,
    /// O(1) lookup from inner mask origin `(ix, iy)` to entry index in `entries`.
    pub index: crate::FxHashMap<(u16, u16), u32>,
    /// True when the page's full sparse contents must be uploaded on the next GPU pass (new or
    /// grown texture, `invalidate()`, `resend_page()`, or `resend_rows()`).
    #[doc(hidden)] pub full_resend: bool,
    /// True while a full-width `dirty` band was widened by `Atlas` itself (`resend_page` /
    /// `widen_dirty_rows`) rather than by an external caller editing `dirty` directly.
    #[doc(hidden)] pub resent_by_atlas: bool,
    /// True when an external caller populated `page.data` directly outside `Atlas`'s shelf APIs,
    /// so GPU upload keeps `page.data` intact instead of dropping it.
    #[doc(hidden)] pub external_data: bool,
    /// True when an existing sparse slot was overwritten in place (`update_bordered`) since the
    /// last GPU drain, so the upload is not strictly append-only.
    #[doc(hidden)] pub in_place_overwrite: bool,
    /// Slot metadata recorded in [`AtlasBacking::Cpu`] so migrating to [`AtlasBacking::Gpu`]
    /// preserves every `put`, `put_bordered`, animated slot, and `write_cpu_fill` mask.
    pub cpu_slots: Vec<CpuSlot>,
}

impl SparsePage {
    #[inline]
    #[doc(hidden)] pub fn heap_bytes(&self) -> usize {
        self.slab.capacity()
            .saturating_add(self.entries.capacity().saturating_mul(size_of::<SparseEntry>()))
            .saturating_add(self.pending.capacity().saturating_mul(size_of::<u32>()))
            .saturating_add(self.index.capacity().saturating_mul(size_of::<((u16, u16), u32)>()))
            .saturating_add(self.cpu_slots.capacity().saturating_mul(size_of::<CpuSlot>()))
    }

    /// CPU heap residency `(allocated, used, pinned, evictable)` matching [`Self::trim_unused`].
    #[doc(hidden)] pub fn residency_bytes(&self) -> (u64, u64, u64, u64) {
        let allocated = self.heap_bytes() as u64;
        if allocated == 0 {
            return (0, 0, 0, 0);
        }
        let used = (self.slab.len()
            .saturating_add(self.entries.len().saturating_mul(size_of::<SparseEntry>()))
            .saturating_add(self.pending.len().saturating_mul(size_of::<u32>()))
            .saturating_add(self.index.len().saturating_mul(size_of::<((u16, u16), u32)>()))
            .saturating_add(self.cpu_slots.len().saturating_mul(size_of::<CpuSlot>()))) as u64;
        let used = used.min(allocated);
        let evictable = if self.entries.is_empty() {
            if self.cpu_slots.is_empty() {
                allocated
            } else {
                allocated.saturating_sub(self.cpu_slots.capacity().saturating_mul(size_of::<CpuSlot>()) as u64)
            }
        } else {
            let mut ev = 0u64;
            if self.pending.is_empty() {
                ev = ev.saturating_add(self.pending.capacity().saturating_mul(size_of::<u32>()) as u64);
            }
            if self.cpu_slots.is_empty() {
                ev = ev.saturating_add(self.cpu_slots.capacity().saturating_mul(size_of::<CpuSlot>()) as u64);
            }
            let slab_keep = self.slab.len().saturating_mul(2).max(4096);
            if self.slab.capacity() > slab_keep {
                ev = ev.saturating_add((self.slab.capacity() - slab_keep) as u64);
            }
            let ent_keep = self.entries.len().saturating_mul(2).max(32);
            if self.entries.capacity() > ent_keep {
                ev = ev.saturating_add((self.entries.capacity() - ent_keep).saturating_mul(size_of::<SparseEntry>()) as u64);
            }
            let idx_keep = self.index.len().saturating_mul(2).max(32);
            if self.index.capacity() > idx_keep {
                ev = ev.saturating_add((self.index.capacity() - idx_keep).saturating_mul(size_of::<((u16, u16), u32)>()) as u64);
            }
            ev.min(allocated)
        };
        (allocated, used, allocated.saturating_sub(evictable), evictable)
    }

    #[inline]
    #[doc(hidden)] pub fn has_masks(&self) -> bool {
        !self.entries.is_empty()
    }

    /// Whether `(x, y)` names a live CPU-written mask origin (or, when `allow_apron` is true for
    /// filtered icon quads, the 1-texel outer apron of a `bordered` icon slot).
    #[inline]
    #[doc(hidden)] pub fn contains_mask(&self, x: u16, y: u16, allow_apron: bool) -> bool {
        if self.index.contains_key(&(x, y)) {
            return true;
        }
        allow_apron
            && x.checked_add(1).zip(y.checked_add(1)).is_some_and(|inner| {
                self.index.get(&inner).is_some_and(|&idx| self.entries[idx as usize].bordered)
            })
    }

    /// Whether `(x, y)` names a live CPU-written slot recorded in `cpu_slots` (for a flat CPU
    /// `page_data` buffer of `max_rows` rows), allowing the 1-texel outer apron `(s.x, s.y)` of a
    /// `bordered` icon slot when `allow_apron` is true.
    #[doc(hidden)] pub fn contains_cpu_slot(
        &self,
        x: u16,
        y: u16,
        allow_apron: bool,
        max_rows: usize,
    ) -> bool {
        self.cpu_slots.iter().any(|s| {
            if s.w == 0 || s.h == 0 {
                return false;
            }
            if s.bordered {
                let (ix, iy) = (s.x.saturating_add(1), s.y.saturating_add(1));
                let inner_hit = ix == x && iy == y;
                let apron_hit = allow_apron && s.x == x && s.y == y;
                if !inner_hit && !apron_hit {
                    return false;
                }
                usize::from(iy)
                    .saturating_add(usize::from(s.h))
                    .saturating_add(usize::from(apron_hit))
                    <= max_rows
            } else {
                s.x == x
                    && s.y == y
                    && usize::from(s.y).saturating_add(usize::from(s.h)) <= max_rows
            }
        })
    }

    #[inline]
    #[doc(hidden)] pub fn has_pending_work(&self) -> bool {
        self.full_resend || !self.pending.is_empty()
    }

    #[doc(hidden)] pub fn clear_and_free(&mut self) {
        self.entries = Vec::new();
        self.slab = Vec::new();
        self.pending = Vec::new();
        self.index = Default::default();
        self.cpu_slots = Vec::new();
        self.full_resend = false;
        self.resent_by_atlas = false;
        self.external_data = false;
        self.in_place_overwrite = false;
    }

    /// Clears all entries and staged masks while retaining `entries`, `slab`, `pending`, and
    /// `index` capacities so active page evictions refill with zero heap reallocations.
    /// [`Self::trim_unused`] still releases empty buffers at rest.
    #[doc(hidden)] pub fn clear_keeping_capacity(&mut self) {
        self.entries.clear();
        self.slab.clear();
        self.pending.clear();
        self.index.clear();
        self.cpu_slots.clear();
        self.full_resend = false;
        self.resent_by_atlas = false;
        self.external_data = false;
        self.in_place_overwrite = false;
    }

    #[doc(hidden)] pub fn record_cpu_slot(&mut self, x: u32, y: u32, w: u32, h: u32, bordered: bool) {
        self.cpu_slots.push(CpuSlot {
            x: x as u16,
            y: y as u16,
            w: w as u16,
            h: h as u16,
            bordered,
        });
    }

    /// Extracts all recorded [`CpuSlot`] masks from a flat `2048 × H` CPU page buffer into this
    /// sparse store and frees `cpu_slots`.
    #[doc(hidden)] pub fn migrate_from_cpu(&mut self, data: &[u8]) {
        let slots = std::mem::take(&mut self.cpu_slots);
        if slots.is_empty() || data.is_empty() {
            return;
        }
        let stride = ATLAS_SIZE as usize;
        let max_rows = data.len() / stride;
        let mut extra_bytes = 0usize;
        for s in &slots {
            extra_bytes = extra_bytes.saturating_add(usize::from(s.w) * usize::from(s.h));
        }
        self.entries.reserve(slots.len());
        self.slab.reserve(extra_bytes);
        for s in slots {
            let (ix, iy) = if s.bordered {
                (usize::from(s.x) + 1, usize::from(s.y) + 1)
            } else {
                (usize::from(s.x), usize::from(s.y))
            };
            let (w, h) = (usize::from(s.w), usize::from(s.h));
            if w == 0 || h == 0 || ix + w > stride || iy + h > max_rows {
                continue;
            }
            let key = (ix as u16, iy as u16);
            if let Some(&existing) = self.index.get(&key) {
                let e = self.entries[existing as usize];
                if e.x == s.x && e.y == s.y && e.w == s.w && e.h == s.h && e.bordered == s.bordered {
                    let off = e.off as usize;
                    for row in 0..h {
                        let src = (iy + row) * stride + ix;
                        let dst = off + row * w;
                        self.slab[dst..dst + w].copy_from_slice(&data[src..src + w]);
                    }
                    continue;
                }
            }
            let off = self.slab.len() as u32;
            for row in 0..h {
                let src = (iy + row) * stride + ix;
                self.slab.extend_from_slice(&data[src..src + w]);
            }
            let idx = self.entries.len() as u32;
            self.entries.push(SparseEntry {
                x: s.x,
                y: s.y,
                w: s.w,
                h: s.h,
                bordered: s.bordered,
                pending: false,
                off,
            });
            self.index.insert(key, idx);
        }
    }

    /// Appends a new mask and stages it for the next GPU upload.
    #[doc(hidden)] pub fn push(&mut self, x: u32, y: u32, w: u32, h: u32, bordered: bool, src: &[u8]) {
        let len = (w as usize) * (h as usize);
        debug_assert!(src.len() >= len);
        let off = self.slab.len() as u32;
        self.slab.extend_from_slice(&src[..len]);
        let idx = self.entries.len() as u32;
        let entry = SparseEntry {
            x: x as u16,
            y: y as u16,
            w: w as u16,
            h: h as u16,
            bordered,
            pending: true,
            off,
        };
        self.index.insert(entry.inner_origin(), idx);
        self.entries.push(entry);
        self.pending.push(idx);
    }

    /// Overwrites an existing bordered icon slot in place without allocating, staging it once
    /// per upload batch.
    #[doc(hidden)] pub fn update_bordered(&mut self, x: u32, y: u32, px: u32, cov: &[u8]) {
        let len = (px as usize) * (px as usize);
        debug_assert!(cov.len() >= len);
        let key = ((x + 1) as u16, (y + 1) as u16);
        if let Some(&idx) = self.index.get(&key) {
            let e = &mut self.entries[idx as usize];
            if e.bordered && u32::from(e.x) == x && u32::from(e.y) == y && u32::from(e.w) == px && u32::from(e.h) == px {
                let off = e.off as usize;
                self.slab[off..off + len].copy_from_slice(&cov[..len]);
                self.in_place_overwrite = true;
                if !e.pending {
                    e.pending = true;
                    self.pending.push(idx);
                }
                return;
            }
        }
        self.push(x, y, px, px, true, cov);
    }

    /// Drains pending or full-page uploads into `upload(x, y, w, h, bytes)`, coalescing
    /// strictly adjacent same-shelf masks into `scratch` strips and releasing the transient
    /// pending index queue immediately. Returns `(did_full, non_append_overwrite)`.
    #[doc(hidden)] pub fn drain_uploads(
        &mut self,
        force_full: bool,
        scratch: &mut Vec<u8>,
        mut upload: impl FnMut(u32, u32, u32, u32, &[u8]),
    ) -> (bool, bool) {
        let full = force_full || self.full_resend;
        self.full_resend = false;
        let had_in_place = std::mem::take(&mut self.in_place_overwrite);
        let mut pending = std::mem::take(&mut self.pending);
        if full {
            for entry in &mut self.entries {
                entry.pending = false;
            }
            if self.entries.len() > 1 && !self.entries.is_sorted_by_key(|e| (e.y, e.x)) {
                let mut order: Vec<u32> = (0..self.entries.len() as u32).collect();
                let entries = &self.entries;
                rune_core::sort::small_sort_unstable_by(&mut order, |&a, &b| {
                    let (ea, eb) = (entries[a as usize], entries[b as usize]);
                    (ea.y, ea.x) < (eb.y, eb.x)
                });
                flush_coalesced_indices(&order, &self.entries, &self.slab, scratch, &mut upload);
            } else {
                flush_coalesced_slice(&self.entries, &self.slab, scratch, &mut upload);
            }
            return (true, true);
        }
        if pending.is_empty() {
            return (false, had_in_place);
        }
        for &idx in &pending {
            if let Some(entry) = self.entries.get_mut(idx as usize) {
                entry.pending = false;
            }
        }
        if pending.len() > 1 {
            let entries = &self.entries;
            let key = |i: u32| entries.get(i as usize).map_or((u16::MAX, u16::MAX), |e| (e.y, e.x));
            rune_core::sort::small_sort_unstable_by(&mut pending, |&a, &b| key(a) < key(b));
        }
        flush_coalesced_indices(&pending, &self.entries, &self.slab, scratch, &mut upload);
        (false, had_in_place)
    }

    #[doc(hidden)] pub fn find_mask(&self, x: u32, y: u32, w: u32, h: u32) -> Option<&[u8]> {
        let &idx = self.index.get(&(u16::try_from(x).ok()?, u16::try_from(y).ok()?))?;
        let e = self.entries[idx as usize];
        (u32::from(e.w) == w && u32::from(e.h) == h).then(|| e.slice(&self.slab))
    }

    /// Blits every live sparse mask into flat `data` (skipping rows inside `skip_rows` so an
    /// external caller's pending rows are never overwritten), records their `cpu_slots`, clears
    /// sparse storage and `pending`, and returns the union row band of any masks that were
    /// still pending GPU upload.
    #[doc(hidden)] pub fn merge_into_cpu_data(
        &mut self,
        data: &mut Vec<u8>,
        skip_rows: Option<(u32, u32)>,
    ) -> Option<(u32, u32)> {
        self.full_resend = false;
        self.in_place_overwrite = false;
        self.pending = Vec::new();
        self.index = Default::default();
        let entries = std::mem::take(&mut self.entries);
        let slab = std::mem::take(&mut self.slab);
        if entries.is_empty() {
            return None;
        }
        let max_y1 = entries.iter().map(|e| e.upload_rows().1).max().unwrap_or(0);
        if max_y1 > 0 {
            super::trim::ensure_rows(data, max_y1);
        }
        let stride = ATLAS_SIZE as usize;
        let max_rows = (data.len() / stride) as u32;
        let skipped = |y: u32| skip_rows.is_some_and(|(a, b)| y >= a && y < b);
        let mut pending_rows = None;
        for e in entries {
            self.cpu_slots.push(CpuSlot { x: e.x, y: e.y, w: e.w, h: e.h, bordered: e.bordered });
            if e.pending {
                pending_rows = union_rows(pending_rows, Some(e.upload_rows()));
            }
            let (ax, ay, w, h) = (u32::from(e.x), u32::from(e.y), u32::from(e.w), u32::from(e.h));
            let pad: u32 = if e.bordered { 2 } else { 1 };
            let x0 = (ax - 1) as usize;
            let x1 = (ax + w + pad * 2 - 1) as usize;
            let (y_top, y_bot) = (ay - 1, (ay + h + pad * 2 - 1).min(max_rows));
            for gy in y_top..y_bot {
                if skipped(gy) { continue; }
                let row_start = gy as usize * stride;
                data[row_start + x0..row_start + x1].fill(0);
            }
            let (ix, iy) = if e.bordered { (ax + 1, ay + 1) } else { (ax, ay) };
            let src = e.slice(&slab);
            let (w_u, h_u) = (w as usize, h as usize);
            for row in 0..h_u {
                let gy = iy + row as u32;
                if gy >= max_rows || skipped(gy) { continue; }
                let dst = gy as usize * stride + ix as usize;
                data[dst..dst + w_u].copy_from_slice(&src[row * w_u..(row + 1) * w_u]);
            }
        }
        pending_rows
    }

    #[doc(hidden)] pub fn blit_into(&self, out: &mut [u8]) {
        let stride = ATLAS_SIZE as usize;
        let max_rows = out.len() / stride;
        for entry in &self.entries {
            let (ix, iy) = if entry.bordered {
                (usize::from(entry.x) + 1, usize::from(entry.y) + 1)
            } else {
                (usize::from(entry.x), usize::from(entry.y))
            };
            let (w, h) = (usize::from(entry.w), usize::from(entry.h));
            if ix + w > stride || iy + h > max_rows {
                continue;
            }
            let src = entry.slice(&self.slab);
            for row in 0..h {
                let dst = (iy + row) * stride + ix;
                out[dst..dst + w].copy_from_slice(&src[row * w..(row + 1) * w]);
            }
        }
    }

    #[doc(hidden)] pub fn trim_unused(&mut self) {
        if self.entries.is_empty() {
            if self.entries.capacity() > 0 { self.entries = Vec::new(); }
            if self.slab.capacity() > 0 { self.slab = Vec::new(); }
            if self.pending.capacity() > 0 { self.pending = Vec::new(); }
            if self.index.capacity() > 0 { self.index = Default::default(); }
            if self.cpu_slots.is_empty() && self.cpu_slots.capacity() > 0 {
                self.cpu_slots = Vec::new();
            }
            return;
        }
        if self.pending.is_empty() && self.pending.capacity() > 0 {
            self.pending = Vec::new();
        }
        if self.cpu_slots.is_empty() && self.cpu_slots.capacity() > 0 {
            self.cpu_slots = Vec::new();
        }
        let slab_keep = self.slab.len().saturating_mul(2).max(4096);
        if self.slab.capacity() > slab_keep {
            self.slab.shrink_to(slab_keep);
        }
        let entries_keep = self.entries.len().saturating_mul(2).max(32);
        if self.entries.capacity() > entries_keep {
            self.entries.shrink_to(entries_keep);
        }
        let idx_keep = self.index.len().saturating_mul(2).max(32);
        if self.index.capacity() > crate::hash_usable_cap(idx_keep) {
            self.index.shrink_to(idx_keep);
        }
    }
}

/// Maximum byte size of a coalesced same-shelf sparse upload strip (`256 KiB`), keeping
/// `scratch` well under `RECT_GATHER_MAX` while collapsing sequential shelf placements.
const SPARSE_BATCH_MAX_BYTES: usize = 256 * 1024;

#[inline]
fn entry_upload_rect(entry: SparseEntry) -> (u32, u32, u32, u32) {
    let pad: u32 = if entry.bordered { 2 } else { 1 };
    let x0 = u32::from(entry.x) - 1;
    let y0 = u32::from(entry.y) - 1;
    let x1 = x0 + u32::from(entry.w) + pad * 2;
    let y1 = y0 + u32::from(entry.h) + pad * 2;
    (x0, y0, x1, y1)
}

#[inline]
fn can_coalesce(batch: (u32, u32, u32, u32), next: (u32, u32, u32, u32)) -> bool {
    next.1 == batch.1
        && next.0 <= batch.2
        && ((batch.2.max(next.2) - batch.0) as usize)
            .saturating_mul((batch.3.max(next.3) - batch.1) as usize)
            <= SPARSE_BATCH_MAX_BYTES
}

fn emit_batch(
    batch: (u32, u32, u32, u32),
    slab: &[u8],
    scratch: &mut Vec<u8>,
    upload: &mut impl FnMut(u32, u32, u32, u32, &[u8]),
    mut entries: impl Iterator<Item = SparseEntry>,
) {
    let (bx0, by0, bx1, by1) = batch;
    let (bw, bh) = (bx1 - bx0, by1 - by0);
    let bw_u = bw as usize;
    let total = bw_u * (bh as usize);
    if total > SPARSE_BATCH_MAX_BYTES {
        // Multi-entry batches are already bounded by `can_coalesce`; only a single oversized
        // mask exceeds `SPARSE_BATCH_MAX_BYTES`. Split it into `<= 256 KiB` row bands so
        // `scratch` never spikes above the cap.
        let Some(entry) = entries.next() else { return };
        debug_assert!(entries.next().is_none());
        let (ix, iy) = entry.inner_origin();
        let dx = (u32::from(ix) - bx0) as usize;
        let iy_u32 = u32::from(iy);
        let (w_u, h_u32) = (usize::from(entry.w), u32::from(entry.h));
        let src = entry.slice(slab);
        let band_rows = (SPARSE_BATCH_MAX_BYTES / bw_u.max(1)).max(1) as u32;
        let mut band_y = 0u32;
        while band_y < bh {
            let rows = band_rows.min(bh - band_y);
            let band_bytes = bw_u * (rows as usize);
            scratch.clear();
            scratch.resize(band_bytes, 0);
            for r in 0..rows {
                let gy = by0 + band_y + r;
                if gy >= iy_u32 && gy < iy_u32 + h_u32 {
                    let src_row = (gy - iy_u32) as usize;
                    let dst = (r as usize) * bw_u + dx;
                    scratch[dst..dst + w_u]
                        .copy_from_slice(&src[src_row * w_u..(src_row + 1) * w_u]);
                }
            }
            upload(bx0, by0 + band_y, bw, rows, &scratch[..band_bytes]);
            band_y += rows;
        }
        return;
    }
    scratch.clear();
    scratch.resize(total, 0);
    for entry in entries {
        let (ix, iy) = entry.inner_origin();
        let dx = (u32::from(ix) - bx0) as usize;
        let dy = (u32::from(iy) - by0) as usize;
        let (w_u, h_u) = (usize::from(entry.w), usize::from(entry.h));
        let src = entry.slice(slab);
        for row in 0..h_u {
            let dst = (dy + row) * bw_u + dx;
            scratch[dst..dst + w_u].copy_from_slice(&src[row * w_u..(row + 1) * w_u]);
        }
    }
    upload(bx0, by0, bw, bh, &scratch[..total]);
}

fn flush_coalesced_slice(
    entries: &[SparseEntry],
    slab: &[u8],
    scratch: &mut Vec<u8>,
    upload: &mut impl FnMut(u32, u32, u32, u32, &[u8]),
) {
    let mut start = 0usize;
    while start < entries.len() {
        let mut batch = entry_upload_rect(entries[start]);
        let mut end = start + 1;
        while end < entries.len() {
            let next = entry_upload_rect(entries[end]);
            if !can_coalesce(batch, next) {
                break;
            }
            batch.2 = batch.2.max(next.2);
            batch.3 = batch.3.max(next.3);
            end += 1;
        }
        emit_batch(batch, slab, scratch, upload, entries[start..end].iter().copied());
        start = end;
    }
}

fn flush_coalesced_indices(
    indices: &[u32],
    entries: &[SparseEntry],
    slab: &[u8],
    scratch: &mut Vec<u8>,
    upload: &mut impl FnMut(u32, u32, u32, u32, &[u8]),
) {
    let mut start = 0usize;
    while start < indices.len() {
        let Some(&first) = entries.get(indices[start] as usize) else {
            start += 1;
            continue;
        };
        let mut batch = entry_upload_rect(first);
        let mut end = start + 1;
        while end < indices.len() {
            let Some(&e) = entries.get(indices[end] as usize) else {
                break;
            };
            let next = entry_upload_rect(e);
            if !can_coalesce(batch, next) {
                break;
            }
            batch.2 = batch.2.max(next.2);
            batch.3 = batch.3.max(next.3);
            end += 1;
        }
        emit_batch(
            batch,
            slab,
            scratch,
            upload,
            indices[start..end].iter().filter_map(|&i| entries.get(i as usize).copied()),
        );
        start = end;
    }
}
