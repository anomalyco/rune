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

use super::{ATLAS_SIZE, Atlas, AtlasGlyph};

#[cfg(test)]
#[path = "sparse_tests.rs"]
mod tests;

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
pub(super) struct CpuSlot {
    x: u16,
    y: u16,
    w: u16,
    h: u16,
    bordered: bool,
}

/// One live CPU-written mask on a GPU-backed page: tightly packed raw pixels live in
/// `SparsePage::slab[off..off + w * h]` without the 1-texel gutter or bordered icon apron.
#[derive(Clone, Copy)]
pub(super) struct SparseEntry {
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
pub(super) struct SparsePage {
    entries: Vec<SparseEntry>,
    slab: Vec<u8>,
    pending: Vec<u32>,
    /// O(1) lookup from inner mask origin `(ix, iy)` to entry index in `entries`.
    index: crate::FxHashMap<(u16, u16), u32>,
    /// True when the page's full sparse contents must be uploaded on the next GPU pass (new or
    /// grown texture, `invalidate()`, `resend_page()`, or `resend_rows()`).
    pub(super) full_resend: bool,
    /// True while a full-width `dirty` band was widened by `Atlas` itself (`resend_page` /
    /// `widen_dirty_rows`) rather than by an external caller editing `dirty` directly.
    pub(super) resent_by_atlas: bool,
    /// True when an external caller populated `page.data` directly outside `Atlas`'s shelf APIs,
    /// so GPU upload keeps `page.data` intact instead of dropping it.
    pub(super) external_data: bool,
    /// Slot metadata recorded in [`AtlasBacking::Cpu`] so migrating to [`AtlasBacking::Gpu`]
    /// preserves every `put`, `put_bordered`, animated slot, and `write_cpu_fill` mask.
    cpu_slots: Vec<CpuSlot>,
}

impl SparsePage {
    #[inline]
    pub(super) fn heap_bytes(&self) -> usize {
        self.slab.capacity()
            .saturating_add(self.entries.capacity().saturating_mul(size_of::<SparseEntry>()))
            .saturating_add(self.pending.capacity().saturating_mul(size_of::<u32>()))
            .saturating_add(self.index.capacity().saturating_mul(size_of::<((u16, u16), u32)>()))
            .saturating_add(self.cpu_slots.capacity().saturating_mul(size_of::<CpuSlot>()))
    }

