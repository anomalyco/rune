//! Per-page glyph atlas generation tracking for `PaintKeep`.
//!
//! Keeps `PaintKeep` enabled across single-page atlas evictions and overflow-page additions,
//! invalidating only the subtrees whose recorded `prev_pages` sample an evicted page (both
//! across frame boundaries in `keep_begin` and mid-frame in `keep_open`).

#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use super::*;
use crate::text::MAX_OVERFLOW_PAGES;

#[derive(Default)]
#[doc(hidden)] pub struct PageTrack {
    cur_gens: [u64; MAX_OVERFLOW_PAGES],
    prev_gens: [u64; MAX_OVERFLOW_PAGES],
    seen_resets: u64,
    evicted_mask: u32,
}

impl PageTrack {
    #[inline]
    pub(super) fn prev_gens(&self) -> [u64; MAX_OVERFLOW_PAGES] {
        self.prev_gens
    }

    #[inline]
    pub(super) fn swap_prev_gens(&mut self, other: &mut [u64; MAX_OVERFLOW_PAGES]) {
        std::mem::swap(&mut self.prev_gens, other);
    }

    /// Captures the outgoing frame's page generations into `prev_gens` ahead of
    /// `TextSystem::begin_frame_with_pins`. When no eviction occurred after the last `keep_open`,
    /// also stamps any newly created overflow pages whose `cur_gens` slot was still `0`.
    #[doc(hidden)] pub fn swap(&mut self, atlas: &crate::text::Atlas) {
        if atlas.resets() == self.seen_resets {
            let cur = atlas.page_gens();
            for (slot, gen_id) in self.cur_gens.iter_mut().zip(cur) {
                if *slot == 0 {
                    *slot = gen_id;
                }
            }
        }
        self.prev_gens = self.cur_gens;
        self.evicted_mask = 0;
    }

    #[doc(hidden)] pub fn reset_retry(&mut self, atlas: &crate::text::Atlas) {
        self.cur_gens = atlas.page_gens();
        self.seen_resets = atlas.resets();
        self.evicted_mask = 0;
    }

    /// Snapshots current page generations at `keep_begin` and returns the bitmask of pages whose
    /// generation diverged from `prev_gens`.
    #[doc(hidden)] pub fn begin(&mut self, atlas: &crate::text::Atlas) -> u32 {
        let cur = atlas.page_gens();
        self.cur_gens = cur;
        self.seen_resets = atlas.resets();
        let mut evicted = 0u32;
        for (p, (&prev, &now)) in self.prev_gens.iter().zip(&cur).enumerate() {
            if prev != now {
                evicted |= 1u32 << p;
            }
        }
        self.evicted_mask = evicted;
        evicted
    }

    #[inline]
    #[doc(hidden)] pub fn has_mid_frame_reset(&self, atlas: &crate::text::Atlas) -> bool {
        atlas.resets() != self.seen_resets
    }

    #[cold]
    #[inline(never)]
    #[doc(hidden)] pub fn sync_recording(&mut self, atlas: &crate::text::Atlas) {
        self.seen_resets = atlas.resets();
        self.cur_gens = atlas.page_gens();
    }

    /// Cold path called from `keep_open` only when a mid-frame page eviction advanced
    /// `atlas.resets()`: clears `SCAN_CLEAN` solely on nodes whose recorded `prev_pages` sample a
    /// newly evicted page, leaving surviving-page and non-text subtrees clean.
    #[cold]
    #[inline(never)]
    #[doc(hidden)] pub fn sync_mid_frame(
        &mut self,
        atlas: &crate::text::Atlas,
        prev: &[PaintRec],
        prev_extras: &[[u32; 2]],
        prev_pages: &[(u16, u32)],
        old: &[u32],
        scan_flags: &mut [u8],
    ) {
        self.seen_resets = atlas.resets();
        let cur = atlas.page_gens();
        self.cur_gens = cur;
        let mut newly_evicted = 0u32;
        for (p, (&prev_gen, &now_gen)) in self.prev_gens.iter().zip(&cur).enumerate() {
            let bit = 1u32 << p;
            if prev_gen != now_gen && (self.evicted_mask & bit) == 0 {
                newly_evicted |= bit;
            }
        }
        if newly_evicted == 0 {
            return;
        }
        self.evicted_mask |= newly_evicted;
        for (j, flag) in scan_flags.iter_mut().enumerate() {
            if (*flag & SCAN_CLEAN) == 0 {
                continue;
            }
            let o = old[j];
            if o != NONE && rec_touches_mask(&prev[o as usize], prev_extras, prev_pages, newly_evicted) {
                *flag &= !SCAN_CLEAN;
            }
        }
    }
}

/// Returns `true` if `rec`'s recorded `prev_pages` range references any page in `evicted_mask`.
#[inline]
#[doc(hidden)] pub fn rec_touches_mask(
    rec: &PaintRec,
    extras: &[[u32; 2]],
    pages: &[(u16, u32)],
    evicted_mask: u32,
) -> bool {
    if evicted_mask == 0 || (rec.range_mask & RANGE_PAGES) == 0 {
        return false;
    }
    let r = rec.pages(extras);
    pages[r[0] as usize..r[1] as usize]
        .iter()
        .any(|&(page, _)| {
            let idx = usize::from(page);
            idx >= MAX_OVERFLOW_PAGES || (evicted_mask & (1u32 << idx)) != 0
        })
}

