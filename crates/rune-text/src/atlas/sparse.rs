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
    fn slice<'a>(self, slab: &'a [u8]) -> &'a [u8] {
        let start = self.off as usize;
        &slab[start..start + self.len()]
    }

    #[inline]
    fn matches_inner(self, x: u32, y: u32, w: u32, h: u32) -> bool {
        let (ix, iy) = if self.bordered {
            (u32::from(self.x) + 1, u32::from(self.y) + 1)
        } else {
            (u32::from(self.x), u32::from(self.y))
        };
        ix == x && iy == y && u32::from(self.w) == w && u32::from(self.h) == h
    }
}

/// Per-page sparse mask store and transient GPU upload queue.
#[derive(Default)]
pub(super) struct SparsePage {
    entries: Vec<SparseEntry>,
    slab: Vec<u8>,
    pending: Vec<u32>,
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
            .saturating_add(self.cpu_slots.capacity().saturating_mul(size_of::<CpuSlot>()))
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
            if let Some(existing) = self.entries.iter().rposition(|e| {
                e.x == s.x && e.y == s.y && e.w == s.w && e.h == s.h && e.bordered == s.bordered
            }) {
                let off = self.entries[existing].off as usize;
                for row in 0..h {
                    let src = (iy + row) * stride + ix;
                    let dst = off + row * w;
                    self.slab[dst..dst + w].copy_from_slice(&data[src..src + w]);
                }
                continue;
            }
            let off = self.slab.len() as u32;
            for row in 0..h {
                let src = (iy + row) * stride + ix;
                self.slab.extend_from_slice(&data[src..src + w]);
            }
            self.entries.push(SparseEntry {
                x: s.x,
                y: s.y,
                w: s.w,
                h: s.h,
                bordered: s.bordered,
                pending: false,
                off,
            });
        }
    }

    /// Appends a new mask and stages it for the next GPU upload.
    pub(super) fn push(&mut self, x: u32, y: u32, w: u32, h: u32, bordered: bool, src: &[u8]) {
        let len = (w as usize) * (h as usize);
        debug_assert!(src.len() >= len);
        let off = self.slab.len() as u32;
        self.slab.extend_from_slice(&src[..len]);
        let idx = self.entries.len() as u32;
        self.entries.push(SparseEntry {
            x: x as u16,
            y: y as u16,
            w: w as u16,
            h: h as u16,
            bordered,
            pending: true,
            off,
        });
        self.pending.push(idx);
    }

    /// Overwrites an existing bordered icon slot in place without allocating, staging it once
    /// per upload batch.
    pub(super) fn update_bordered(&mut self, x: u32, y: u32, px: u32, cov: &[u8]) {
        let len = (px as usize) * (px as usize);
        debug_assert!(cov.len() >= len);
        if let Some(idx) = self.entries.iter().rposition(|e| {
            e.bordered && u32::from(e.x) == x && u32::from(e.y) == y && u32::from(e.w) == px && u32::from(e.h) == px
        }) {
            let off = self.entries[idx].off as usize;
            self.slab[off..off + len].copy_from_slice(&cov[..len]);
            if !self.entries[idx].pending {
                self.entries[idx].pending = true;
                self.pending.push(idx as u32);
            }
        } else {
            self.push(x, y, px, px, true, cov);
        }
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
        self.entries
            .iter()
            .rev()
            .find(|e| e.matches_inner(x, y, w, h))
            .map(|e| e.slice(&self.slab))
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
        self.mark_dirty_rect(page, (x - 1, y - 1, x + w + 1, y + h + 1));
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
        let (page, ax, ay, side) = (slot.page as usize, slot.x, slot.y, px + 2);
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