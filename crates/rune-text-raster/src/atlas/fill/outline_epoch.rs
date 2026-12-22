//! Track when unpinned outline records can be released without evicting their GPU masks.

use std::collections::hash_map::Entry;

use rune_core::machine::Effects;

use super::{
    OutlineEpochEffect, OutlineEpochEvent, OutlineEpochState, QUIET_TRIMS_BEFORE_RELEASE, Residency,
};
use crate::atlas::shelf::Shelf;
use crate::atlas::{AtlasPage, GlyphMap, MAX_OVERFLOW_PAGES};
use crate::{Atlas, AtlasBacking, AtlasGlyph, GlyphKey};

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

pub(super) fn drain_page_gpu_keys(keys: &mut Vec<GlyphKey>, gpu_key_index: &mut GlyphMap<u32>) {
    for key in keys.drain(..) {
        gpu_key_index.remove(&key);
    }
}

pub(super) fn swap_remove_gpu_key_at(
    keys: &mut Vec<GlyphKey>,
    gpu_key_index: &mut GlyphMap<u32>,
    idx: usize,
) {
    let removed = keys.swap_remove(idx);
    if let Entry::Occupied(occ) = gpu_key_index.entry(removed)
        && *occ.get() == idx as u32
    {
        occ.remove();
    }
    if let Some(&moved) = keys.get(idx) {
        gpu_key_index.insert(moved, idx as u32);
    }
}