impl PaintKeepPagesCoreExt for RuntimeCore {
    /// Resets current-frame `PaintKeep` recording buffers before a same-frame fallback retry
    /// without swapping away the previous frame's kept buffers. Preserves `PaintKeep` for clean
    /// subtrees outside the retried retained layer(s) whenever Pass 1 was already `k.on`.
    #[cold]
    #[inline(never)]
    fn keep_reset_retry(&mut self) {
        let n = self.tree.nodes.len();
        let k = self.paint.keep.or_insert();
        let preserve_keep = k.on
            && k.recording
            && !k.off_once
            && k.scan_flags.len() == n
            && k.own_at.len() == n
            && k.end.len() == n
            && k.old.len() == n;
        k.page_track.reset_retry(&self.text.atlas);
        k.has_outlines = false;
        k.cycles.begin(self.commit.commits);
        k.recs.clear();
        k.recs.resize(n, PaintRec::default());
        k.shift.clear();
        k.shift.resize(n, shift::ShiftRec::default());
        k.shift_origins.clear();
        k.rec_extras.clear();
        k.pages.clear();
        k.images.clear();
        k.dot_cycles.clear();
        k.open.clear();
        k.open_starts.clear();
        k.has_lifted = false;
        k.in_lifted = false;
        k.retained.clear_cur();
        k.clip_remap.fill(0);
        k.cold_remap.fill(0);
        k.shifted_cold_remap.fill(shift::ShiftedColdEntry::default());
        k.mod_remap.fill(0);
        k.origin_remap.fill(0);
        k.sticky_remap.fill(0);
        k.cur_nodes_gen = None;
        k.cur_bank_stamps.clear();
        k.bank.on_retry();
        if !preserve_keep {
            k.cur_max_id = 0;
        } else if !k.cur_scene_stamps.is_empty() {
            k.cur_scene_stamps.fill(buffers::SceneStamp::NONE);
        }
        k.hi = 0;
        k.kept = 0;
        k.unshifted_kept = 0;
        k.clear_clean_inst_spans();
        k.reset_pass_telemetry();
        k.record_retained_retry();
        k.base_cache = None;
        k.in_retry = preserve_keep;
        if !preserve_keep {
            k.off_once = true;
        }
    }

    /// Re-validates Pass 1's `scan_flags` on a same-frame retained fallback retry pass: invalidates
    /// any pages evicted during Pass 1, clears `SCAN_CLEAN` strictly on the retried retained layer
    /// subtree(s), and propagates only those retry-specific invalidations upward so unrelated
    /// folded-layer owners (whose `!prev[o].keep()` descendants already had `SCAN_CLEAN` stripped
    /// in `propagate_scan_flags`) stay reusable. Also clears `SCAN_LAYOUT_CAND`, reusing it as a
    /// zero-allocation scratch bit while propagating.
    #[cold]
    #[inline(never)]
    fn keep_finish_retry_begin(&mut self, evicted_pages: u32) {
        const RETRY_DIRTY: u8 = SCAN_LAYOUT_CAND;
        let n = self.tree.nodes.len();
        let (present, keep) = (&self.paint.present, self.paint.keep.or_insert());
        layout_shift::clear_layout_cand(&mut keep.scan_flags);
        let mut any_dirty = false;
        if evicted_pages != 0 {
            for i in 0..n {
                if (keep.scan_flags[i] & SCAN_CLEAN) == 0 {
                    continue;
                }
                let o = keep.old[i];
                if o != NONE
                    && rec_touches_mask(
                        &keep.prev[o as usize],
                        &keep.prev_rec_extras,
                        &keep.prev_pages,
                        evicted_pages,
                    )
                {
                    keep.scan_flags[i] = (keep.scan_flags[i] & !SCAN_CLEAN) | RETRY_DIRTY;
                    any_dirty = true;
                }
            }
        }
        if let Some(bridge) = present.as_deref()
            && !bridge.fallback_fresh_ids.is_empty()
        {
            for i in 0..n {
                let is_retried = self.tree.node(i)
                    .cold
                    .get()
                    .and_then(|c| c.retained_layer.as_deref())
                    .is_some_and(|spec| {
                        bridge.fallback_fresh_ids.iter().any(|&(fid, _)| fid == spec.id)
                    });
                if is_retried {
                    if self.tree.topo_is_synced() {
                        let root_present = self.tree.is_present(i);
                        let mut cur = self.tree.walk_preorder_skip(i);
                        while let Some(j) = cur.next() {
                            if root_present && self.tree.is_exiting(j) {
                                cur.skip_subtree(j);
                                continue;
                            }
                            keep.scan_flags[j] &= !SCAN_CLEAN;
                        }
                    } else {
                        let end = (keep.end[i] as usize).min(n).max(i + 1);
                        for f in &mut keep.scan_flags[i..end] {
                            *f &= !SCAN_CLEAN;
                        }
                    }
                    keep.scan_flags[i] |= RETRY_DIRTY;
                    any_dirty = true;
                }
            }
        }
        if any_dirty {
            let mut rev = crate::runtime::paint::helpers::RevAllSlots::new(&self.tree);
            while let Some(i) = rev.next(&self.tree) {
                if (keep.scan_flags[i] & RETRY_DIRTY) != 0 {
                    keep.scan_flags[i] &= !RETRY_DIRTY;
                    if let Some(p) = self.tree.node(i).parent() {
                        keep.scan_flags[p] = (keep.scan_flags[p] & !SCAN_CLEAN) | RETRY_DIRTY;
                    }
                }
            }
        }
        debug_assert!(keep.scan_flags.iter().all(|&f| (f & RETRY_DIRTY) == 0));
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintKeepPagesCoreExt {
    fn keep_reset_retry(&mut self);
    fn keep_finish_retry_begin(&mut self, evicted_pages: u32);
}