    /// CPU heap residency `(allocated, used, pinned, evictable)` matching [`Self::trim_unused`].
    pub(super) fn residency_bytes(&self) -> (u64, u64, u64, u64) {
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
            allocated.saturating_sub(self.cpu_slots.capacity().saturating_mul(size_of::<CpuSlot>()) as u64)
        } else {
            let mut ev = 0u64;
            if self.pending.is_empty() {
                ev = ev.saturating_add(self.pending.capacity().saturating_mul(size_of::<u32>()) as u64);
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
    pub(super) fn has_masks(&self) -> bool {
        !self.entries.is_empty()
    }

    #[inline]
    pub(super) fn has_pending_work(&self) -> bool {
        self.full_resend || !self.pending.is_empty()
    }

    pub(super) fn clear_and_free(&mut self) {
        self.entries = Vec::new();
        self.slab = Vec::new();
        self.pending = Vec::new();
        self.index = Default::default();
        self.cpu_slots = Vec::new();
        self.full_resend = false;
        self.resent_by_atlas = false;
        self.external_data = false;
    }

    pub(super) fn record_cpu_slot(&mut self, x: u32, y: u32, w: u32, h: u32, bordered: bool) {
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
    pub(super) fn migrate_from_cpu(&mut self, data: &[u8]) {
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
    pub(super) fn push(&mut self, x: u32, y: u32, w: u32, h: u32, bordered: bool, src: &[u8]) {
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
    pub(super) fn update_bordered(&mut self, x: u32, y: u32, px: u32, cov: &[u8]) {
        let len = (px as usize) * (px as usize);
        debug_assert!(cov.len() >= len);
        let key = ((x + 1) as u16, (y + 1) as u16);
        if let Some(&idx) = self.index.get(&key) {
            let e = &mut self.entries[idx as usize];
            if e.bordered && u32::from(e.x) == x && u32::from(e.y) == y && u32::from(e.w) == px && u32::from(e.h) == px {
                let off = e.off as usize;
                self.slab[off..off + len].copy_from_slice(&cov[..len]);
                if !e.pending {
                    e.pending = true;
                    self.pending.push(idx);
                }
                return;
            }
        }
        self.push(x, y, px, px, true, cov);
    }

    /// Drains pending or full-page uploads into `upload(x, y, w, h, bytes)`, releasing the
    /// transient pending index queue immediately. Returns `true` when a full-page resend ran.
    pub(super) fn drain_uploads(
        &mut self,
        force_full: bool,
        scratch: &mut Vec<u8>,
        mut upload: impl FnMut(u32, u32, u32, u32, &[u8]),
    ) -> bool {
        let full = force_full || self.full_resend;
        self.full_resend = false;
        let pending = std::mem::take(&mut self.pending);
        if full {
            for entry in &mut self.entries {
                entry.pending = false;
                pack_and_upload(*entry, &self.slab, scratch, &mut upload);
            }
            return true;
        }
        for idx in pending {
            let Some(entry) = self.entries.get_mut(idx as usize) else { continue };
            entry.pending = false;
            pack_and_upload(*entry, &self.slab, scratch, &mut upload);
        }
        false
    }

    pub(super) fn find_mask(&self, x: u32, y: u32, w: u32, h: u32) -> Option<&[u8]> {
        let &idx = self.index.get(&(u16::try_from(x).ok()?, u16::try_from(y).ok()?))?;
        let e = self.entries[idx as usize];
        (u32::from(e.w) == w && u32::from(e.h) == h).then(|| e.slice(&self.slab))
    }

    /// Blits every live sparse mask into flat `data` (skipping rows inside `skip_rows` so an
    /// external caller's pending rows are never overwritten), records their `cpu_slots`, clears
    /// sparse storage and `pending`, and returns the union row band of any masks that were
    /// still pending GPU upload.
    pub(super) fn merge_into_cpu_data(
        &mut self,
        data: &mut Vec<u8>,
        skip_rows: Option<(u32, u32)>,
    ) -> Option<(u32, u32)> {
        self.full_resend = false;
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

    pub(super) fn blit_into(&self, out: &mut [u8]) {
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

    pub(super) fn trim_unused(&mut self) {
        if self.entries.is_empty() {
            if self.entries.capacity() > 0 { self.entries = Vec::new(); }
            if self.slab.capacity() > 0 { self.slab = Vec::new(); }
            if self.pending.capacity() > 0 { self.pending = Vec::new(); }
            if self.index.capacity() > 0 { self.index = Default::default(); }
            return;
        }
        if self.pending.is_empty() && self.pending.capacity() > 0 {
            self.pending = Vec::new();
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
        if self.index.capacity() > idx_keep {
            self.index.shrink_to(idx_keep);
        }
    }
}

fn pack_and_upload(
    entry: SparseEntry,
    slab: &[u8],
    scratch: &mut Vec<u8>,
    upload: &mut impl FnMut(u32, u32, u32, u32, &[u8]),
) {
    let pad: u32 = if entry.bordered { 2 } else { 1 };
    let (x0, y0) = (u32::from(entry.x) - 1, u32::from(entry.y) - 1);
    let (w, h) = (u32::from(entry.w), u32::from(entry.h));
    let (rw, rh) = (w + pad * 2, h + pad * 2);
    let total = (rw as usize) * (rh as usize);
    scratch.clear();
    scratch.resize(total, 0);
    let src = entry.slice(slab);
    let (rw_u, w_u, pad_u) = (rw as usize, w as usize, pad as usize);
    for row in 0..h as usize {
        let dst = (row + pad_u) * rw_u + pad_u;
        scratch[dst..dst + w_u].copy_from_slice(&src[row * w_u..(row + 1) * w_u]);
    }
    upload(x0, y0, rw, rh, &scratch[..total]);
}

impl Atlas {
    /// Current CPU backing mode (`AtlasBacking::Cpu` or `AtlasBacking::Gpu`).
    #[doc(hidden)]
    #[inline]
    pub fn backing(&self) -> AtlasBacking {
        self.backing
    }

    /// Total CPU heap bytes currently retained in glyph atlas page shadows and sparse mask
    /// storage across all pages.
    #[doc(hidden)]
    pub fn cpu_bytes(&self) -> usize {
        let mut bytes = self.data.capacity().saturating_add(self.sparse.heap_bytes());
        for page in &self.pages {
            bytes = bytes
                .saturating_add(page.data.capacity())
                .saturating_add(page.sparse.heap_bytes());
        }
        bytes
    }

    /// Whether `page` holds any live CPU-uploaded masks in its sparse store.
    #[doc(hidden)]
    pub fn has_sparse_masks(&self, page: usize) -> bool {
        self.sparse(page).is_some_and(SparsePage::has_masks)
    }

    /// Whether `page` has pending GPU uploads (either CPU dirty rows or staged sparse masks).
    #[doc(hidden)]
    pub fn page_needs_upload(&self, page: usize) -> bool {
        if page == 0 {
            self.dirty.is_some() || self.sparse.has_pending_work()
        } else {
            self.pages.get(page - 1).is_some_and(|p| p.dirty.is_some() || p.sparse.has_pending_work())
        }
    }

    /// Ensures `page`'s flat CPU backing buffer covers at least `need_rows` rows (used by
    /// `cpu_boot::fill_masks` when filling GPU-reserved masks on CPU).
    #[doc(hidden)]
    pub fn ensure_page_rows(&mut self, page: usize, need_rows: u32) {
        let data = if page == 0 {
            &mut self.data
        } else if let Some(p) = self.pages.get_mut(page - 1) {
            &mut p.data
        } else {
            return;
        };
        super::trim::ensure_rows(data, need_rows);
        self.sync_gauge();
    }

    /// Writes a CPU-filled outline mask (`cpu_boot::fill_masks`) into `page` at `rect`
    /// (`[x, y, w, h]`), staging into compact sparse storage when GPU-backed or into `page.data`
    /// when CPU-backed.
    #[doc(hidden)]
    pub fn write_cpu_fill(&mut self, page: usize, rect: [u32; 4], mask: &[u8]) {
        let [x, y, w, h] = rect;
        if w == 0 || h == 0 {
            return;
        }
        let use_sparse = self.backing == AtlasBacking::Gpu
            && self.page_data(page).is_none_or(<[u8]>::is_empty);
        if use_sparse {
            let (sparse, dirty) = if page == 0 {
                (&mut self.sparse, &mut self.dirty)
            } else if let Some(p) = self.pages.get_mut(page - 1) {
                (&mut p.sparse, &mut p.dirty)
            } else {
                return;
            };
            sparse.push(x, y, w, h, false, mask);
            *dirty = union_rows(*dirty, Some((y - 1, y + h + 1)));
            self.sync_gauge();
            return;
        }
        self.ensure_page_rows(page, y + h + 1);
        let (data, sparse) = if page == 0 {
            (&mut self.data, &mut self.sparse)
        } else if let Some(p) = self.pages.get_mut(page - 1) {
            (&mut p.data, &mut p.sparse)
        } else {
            return;
        };
        let x0 = (x - 1) as usize;
        let x1 = (x + w + 1) as usize;
        let top = (y - 1) as usize * ATLAS_SIZE as usize;
        data[top + x0..top + x1].fill(0);
        for row in 0..h {
            let line = (y + row) as usize * ATLAS_SIZE as usize;
            data[line + x0] = 0;
            data[line + x as usize..line + (x + w) as usize]
                .copy_from_slice(&mask[(row * w) as usize..((row + 1) * w) as usize]);
            data[line + (x + w) as usize] = 0;
        }
        let bot = (y + h) as usize * ATLAS_SIZE as usize;
        data[bot + x0..bot + x1].fill(0);
        sparse.record_cpu_slot(x, y, w, h, false);
        self.sync_gauge();
        self.mark_dirty_rect(page, (x - 1, y - 1, x + w + 1, y + h + 1));
    }

    /// Switches between flat CPU page shadows ([`AtlasBacking::Cpu`]) and compact GPU-backed
    /// sparse storage ([`AtlasBacking::Gpu`]). Switching back to `Cpu` materializes any live
    /// sparse masks into `page.data` so the CPU painter can borrow them directly.
    #[doc(hidden)]
    pub fn set_backing(&mut self, backing: AtlasBacking) {
        match backing {
            AtlasBacking::Gpu => self.release_cpu_pages(),
            AtlasBacking::Cpu => {
                self.backing = AtlasBacking::Cpu;
                for page in 0..self.page_count() {
                    self.merge_sparse_into_cpu_page(page);
                }
                let outlines_reset = self.outlines.set_backing(crate::outline::OutlineBacking::Cpu);
                if outlines_reset || self.has_gpu_masks() {
                    self.forget_outline_masks();
                    if !outlines_reset {
                        self.outlines.bump_generation();
                    }
                }
                self.sync_gauge();
            }
        }
    }

    /// Blits any live sparse masks on `page` into `page.data` (preserving pending external dirty
    /// rows) and clears sparse storage so mixed external/CPU writes never lose resident masks or
    /// leave stale `pending` uploads behind.
    #[doc(hidden)]
    pub fn merge_sparse_into_cpu_page(&mut self, page: usize) {
        let (data, dirty, dirty_rect, sparse) = if page == 0 {
            (&mut self.data, &mut self.dirty, &mut self.dirty_rect, &mut self.sparse)
        } else if let Some(p) = self.pages.get_mut(page - 1) {
            (&mut p.data, &mut p.dirty, &mut p.dirty_rect, &mut p.sparse)
        } else {
            return;
        };
        if !sparse.has_masks() && !sparse.has_pending_work() {
            return;
        }
        let skip = (!data.is_empty()).then(|| clamp_rows(*dirty)).flatten();
        if let Some(pending_rows) = sparse.merge_into_cpu_data(data, skip) {
            *dirty = union_rows(*dirty, Some(pending_rows));
            *dirty_rect = None;
        }
        self.sync_gauge();
    }

    /// Migrates all non-external pages to [`AtlasBacking::Gpu`] and drops their flat `2048 × H`
    /// CPU backing buffers (`data`), retaining only tightly packed live CPU masks for recovery.
    #[doc(hidden)]
    pub fn release_cpu_pages(&mut self) {
        self.backing = AtlasBacking::Gpu;
        for page in 0..self.page_count() {
            self.release_cpu_page(page);
        }
        self.sync_gauge();
    }

    pub(super) fn release_cpu_page(&mut self, page: usize) {
        let (data, sparse) = if page == 0 {
            (&mut self.data, &mut self.sparse)
        } else if let Some(p) = self.pages.get_mut(page - 1) {
            (&mut p.data, &mut p.sparse)
        } else {
            return;
        };
        if sparse.external_data {
            return;
        }
        if !data.is_empty() {
            sparse.migrate_from_cpu(data);
            *data = Vec::new();
        }
    }

    /// Drains GPU uploads for `page` when its flat `page.data` is empty (GPU-backed mode).
    /// Calls `upload(x, y, w, h, bytes)` for each dirty or resent sparse mask, clears dirty
    /// state, advances `upload_gen`, and re-queues Windfoil GPU fills if a full-page resend ran.
    #[doc(hidden)]
    pub fn drain_sparse_uploads(
        &mut self,
        page: usize,
        force_full: bool,
        scratch: &mut Vec<u8>,
        mut upload: impl FnMut(u32, u32, u32, u32, &[u8]),
    ) {
        let (dirty, dirty_rect, shelf, sparse) = if page == 0 {
            (&mut self.dirty, &mut self.dirty_rect, &mut self.shelf, &mut self.sparse)
        } else if let Some(p) = self.pages.get_mut(page - 1) {
            (&mut p.dirty, &mut p.dirty_rect, &mut p.shelf, &mut p.sparse)
        } else {
            return;
        };
        let raw_dirty = dirty.take();
        let tracked = dirty_rect.take();
        sparse.resent_by_atlas = false;
        let clamped = clamp_rows(raw_dirty);
        if tracked.is_none() && !shelf.non_empty() {
            shelf.evicted = false;
        }
        let external_dirty = clamped.is_some() && !sparse.has_pending_work() && !force_full;
        if !force_full && !sparse.has_pending_work() && clamped.is_none() {
            return;
        }
        let resend = force_full || sparse.full_resend || external_dirty;
        let full_rows = union_rows(clamped, shelf.used_rows());
        let did_full = sparse.drain_uploads(resend, scratch, &mut upload);
        if did_full {
            if let Some(rows) = full_rows {
                self.rows_uploaded(page, rows);
            } else {
                self.bump_upload_gen();
            }
        } else {
            self.bump_upload_gen();
        }
        self.sync_gauge();
    }

    /// Copies tightly packed `w × h` coverage bytes for the mask at `(x, y)` on `page`, reading
    /// from `page.data` in CPU mode or from the sparse store in GPU mode.
    pub(super) fn copy_mask_bytes(&self, page: usize, x: u32, y: u32, w: u32, h: u32) -> Option<Vec<u8>> {
        if w == 0 || h == 0 {
            return Some(Vec::new());
        }
        if let Some(data) = self.page_data(page).filter(|d| !d.is_empty()) {
            let stride = ATLAS_SIZE as usize;
            let end_row = (y.checked_add(h)? as usize).checked_mul(stride)?;
            if x.checked_add(w)? > ATLAS_SIZE || end_row > data.len() {
                return None;
            }
            let mut out = Vec::with_capacity((w as usize) * (h as usize));
            for row in 0..h {
                let at = ((y + row) * ATLAS_SIZE + x) as usize;
                out.extend_from_slice(&data[at..at + w as usize]);
            }
            return Some(out);
        }
        self.sparse(page)?.find_mask(x, y, w, h).map(|s| s.to_vec())
    }

    /// Reconstructs a flat `rows × ATLAS_SIZE` alpha buffer for `page` from its sparse masks
    /// (or clones `page.data` if still present), for on-demand CPU painting (`cpu_boot::Scene`)
    /// and GPU readback verification without retaining a permanent page shadow on [`Atlas`].
    #[doc(hidden)]
    pub fn read_page_alpha(&self, page: usize) -> Vec<u8> {
        if let Some(data) = self.page_data(page).filter(|d| !d.is_empty()) {
            return data.to_vec();
        }
        let rows = self.page_rows(page);
        if rows == 0 {
            return Vec::new();
        }
        let Some(sparse) = self.sparse(page) else { return Vec::new() };
        let mut out = vec![0u8; rows as usize * ATLAS_SIZE as usize];
        sparse.blit_into(&mut out);
        out
    }

    pub(super) fn sparse(&self, page: usize) -> Option<&SparsePage> {
        if page == 0 {
            Some(&self.sparse)
        } else {
            self.pages.get(page - 1).map(|p| &p.sparse)
        }
    }

    pub(super) fn write_bordered_pixels_inner(&mut self, slot: AtlasGlyph, px: u32, cov: &[u8]) {
        let (page, ax, ay, side) = (usize::from(slot.page), u32::from(slot.x), u32::from(slot.y), px + 2);
        let gpu = self.backing == AtlasBacking::Gpu;
        let (data, dirty, dirty_rect, sparse) = if page == 0 {
            (&mut self.data, &mut self.dirty, &mut self.dirty_rect, &mut self.sparse)
        } else {
            let p = &mut self.pages[page - 1];
            (&mut p.data, &mut p.dirty, &mut p.dirty_rect, &mut p.sparse)
        };
        let (y0, y1) = (ay - 1, ay + side + 1);
        if gpu && !sparse.external_data && data.is_empty() {
            sparse.update_bordered(ax, ay, px, cov);
            *dirty = union_rows(*dirty, Some((y0, y1)));
            self.sync_gauge();
            return;
        }
        let x0 = (ax - 1) as usize;
        let x1 = (ax + side + 1) as usize;
        for gy in [ay - 1, ay, ay + px + 1, ay + side] {
            let row_start = gy as usize * ATLAS_SIZE as usize;
            data[row_start + x0..row_start + x1].fill(0);
        }
        for row in 0..px {
            let src = &cov[(row * px) as usize..((row + 1) * px) as usize];
            let line = (ay + 1 + row) as usize * ATLAS_SIZE as usize;
            data[line + x0] = 0;
            data[line + ax as usize] = 0;
            data[line + (ax + 1) as usize..line + (ax + 1 + px) as usize].copy_from_slice(src);
            data[line + (ax + 1 + px) as usize] = 0;
            data[line + (ax + side) as usize] = 0;
        }
        mark_dirty(dirty, dirty_rect, (x0 as u32, y0, x1 as u32, y1));
    }
}

/// Marks the rows `[y0, y1)` dirty, and unions the written rectangle into `rect` unless
/// `dirty` was already set without a matching rectangle (a resend or an external caller editing
/// `dirty` directly), in which case `rect` stays `None` so the upload remains full-width.
pub(super) fn mark_dirty(
    dirty: &mut Option<(u32, u32)>,
    rect: &mut Option<(u32, u32, u32, u32)>,
    (x0, y0, x1, y1): (u32, u32, u32, u32),
) {
    let prev = *dirty;
    let d = dirty.get_or_insert((y0, y1));
    *d = (d.0.min(y0), d.1.max(y1));
    *rect = match (prev, *rect) {
        (None, _) => Some((x0, y0, x1, y1)),
        (Some((py0, py1)), Some((a, b, c, d))) if (b, d) == (py0, py1) => {
            Some((a.min(x0), b.min(y0), c.max(x1), d.max(y1)))
        }
        (Some(_), _) => None,
    };
}

/// Clamps a dirty row band `[y0, y1)` to `0..=ATLAS_SIZE`, dropping empty or inverted bands.
pub(super) fn clamp_rows(rows: Option<(u32, u32)>) -> Option<(u32, u32)> {
    let (y0, y1) = rows?;
    let (y0, y1) = (y0.min(ATLAS_SIZE), y1.min(ATLAS_SIZE));
    (y1 > y0).then_some((y0, y1))
}

/// The rows either band covers, clamped to `0..=ATLAS_SIZE` with empty or inverted bands dropped.
pub(super) fn union_rows(a: Option<(u32, u32)>, b: Option<(u32, u32)>) -> Option<(u32, u32)> {
    match (clamp_rows(a), clamp_rows(b)) {
        (Some(a), Some(b)) => Some((a.0.min(b.0), a.1.max(b.1))),
        (a, b) => a.or(b),
    }
}