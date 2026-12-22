//! Track when unpinned outline records can be released without evicting their GPU masks.

use std::collections::hash_map::Entry;

use rune_core::machine::Effects;

use super::{
    OutlineEpochEffect, OutlineEpochEvent, OutlineEpochState, QUIET_TRIMS_BEFORE_RELEASE, Residency,
};
use crate::atlas::shelf::Shelf;
use crate::atlas::{AtlasPage, MAX_OVERFLOW_PAGES};
use crate::{Atlas, AtlasBacking, AtlasGlyph, FxHashSet, GlyphKey};

pub(super) fn push_fill(fills: &mut Vec<Vec<GlyphKey>>, page: usize, key: GlyphKey) {
    if fills.len() <= page {
        fills.resize_with(page + 1, Vec::new);
    }
    fills[page].push(key);
}

pub(super) fn forget_on_shelf(
    shelf: &mut Shelf,
    pages: &mut [AtlasPage],
    page: usize,
    glyph: AtlasGlyph,
) {
    if page == 0 {
        shelf.forget(glyph);
    } else if let Some(p) = pages.get_mut(page - 1) {
        p.shelf.forget(glyph);
    }
}

impl OutlineEpochState {
    #[doc(hidden)] pub fn step(&mut self, event: OutlineEpochEvent) -> Effects<OutlineEpochEffect> {
        use OutlineEpochEvent as E;
        match (*self, event) {
            (_, E::Cleared) => {
                *self = Self::Empty;
                Effects::none()
            }
            (Self::Pinned, E::FillQueued | E::FillsDrained { .. }) => Effects::none(),
            (_, E::FillQueued) => {
                *self = Self::Filling;
                Effects::none()
            }
            (_, E::FillsDrained { has_records }) => {
                *self = if has_records { Self::Settled { idle_trims: 0 } } else { Self::Empty };
                Effects::none()
            }
            (_, E::BeginFrame { pinned: true, .. }) => {
                *self = Self::Pinned;
                Effects::none()
            }
            (_, E::BeginFrame { pinned: false, has_pending: true, .. }) => {
                *self = Self::Filling;
                Effects::none()
            }
            (_, E::BeginFrame { pinned: false, has_pending: false, has_records: false }) => {
                *self = Self::Empty;
                Effects::none()
            }
            (Self::Settled { .. }, E::BeginFrame { pinned: false, has_pending: false, has_records: true }) => {
                Effects::none()
            }
            (Self::Empty | Self::Filling | Self::Pinned, E::BeginFrame { pinned: false, has_pending: false, has_records: true }) => {
                *self = Self::Settled { idle_trims: 0 };
                Effects::none()
            }
            (Self::Settled { idle_trims }, E::TrimUnused { can_release: true }) => {
                let next = idle_trims.saturating_add(1);
                if next >= QUIET_TRIMS_BEFORE_RELEASE {
                    *self = Self::Empty;
                    Effects::one(OutlineEpochEffect::PromoteAndRelease)
                } else {
                    *self = Self::Settled { idle_trims: next };
                    Effects::none()
                }
            }
            (Self::Settled { .. }, E::Rest { can_release: true }) => {
                *self = Self::Empty;
                Effects::one(OutlineEpochEffect::PromoteAndRelease)
            }
            (Self::Empty | Self::Filling | Self::Pinned | Self::Settled { .. }, E::TrimUnused { .. } | E::Rest { .. }) => {
                Effects::none()
            }
        }
    }
}

impl Atlas {
    fn can_promote_gpu_outlines(&self) -> bool {
        !cfg!(target_arch = "wasm32")
            && self.backing == AtlasBacking::Gpu
            && self.outlines.backing() == crate::outline::OutlineBacking::Gpu
            && !self.has_pending_fills()
            && !self.outlines.has_dirty_texels()
            && self.outlines.diagram_texels_used() == 0
    }

    fn can_release_settled_outlines(&self) -> bool {
        self.can_promote_gpu_outlines()
            && self.outlines.rows() > crate::outline::OutlineStore::MIN_ROWS
    }