pub(super) fn remove_gpu_key_inner(
    gpu_keys: &mut [Vec<GlyphKey>],
    gpu_key_index: &mut GlyphMap<u32>,
    page: usize,
    key: GlyphKey,
) {
    let Some(idx) = gpu_key_index.remove(&key) else {
        return;
    };
    let Some(keys) = gpu_keys.get_mut(page) else {
        return;
    };
    let idx = idx as usize;
    if keys.get(idx) != Some(&key) {
        return;
    }
    keys.swap_remove(idx);
    if let Some(&moved) = keys.get(idx) {
        gpu_key_index.insert(moved, idx as u32);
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
    pub(crate) fn remove_gpu_key(&mut self, page: usize, key: GlyphKey) {
        remove_gpu_key_inner(&mut self.gpu_keys, &mut self.gpu_key_index, page, key);
    }

    #[inline]
    pub(crate) fn clear_page_gpu_keys(&mut self, page: usize) {
        if let Some(keys) = self.gpu_keys.get_mut(page) {
            drain_page_gpu_keys(keys, &mut self.gpu_key_index);
        }
    }

    #[inline]
    pub(crate) fn untrack_gpu_residency(&mut self, key: GlyphKey, prev: Residency) {
        match prev {
            Residency::Pending(g, _) => {
                let page = usize::from(g.page);
                self.pending_fill_total = self.pending_fill_total.saturating_sub(1);
                self.remove_gpu_key(page, key);
                self.dec_gpu_only(page);
            }
            Residency::Filled(g, _) => {
                let page = usize::from(g.page);
                self.remove_gpu_key(page, key);
                self.dec_gpu_only(page);
            }
            Residency::GpuMask(g) => {
                let page = usize::from(g.page);
                self.dec_gpu_mask(page);
                self.remove_gpu_key(page, key);
                self.dec_gpu_only(page);
            }
            Residency::Blank | Residency::Uploaded(_) => {}
        }
    }

    pub(crate) fn insert_gpu_key(&mut self, page: usize, key: GlyphKey) {
        if self.gpu_keys.len() <= page {
            self.gpu_keys.resize_with(page + 1, Vec::new);
        }
        if let Entry::Vacant(vac) = self.gpu_key_index.entry(key) {
            let keys = &mut self.gpu_keys[page];
            if let Ok(idx) = u32::try_from(keys.len()) {
                keys.push(key);
                vac.insert(idx);
            }
        }
    }

    pub(crate) fn track_reserved_gpu_key(
        &mut self,
        page: usize,
        key: GlyphKey,
        prev: Option<Residency>,
    ) {
        if let Some(prev) = prev {
            if prev.outline_filled()
                && prev.mask().is_some_and(|pg| usize::from(pg.page) == page)
            {
                match prev {
                    Residency::Pending(..) => {
                        self.pending_fill_total = self.pending_fill_total.saturating_sub(1);
                    }
                    Residency::GpuMask(_) => self.dec_gpu_mask(page),
                    Residency::Filled(..) | Residency::Blank | Residency::Uploaded(_) => {}
                }
                let sole_gpu = self
                    .gpu_only_counts
                    .iter()
                    .enumerate()
                    .all(|(p, &c)| c == u32::from(p == page));
                if sole_gpu {
                    self.cg_hint_pipeline = super::CgHintPipeline::None;
                }
                self.pending_fill_total = self.pending_fill_total.saturating_add(1);
                return;
            }
            self.untrack_gpu_residency(key, prev);
        }
        self.inc_gpu_only(page);
        self.pending_fill_total = self.pending_fill_total.saturating_add(1);
        self.insert_gpu_key(page, key);
    }

    pub(super) fn refill_gpu_masks_inner(&mut self) {
        if !self.outline_fills {
            return;
        }
        let mut evicted_mask = 0u32;
        let mut any_evicted = false;
        let mut requeued = false;
        let (
            map,
            shelf,
            pages,
            fills,
            gpu_keys,
            gpu_key_index,
            gpu_only_counts,
            gpu_mask_counts,
            pending_total,
        ) = (
            &mut self.map,
            &mut self.shelf,
            &mut self.pages,
            &mut self.fills,
            &mut self.gpu_keys,
            &mut self.gpu_key_index,
            &mut self.gpu_only_counts,
            &mut self.gpu_mask_counts,
            &mut self.pending_fill_total,
        );
        for (page, keys) in gpu_keys.iter_mut().enumerate() {
            if keys.is_empty() {
                continue;
            }
            if page < MAX_OVERFLOW_PAGES && gpu_only_counts[page] == 0 {
                drain_page_gpu_keys(keys, gpu_key_index);
                continue;
            }
            let mut evicted_count = 0u32;
            let mut i = 0usize;
            while i < keys.len() {
                let key = keys[i];
                let Entry::Occupied(mut occ) = map.entry(key) else {
                    swap_remove_gpu_key_at(keys, gpu_key_index, i);
                    continue;
                };
                match *occ.get() {
                    Residency::Filled(g, fill) if usize::from(g.page) == page => {
                        *occ.get_mut() = Residency::Pending(g, fill);
                        push_fill(fills, page, key);
                        *pending_total = pending_total.saturating_add(1);
                        requeued = true;
                        i += 1;
                    }
                    Residency::GpuMask(g) if usize::from(g.page) == page => {
                        occ.remove();
                        forget_on_shelf(shelf, pages, page, g);
                        evicted_count = evicted_count.saturating_add(1);
                        any_evicted = true;
                        if page < MAX_OVERFLOW_PAGES {
                            evicted_mask |= 1u32 << page;
                        }
                        swap_remove_gpu_key_at(keys, gpu_key_index, i);
                    }
                    Residency::Pending(g, _) if usize::from(g.page) == page => {
                        i += 1;
                    }
                    Residency::Blank
                    | Residency::Uploaded(_)
                    | Residency::Pending(..)
                    | Residency::Filled(..)
                    | Residency::GpuMask(_) => {
                        swap_remove_gpu_key_at(keys, gpu_key_index, i);
                    }
                }
            }
            if page < MAX_OVERFLOW_PAGES {
                if evicted_count > 0 {
                    gpu_only_counts[page] = gpu_only_counts[page].saturating_sub(evicted_count);
                    gpu_mask_counts[page] = gpu_mask_counts[page].saturating_sub(evicted_count);
                }
                if keys.is_empty() {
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
        let (map, gpu_keys, gpu_key_index, gpu_only_counts, gpu_mask_counts) = (
            &mut self.map,
            &mut self.gpu_keys,
            &mut self.gpu_key_index,
            &mut self.gpu_only_counts,
            &mut self.gpu_mask_counts,
        );
        for (page, keys) in gpu_keys.iter_mut().enumerate() {
            if keys.is_empty() {
                continue;
            }
            if page < MAX_OVERFLOW_PAGES && gpu_only_counts[page] == 0 {
                drain_page_gpu_keys(keys, gpu_key_index);
                continue;
            }
            let mut promoted = 0u32;
            let mut i = 0usize;
            while i < keys.len() {
                let key = keys[i];
                let Some(entry) = map.get_mut(&key) else {
                    swap_remove_gpu_key_at(keys, gpu_key_index, i);
                    continue;
                };
                match *entry {
                    Residency::Filled(g, _) if usize::from(g.page) == page => {
                        *entry = Residency::GpuMask(g);
                        promoted = promoted.saturating_add(1);
                        any_gpu_only = true;
                        i += 1;
                    }
                    Residency::GpuMask(g) if usize::from(g.page) == page => {
                        any_gpu_only = true;
                        i += 1;
                    }
                    Residency::Blank
                    | Residency::Uploaded(_)
                    | Residency::Pending(..)
                    | Residency::Filled(..)
                    | Residency::GpuMask(_) => {
                        swap_remove_gpu_key_at(keys, gpu_key_index, i);
                    }
                }
            }
            if page < MAX_OVERFLOW_PAGES {
                if promoted > 0 {
                    gpu_mask_counts[page] = gpu_mask_counts[page].saturating_add(promoted);
                }
                if keys.is_empty() {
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
