use super::{ATLAS_SIZE, Atlas, AtlasBacking, SparsePage};
use crate::atlas::{AtlasGlyph, trim};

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

    /// Process-wide non-zero epoch of glyph atlas `page` (bumped on eviction or clear; `0` if
    /// `page` does not exist), so the renderer can verify an old GPU texture still holds the
    /// same page's previously uploaded rows before copying them GPU-to-GPU on growth.
    #[doc(hidden)]
    #[inline]
    pub fn page_epoch(&self, page: usize) -> u64 {
        u16::try_from(page).map_or(0, |p| self.page_gen(p))
    }

    /// Whether `page` is already marked for a full sparse resend (e.g. after `invalidate()`).
    #[doc(hidden)]
    #[inline]
    pub fn page_needs_full_resend(&self, page: usize) -> bool {
        self.sparse(page).is_some_and(|s| s.full_resend || s.resent_by_atlas)
    }

    /// Monotonic per-page content revision incremented on every glyph/icon mask write or GPU fill
    /// reservation on `page` (`0` when empty or absent).
    #[doc(hidden)]
    #[inline]
    pub fn page_content_rev(&self, page: usize) -> u64 {
        if page == 0 {
            self.page0_rev
        } else {
            self.pages.get(page - 1).map_or(0, |p| p.content_rev)
        }
    }

    /// Latest `page_content_rev(page)` whose pending uploads and GPU fills were all drained.
    #[doc(hidden)]
    #[inline]
    pub fn page_drained_rev(&self, page: usize) -> u64 {
        if page == 0 {
            self.page0_drained_rev
        } else {
            self.pages.get(page - 1).map_or(0, |p| p.drained_rev)
        }
    }

    /// Whether `page` currently has queued GPU fills waiting for `take_fills`.
    #[doc(hidden)]
    #[inline]
    pub fn page_has_pending_fills(&self, page: usize) -> bool {
        self.fills.get(page).is_some_and(|q| !q.is_empty())
    }

    #[inline]
    pub fn bump_page_rev(&mut self, page: usize) {
        if page == 0 {
            self.page0_rev = self.page0_rev.wrapping_add(1).max(1);
        } else if let Some(p) = self.pages.get_mut(page - 1) {
            p.content_rev = p.content_rev.wrapping_add(1).max(1);
        }
    }

    #[inline]
    pub fn maybe_mark_page_drained(&mut self, page: usize) {
        if !self.page_needs_upload(page) && !self.page_has_pending_fills(page) {
            if page == 0 {
                self.page0_drained_rev = self.page0_rev;
            } else if let Some(p) = self.pages.get_mut(page - 1) {
                p.drained_rev = p.content_rev;
            }
        }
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
        trim::ensure_rows(data, need_rows);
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
            self.bump_page_rev(page);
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
        self.bump_page_rev(page);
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

    pub fn release_cpu_page(&mut self, page: usize) {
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
    ///
    /// Returns `true` when the drain was not strictly append-only (full-page resend, external dirty
    /// rows, or an in-place slot overwrite such as `write_bordered`).
    #[doc(hidden)]
    pub fn drain_sparse_uploads(
        &mut self,
        page: usize,
        force_full: bool,
        scratch: &mut Vec<u8>,
        mut upload: impl FnMut(u32, u32, u32, u32, &[u8]),
    ) -> bool {
        let (dirty, dirty_rect, shelf, sparse) = if page == 0 {
            (&mut self.dirty, &mut self.dirty_rect, &mut self.shelf, &mut self.sparse)
        } else if let Some(p) = self.pages.get_mut(page - 1) {
            (&mut p.dirty, &mut p.dirty_rect, &mut p.shelf, &mut p.sparse)
        } else {
            return false;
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
            return false;
        }
        let resend = force_full || sparse.full_resend || external_dirty;
        let full_rows = union_rows(clamped, shelf.used_rows());
        let (did_full, sparse_overwrote) = sparse.drain_uploads(resend, scratch, &mut upload);
        if did_full {
            if let Some(rows) = full_rows {
                self.rows_uploaded(page, rows);
            } else {
                self.bump_upload_gen();
            }
        } else {
            self.bump_upload_gen();
        }
        self.maybe_mark_page_drained(page);
        self.sync_gauge();
        did_full || sparse_overwrote || external_dirty
    }

    /// Copies tightly packed `w × h` coverage bytes for the mask at `(x, y)` on `page`, reading
    /// from `page.data` in CPU mode or from the sparse store in GPU mode.
    pub fn copy_mask_bytes(&self, page: usize, x: u32, y: u32, w: u32, h: u32) -> Option<Vec<u8>> {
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

    pub fn sparse(&self, page: usize) -> Option<&SparsePage> {
        if page == 0 {
            Some(&self.sparse)
        } else {
            self.pages.get(page - 1).map(|p| &p.sparse)
        }
    }

    pub fn write_bordered_pixels_inner(&mut self, slot: AtlasGlyph, px: u32, cov: &[u8]) {
        let (Some(side), Some(need)) = (px.checked_add(2), (px as usize).checked_mul(px as usize)) else {
            return;
        };
        if cov.len() < need {
            return;
        }
        let (page, ax, ay) = (usize::from(slot.page), u32::from(slot.x), u32::from(slot.y));
        let (Some(x0_u32), Some(y0)) = (ax.checked_sub(1), ay.checked_sub(1)) else {
            return;
        };
        let (Some(x1_u32), Some(y1)) = (
            ax.checked_add(side).and_then(|v| v.checked_add(1)),
            ay.checked_add(side).and_then(|v| v.checked_add(1)),
        ) else {
            return;
        };
        if x1_u32 > ATLAS_SIZE || y1 > ATLAS_SIZE {
            return;
        }
        let gpu = self.backing == AtlasBacking::Gpu;
        let (data, dirty, dirty_rect, sparse) = if page == 0 {
            (&mut self.data, &mut self.dirty, &mut self.dirty_rect, &mut self.sparse)
        } else {
            let Some(p) = self.pages.get_mut(page - 1) else {
                return;
            };
            (&mut p.data, &mut p.dirty, &mut p.dirty_rect, &mut p.sparse)
        };
        if gpu && !sparse.external_data && data.is_empty() {
            sparse.update_bordered(ax, ay, px, &cov[..need]);
            *dirty = union_rows(*dirty, Some((y0, y1)));
            self.bump_page_rev(page);
            self.sync_gauge();
            return;
        }
        let Some(need_bytes) = (y1 as usize).checked_mul(ATLAS_SIZE as usize) else {
            return;
        };
        if data.len() < need_bytes {
            return;
        }
        let (x0, x1) = (x0_u32 as usize, x1_u32 as usize);
        for gy in [y0, ay, ay + px + 1, ay + side] {
            let row_start = gy as usize * ATLAS_SIZE as usize;
            data[row_start + x0..row_start + x1].fill(0);
        }
        let px_usize = px as usize;
        for row in 0..px {
            let r = row as usize;
            let src = &cov[r * px_usize..(r + 1) * px_usize];
            let line = (ay + 1 + row) as usize * ATLAS_SIZE as usize;
            data[line + x0] = 0;
            data[line + ax as usize] = 0;
            data[line + (ax + 1) as usize..line + (ax + 1 + px) as usize].copy_from_slice(src);
            data[line + (ax + 1 + px) as usize] = 0;
            data[line + (ax + side) as usize] = 0;
        }
        mark_dirty(dirty, dirty_rect, (x0 as u32, y0, x1 as u32, y1));
        self.bump_page_rev(page);
    }
}

/// Marks the rows `[y0, y1)` dirty, and unions the written rectangle into `rect` unless
/// `dirty` was already set without a matching rectangle (a resend or an external caller editing
/// `dirty` directly), in which case `rect` stays `None` so the upload remains full-width.
pub fn mark_dirty(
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
pub fn clamp_rows(rows: Option<(u32, u32)>) -> Option<(u32, u32)> {
    let (y0, y1) = rows?;
    let (y0, y1) = (y0.min(ATLAS_SIZE), y1.min(ATLAS_SIZE));
    (y1 > y0).then_some((y0, y1))
}

/// The rows either band covers, clamped to `0..=ATLAS_SIZE` with empty or inverted bands dropped.
pub fn union_rows(a: Option<(u32, u32)>, b: Option<(u32, u32)>) -> Option<(u32, u32)> {
    match (clamp_rows(a), clamp_rows(b)) {
        (Some(a), Some(b)) => Some((a.0.min(b.0), a.1.max(b.1))),
        (a, b) => a.or(b),
    }
}