    /// Legacy test/caller wrapper pinning both pages and outlines when `pinned_mask != 0`.
    #[cfg_attr(not(test), allow(dead_code))]
    #[doc(hidden)] pub fn begin_frame(&mut self, pinned_mask: u32) {
        self.begin_frame_with_pins(pinned_mask, pinned_mask != 0);
    }

    /// Resets `OutlineStore` on hard overflow (`self.full`), promotes settled GPU-backed fills
    /// without eviction when `OutlineStore` exceeds `ACTIVE_SOFT_ROWS` on an unpinned frame, and
    /// steps `outline_epoch`.
    #[doc(hidden)] pub fn begin_outline_frame(&mut self, pin_outlines: bool) {
        if self.outlines.begin_frame(pin_outlines) {
            self.forget_outline_records();
        } else if !pin_outlines
            && self.outlines.exceeds_active_soft_rows()
            && self.can_promote_gpu_outlines()
            && self.promote_settled_outlines()
        {
            self.step_outline_epoch(OutlineEpochEvent::Cleared);
        }
        self.step_outline_epoch(OutlineEpochEvent::BeginFrame {
            pinned: pin_outlines,
            has_pending: self.has_pending_fills(),
            has_records: self.outlines.has_records(),
        });
    }

    #[doc(hidden)] pub fn step_outline_epoch(&mut self, event: OutlineEpochEvent) {
        for effect in self.outline_epoch.step(event) {
            match effect {
                OutlineEpochEffect::PromoteAndRelease => {
                    if !self.promote_settled_outlines() {
                        self.outline_epoch = OutlineEpochState::Filling;
                    }
                }
            }
        }
    }

    /// Advances the outline epoch machine on periodic active `trim_unused`.
    #[doc(hidden)] pub fn trim_settled_outlines(&mut self) {
        let can_release = self.can_release_settled_outlines();
        self.step_outline_epoch(OutlineEpochEvent::TrimUnused { can_release });
    }

    /// Ensures `OutlineStore` uses [`crate::outline::OutlineBacking::Cpu`] (for software GPU
    /// adapters such as WARP that fill Windfoil masks on CPU). When switching `Gpu -> Cpu` had to
    /// clear already-dropped CPU texels, forgets stale GPU-only outline masks so glyphs re-extract
    /// cleanly on the next frame and returns `true`.
    #[doc(hidden)]
    pub fn ensure_cpu_outlines(&mut self) -> bool {
        if self.outlines.backing() == crate::outline::OutlineBacking::Cpu {
            return false;
        }
        if self.outlines.set_backing(crate::outline::OutlineBacking::Cpu) {
            self.forget_outline_masks();
            true
        } else {
            false
        }
    }

    /// Immediately promotes settled GPU-resident masks and releases `OutlineStore` on idle
    /// `rest()` when eligible.
    #[doc(hidden)] pub fn rest_outlines(&mut self) {
        let can_release = self.can_release_settled_outlines();
        self.step_outline_epoch(OutlineEpochEvent::Rest { can_release });
    }

    #[inline]
    pub(crate) fn dec_gpu_mask(&mut self, page: usize) {
        if page < MAX_OVERFLOW_PAGES {
            self.gpu_mask_counts[page] = self.gpu_mask_counts[page].saturating_sub(1);
        }
    }

    #[inline]
    pub(crate) fn clear_page_gpu_keys(&mut self, page: usize) {
        if let Some(keys) = self.gpu_keys.get_mut(page) {
            keys.clear();
        }
    }

    #[inline]
    pub(crate) fn untrack_gpu_residency(&mut self, prev: Residency) {
        match prev {
            Residency::Pending(g, _) => {
                self.pending_fill_total = self.pending_fill_total.saturating_sub(1);
                self.dec_gpu_only(usize::from(g.page));
            }
            Residency::Filled(g, _) => {
                self.dec_gpu_only(usize::from(g.page));
            }
            Residency::GpuMask(g) => {
                let page = usize::from(g.page);
                self.dec_gpu_mask(page);
                self.dec_gpu_only(page);
            }
            Residency::Blank | Residency::Uploaded(_) => {}
        }
    }

    pub(crate) fn push_gpu_key(&mut self, page: usize, key: GlyphKey) {
        if self.gpu_keys.len() <= page {
            self.gpu_keys.resize_with(page + 1, Vec::new);
        }
        let keys = &mut self.gpu_keys[page];
        if keys.last() == Some(&key) {
            return;
        }
        if page < MAX_OVERFLOW_PAGES {
            let limit = (self.gpu_only_counts[page] as usize)
                .saturating_mul(2)
                .saturating_add(16);
            if keys.len() > limit {
                let map = &self.map;
                keys.retain(|k| {
                    map.get(k).is_some_and(|r| {
                        r.outline_filled()
                            && r.mask().is_some_and(|g| usize::from(g.page) == page)
                    })
                });
                if keys.len() > limit {
                    let mut seen = FxHashSet::default();
                    keys.retain(|k| seen.insert(*k));
                }
            }
        }
        if keys.last() != Some(&key) {
            keys.push(key);
        }
    }

    pub(super) fn refill_gpu_masks_inner(&mut self) {
        if !self.outline_fills {
            return;
        }
        let mut evicted_mask = 0u32;
        let mut any_evicted = false;
        let mut requeued = false;
        let (map, shelf, pages, fills, gpu_keys, gpu_only_counts, gpu_mask_counts, pending_total) = (
            &mut self.map,
            &mut self.shelf,
            &mut self.pages,
            &mut self.fills,
            &mut self.gpu_keys,
            &mut self.gpu_only_counts,
            &mut self.gpu_mask_counts,
            &mut self.pending_fill_total,
        );
        for (page, keys) in gpu_keys.iter_mut().enumerate() {
            if keys.is_empty() {
                continue;
            }
            if page < MAX_OVERFLOW_PAGES && gpu_only_counts[page] == 0 {
                keys.clear();
                continue;
            }
            let mut evicted_count = 0u32;
            let mut any_on_page = false;
            keys.retain(|key| {
                let Entry::Occupied(mut occ) = map.entry(*key) else {
                    return false;
                };
                match *occ.get() {
                    Residency::Filled(g, fill) if usize::from(g.page) == page => {
                        *occ.get_mut() = Residency::Pending(g, fill);
                        push_fill(fills, page, *key);
                        *pending_total = pending_total.saturating_add(1);
                        requeued = true;
                        any_on_page = true;
                        true
                    }
                    Residency::GpuMask(g) if usize::from(g.page) == page => {
                        occ.remove();
                        forget_on_shelf(shelf, pages, page, g);
                        evicted_count = evicted_count.saturating_add(1);
                        any_evicted = true;
                        if page < MAX_OVERFLOW_PAGES {
                            evicted_mask |= 1u32 << page;
                        }
                        false
                    }
                    Residency::Pending(g, _) if usize::from(g.page) == page => {
                        any_on_page = true;
                        true
                    }
                    Residency::Blank
                    | Residency::Uploaded(_)
                    | Residency::Pending(..)
                    | Residency::Filled(..)
                    | Residency::GpuMask(_) => false,
                }
            });
            if page < MAX_OVERFLOW_PAGES {
                if evicted_count > 0 {
                    gpu_only_counts[page] = gpu_only_counts[page].saturating_sub(evicted_count);
                    gpu_mask_counts[page] = gpu_mask_counts[page].saturating_sub(evicted_count);
                }
                if !any_on_page {
                    gpu_only_counts[page] = 0;
                    gpu_mask_counts[page] = 0;
                }
            }
        }
        self.set_outline_fills(self.gpu_only_counts.iter().any(|&c| c > 0));
        if any_evicted {
            self.note_evicted_slots_on_pages(evicted_mask);
            self.clock += 1;
        }
        if requeued {
            self.step_outline_epoch(OutlineEpochEvent::FillQueued);
        }
    }

    pub(crate) fn promote_settled_outlines(&mut self) -> bool {
        if self.has_pending_fills() || self.pending_fill_total > 0 {
            return false;
        }
        let mut any_gpu_only = false;
        let (map, gpu_keys, gpu_only_counts, gpu_mask_counts) = (
            &mut self.map,
            &mut self.gpu_keys,
            &mut self.gpu_only_counts,
            &mut self.gpu_mask_counts,
        );
        for (page, keys) in gpu_keys.iter_mut().enumerate() {
            if keys.is_empty() {
                continue;
            }
            if page < MAX_OVERFLOW_PAGES && gpu_only_counts[page] == 0 {
                keys.clear();
                continue;
            }
            let mut promoted = 0u32;
            let mut any_on_page = false;
            keys.retain(|key| {
                let Some(entry) = map.get_mut(key) else {
                    return false;
                };
                match *entry {
                    Residency::Filled(g, _) if usize::from(g.page) == page => {
                        *entry = Residency::GpuMask(g);
                        promoted = promoted.saturating_add(1);
                        any_on_page = true;
                        any_gpu_only = true;
                        true
                    }
                    Residency::GpuMask(g) if usize::from(g.page) == page => {
                        any_on_page = true;
                        any_gpu_only = true;
                        true
                    }
                    Residency::Blank
                    | Residency::Uploaded(_)
                    | Residency::Pending(..)
                    | Residency::Filled(..)
                    | Residency::GpuMask(_) => false,
                }
            });
            if page < MAX_OVERFLOW_PAGES {
                if promoted > 0 {
                    gpu_mask_counts[page] = gpu_mask_counts[page].saturating_add(promoted);
                }
                if !any_on_page {
                    gpu_only_counts[page] = 0;
                    gpu_mask_counts[page] = 0;
                }
            }
        }
        self.set_outline_fills(any_gpu_only);
        self.outlines.release_keeping_backing();
        true
    }
}
