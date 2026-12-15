//! Retention, eviction, and reuse of shaped layouts across commits.

use std::rc::Rc;

#[cfg(test)]
use super::LAYOUT_CX_RESETS;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use super::LayoutCxScratch;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use super::evict::{
    COLD_TRIM_ELISION_BYTES, COLD_TRIM_RUN_BYTES, COLD_TRIM_STALE_BYTES, TRIM_MAX_AGE_COMMITS,
    evict_stale_to,
};
use super::{
    Cache, CachedElision, Entry, LayoutCxScratchEffect, LayoutCxScratchEvent, PREPARED_MASK,
    SHAPES_RETAIN_DEBT, STALE_BYTES, STALE_ELISION_BYTES, STALE_RUN_BYTES, evict_shared_slru,
    evict_to, retain_shapes,
};
use crate::layout::shaper_gauge;
use crate::{Ink, Layout, ParagraphLayout, TextStyle, TextSystem, shape_key};

/// Maximum commits a steady-state [`TextSystem::touch_kept_layouts`] scan may be deferred before
/// running a full pass.
const KEPT_TOUCH_DEFER_MAX_COMMITS: u32 = 16;

#[cfg(test)]
thread_local! {
    static KEPT_TOUCH_SCANS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(super) fn take_kept_touch_scans() -> usize {
    KEPT_TOUCH_SCANS.with(|c| c.replace(0))
}

/// Trimming policy for [`TextSystem::trim_caches`].
#[derive(Clone, Copy, PartialEq, Eq)]
enum TrimMode {
    /// Idle rest (`TextSystem::rest`): drops every non-last-commit layout across all targets so
    /// idle windows, hidden surfaces, and OS memory warnings reclaim cleanly.
    IdleRest,
    /// Runtime idle rest (`TextSystem::rest_held_only`): identical to `IdleRest` except layout
    /// caches retain strictly `Rc::strong_count > 1` so unheld last-commit width probes,
    /// pre-elision layouts, and idle-deferred overscan layouts evict immediately.
    IdleRestHeldOnly,
    /// Periodic active soft trim (`TextSystem::trim_unused`): enforces stale byte budgets and
    /// commit-age bounds while keeping normal `layout_cx` / `parley_engine` caches warm on native
    /// desktop; drops unreferenced stale entries aggressively on `wasm32`, `ios`, and `android`.
    ActiveSoft,
    /// Explicit post-close cold trim (`TextSystem::trim_after_view_close` / `Tx::request_cold_trim`):
    /// immediately evicts unreferenced stale layouts down to `COLD_TRIM_STALE_BYTES` (`512 KiB` on
    /// desktop, `0` on mobile/web) and resets oversized `layout_cx` scratch while keeping mounted
    /// and last-commit layouts warm.
    ColdTrim,
    /// Thread-local fallback worker measurer (`TextSystem::trim_unused_local`): drops
    /// unreferenced entries outside the last commit so worker threads stay small.
    LocalMeasurer,
}

impl TextSystem {
    /// Marks the layouts of `shape` as replaced by an edit of its text, as typing or streaming
    /// makes. Unless this commit used them, they go when it ends, rather than each edit's copy
    /// taking the stale budget from views that may be shown again.
    #[doc(hidden)]
    pub fn supersede(&mut self, shape: u64) {
        self.superseded
            .insert(super::super::hash::mix_family_features_hash(
                shape,
                self.family_features_hash,
            ));
    }

    /// Drops replaced layouts this commit didn't use, then keeps layouts used in the last two
    /// A layout pass begins: a text compared before it may have gone, and another taken its
    /// address.
    #[doc(hidden)]
    pub fn forget_diff(&mut self) {
        self.last_diff = None;
        self.line_scan = None;
    }

    /// commits, and older ones via 2-segment scan-resistant SLRU within the shared
    /// `layouts + paragraphs` budget (`STALE_BYTES`) — capping unreferenced single-hit
    /// probationary entries to `PROB_STALE_BYTES` and aging them out after `PROB_MAX_AGE_COMMITS`
    /// commits with immediate `LayoutPool` recycling — plus secondary budgets
    /// (`STALE_ELISION_BYTES`, `STALE_RUN_BYTES`).
    pub fn end_commit(&mut self) {
        let g = self.generation;
        // Release per-commit paragraph cross-width helper before eviction so evicted
        // `ParagraphLayout`s have `Rc::strong_count == 1` and recycle their inner `Layout<Ink>`s.
        self.last_paragraphs = None;
        self.last_diff = None;
        self.line_scan = None;
        if !self.superseded.is_empty() {
            self.flush_pending_kept_touch();
            const SUPERSEDED_DIRECT_LIMIT: usize = 512;
            let gone = &self.superseded;
            if self.layouts.len() > 0 {
                let mut used_direct = false;
                if gone.len() <= SUPERSEDED_DIRECT_LIMIT && self.shapes.is_exact(self.layouts.len())
                {
                    let mut desynced = false;
                    let mut evicted = false;
                    for &shape in gone {
                        let Some(&key) = self.shapes.get(&shape) else {
                            continue;
                        };
                        match self.layouts.get(&key) {
                            Some(e) if e.shape == shape => {
                                if e.used != g
                                    && self.layouts.remove_recycling_deferred(
                                        &key,
                                        &mut self.shapes,
                                        &mut self.layout_ids,
                                        &mut self.glyph_cache,
                                    )
                                {
                                    evicted = true;
                                }
                            }
                            _ => {
                                desynced = true;
                                break;
                            }
                        }
                    }
                    if evicted {
                        self.layouts.finish_recycling_batch(&mut self.glyph_cache);
                    }
                    used_direct = !desynced;
                }
                if !used_direct {
                    self.layouts.retain_evicting(
                        &mut self.shapes,
                        &mut self.layout_ids,
                        &mut self.glyph_cache,
                        true,
                        |_, e| e.used == g || !gone.contains(&e.shape),
                    );
                }
                debug_assert!(
                    self.layouts
                        .values()
                        .all(|e| e.used == g || !gone.contains(&e.shape)),
                    "direct superseded eviction missed a superseded layout",
                );
            }
            if self.elisions.len() > 0 {
                self.elisions
                    .retain(|_, e| e.used == g || !gone.contains(&e.shape));
            }
            if self.paragraphs.len() > 0 {
                self.paragraphs.retain_evicting(
                    &mut self.layouts,
                    &mut self.layout_ids,
                    &mut self.glyph_cache,
                    true,
                    |_, e| e.used == g || !gone.contains(&e.shape),
                );
            }
            self.superseded.clear();
        }
        if self.shapes.has_pending_kept_touch()
            && (self.layouts.has_probationary()
                || self.paragraphs.has_probationary()
                || self
                    .layouts
                    .heap_bytes()
                    .saturating_add(self.paragraphs.heap_bytes())
                    > STALE_BYTES
                || self.elisions.len() > 0
                || self.runs.len() > 0)
        {
            self.flush_pending_kept_touch();
        }
        evict_shared_slru(
            &mut self.layouts,
            &mut self.paragraphs,
            &mut self.shapes,
            &mut self.layout_ids,
            &mut self.glyph_cache,
            g,
            STALE_BYTES,
            None,
            true,
        );
        // Individual streaming evictions remove their own `shapes` entry in O(1); amortise the
        // full `retain_shapes` repointing sweep behind `SHAPES_RETAIN_DEBT`.
        if self.shapes.evict_debt() >= SHAPES_RETAIN_DEBT {
            retain_shapes(&mut self.shapes, &self.layouts);
        }
        evict_to(&mut self.elisions, g, STALE_ELISION_BYTES);
        evict_to(&mut self.runs, g, STALE_RUN_BYTES);
        if self.layout_cx_scratch.step(LayoutCxScratchEvent::EndCommit)
            == LayoutCxScratchEffect::ResetLayoutCx
        {
            #[cfg(test)]
            LAYOUT_CX_RESETS.with(|c| c.set(c.get() + 1));
            self.layout_cx.reset();
        } else {
            shaper_gauge::sync_shaper_gauge();
        }
        self.generation = g.wrapping_add(1);
    }

    /// A window at rest (`window::rest`): drops every layout not used by the last commit,
    /// shrinks sparse cache tables and scratch buffers, evicts cold glyph runs not painted on
    /// the latest frame, and caps retained glyph cache storage. Active stale LRU retention stays
    /// in `end_commit` within `STALE_BYTES`; at rest only what redraws the current screen stays cached.
    /// Marks cached glyph runs belonging to `layout` as used on the current frame so an upcoming
    /// [`Self::rest`] preserves them even when the last frame reused `PaintKeep` or `TextQuads`.
    #[doc(hidden)]
    pub fn touch_glyph_cache_layout(&mut self, layout: &crate::TextLayout) {
        self.glyph_cache.touch_text_layouts(std::iter::once(layout));
    }

    /// Marks cached glyph runs belonging to any visible `TextLayout` in `layouts` as used on the
    /// current frame in a single pass before [`Self::rest`].
    #[doc(hidden)]
    pub fn touch_glyph_cache_layouts<'a>(
        &mut self,
        layouts: impl Iterator<Item = &'a crate::TextLayout>,
    ) {
        self.glyph_cache.touch_text_layouts(layouts);
    }

    #[doc(hidden)]
    pub fn rest(&mut self) -> bool {
        self.trim_caches(TrimMode::IdleRest)
    }

    /// Runtime idle rest: like [`Self::rest`], retaining only layout entries held by live
    /// external `Rc` refs (`Rc::strong_count > 1`) so unheld last-commit width probes,
    /// pre-elision layouts, and idle-deferred overscan layouts evict immediately.
    #[doc(hidden)]
    pub fn rest_held_only(&mut self) -> bool {
        self.trim_caches(TrimMode::IdleRestHeldOnly)
    }

    /// Shrinks an oversized `Vec<Paragraph>` buffer on a uniquely held [`ParagraphLayout`] in
    /// place during idle rest while preserving its `Rc` identities, layout id, and cache entry.
    #[doc(hidden)]
    pub fn trim_idle_paragraph_layout(&mut self, laid: &mut Rc<ParagraphLayout>) -> bool {
        self.paragraphs.trim_idle_held(laid, &mut self.last_paragraphs)
    }

    /// Periodic soft trim during sustained continuous drawing (`RestEffect::TrimUnused`): on native
    /// desktop enforces each cache's stale byte budget and commit-age limit while keeping
    /// last-commit, mounted held (`Rc::strong_count > 1`), and recently visited inactive-tab
    /// layouts plus Parley shaper caches warm; on `wasm32` drops unreferenced stale entries and
    /// resets Parley scratch aggressively. Shrinks sparse cache tables and scratch buffers, sweeps
    /// unreferenced `BlobCache` mappings (`strong_count == 1`), evicts orphaned, stale cache-only,
    /// and cold offscreen glyph runs (within the active soft byte cap), and trims this thread's
    /// fallback measurer.
    #[doc(hidden)]
    pub fn trim_unused(&mut self) {
        let _ = self.trim_caches(TrimMode::ActiveSoft);
    }

    /// Explicit post-close cold trim (`Tx::request_cold_trim` / `RuntimeCore::trim_after_view_close`):
    /// immediately evicts unreferenced stale layouts down to `512 KiB` on desktop (`0` on
    /// mobile/web) while keeping last-commit and live mounted (`Rc::strong_count > 1`) layouts
    /// intact, resets oversized `parley::LayoutContext` scratch, and trims sparse tables and glyph
    /// caches without waiting for `REST_AFTER` or hitting `STALE_BYTES`.
    #[doc(hidden)]
    pub fn trim_after_view_close(&mut self) -> bool {
        self.trim_caches(TrimMode::ColdTrim)
    }

    /// Like [`Self::trim_unused`], without invoking `crate::measure::rest()` so the thread-local
    /// fallback `Measurer` can trim itself while its `RefCell` is borrowed.
    pub(crate) fn trim_unused_local(&mut self) {
        let _ = self.trim_caches(TrimMode::LocalMeasurer);
    }

    fn trim_caches(&mut self, mode: TrimMode) -> bool {
        self.flush_pending_kept_touch();
        fn shrink_map<K: Eq + std::hash::Hash, V, S: std::hash::BuildHasher>(
            m: &mut std::collections::HashMap<K, V, S>,
            floor: usize,
        ) {
            let cap = (m.len().saturating_mul(2)).max(floor);
            if m.capacity() > crate::hash_usable_cap(cap) {
                m.shrink_to(cap);
            }
        }
        fn shrink_vec<T>(v: &mut Vec<T>, floor: usize) {
            let cap = (v.len().saturating_mul(2)).max(floor);
            if v.capacity() > cap {
                v.shrink_to(cap);
            }
        }
        let idle_rest = matches!(mode, TrimMode::IdleRest | TrimMode::IdleRestHeldOnly);
        let keep_held = !idle_rest;
        let trim_measurer = mode != TrimMode::LocalMeasurer;
        // Probe and recycled layout buffers live outside the display map. Keep `LayoutHints` and
        // the bounded `LayoutPool` warm across desktop `ActiveSoft` so switching tabs does not
        // re-run intrinsic probe shapes or re-allocate Parley backing `Vec`s; clear them on
        // `IdleRest`, `ColdTrim`, `LocalMeasurer`, and always on mobile/web.
        #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
        let clear_probe_and_pool = mode != TrimMode::ActiveSoft;
        #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
        let clear_probe_and_pool = true;
        self.layouts.clear_ephemeral();
        if clear_probe_and_pool {
            self.layouts.clear_hints();
            self.layouts.clear_recycled();
            self.paragraphs.clear_ghost();
        }
        let layouts_before = self.layouts.len();
        if self.generation > 0 {
            // `end_commit` moved the generation on after the last commit.
            let g = self.generation.wrapping_sub(1);
            match mode {
                TrimMode::IdleRest => {
                    self.layouts
                        .retain(|_, e| e.used == g || Rc::strong_count(&e.value) > 1);
                    if self.layouts.len() < layouts_before {
                        self.shapes.mark_untracked();
                    }
                    self.paragraphs
                        .retain(|_, e| e.used == g || Rc::strong_count(&e.value) > 1);
                    self.elisions
                        .retain(|_, e| e.used == g || Rc::strong_count(&e.value.layout) > 1);
                    self.runs
                        .retain(|_, e| e.used == g || Rc::strong_count(&e.value) > 1);
                }
                TrimMode::IdleRestHeldOnly => {
                    self.layouts.retain(|_, e| Rc::strong_count(&e.value) > 1);
                    if self.layouts.len() < layouts_before {
                        self.shapes.mark_untracked();
                    }
                    self.paragraphs.retain(|_, e| Rc::strong_count(&e.value) > 1);
                    self.elisions
                        .retain(|_, e| Rc::strong_count(&e.value.layout) > 1);
                    self.runs.retain(|_, e| Rc::strong_count(&e.value) > 1);
                }
                TrimMode::LocalMeasurer => {
                    self.layouts
                        .retain(|_, e| e.used == g || Rc::strong_count(&e.value) > 1);
                    if self.layouts.len() < layouts_before {
                        self.shapes.mark_untracked();
                    }
                    self.paragraphs
                        .retain(|_, e| e.used == g || Rc::strong_count(&e.value) > 1);
                    self.elisions
                        .retain(|_, e| e.used == g || Rc::strong_count(&e.value.layout) > 1);
                    self.runs
                        .retain(|_, e| e.used == g || Rc::strong_count(&e.value) > 1);
                }
                #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
                TrimMode::ActiveSoft | TrimMode::ColdTrim => {
                    let (shared_budget, elision_budget, run_budget, recycle) =
                        if mode == TrimMode::ColdTrim {
                            (
                                COLD_TRIM_STALE_BYTES,
                                COLD_TRIM_ELISION_BYTES,
                                COLD_TRIM_RUN_BYTES,
                                false,
                            )
                        } else {
                            (STALE_BYTES, STALE_ELISION_BYTES, STALE_RUN_BYTES, true)
                        };
                    self.last_paragraphs = None;
                    evict_shared_slru(
                        &mut self.layouts,
                        &mut self.paragraphs,
                        &mut self.shapes,
                        &mut self.layout_ids,
                        &mut self.glyph_cache,
                        g,
                        shared_budget,
                        Some(TRIM_MAX_AGE_COMMITS),
                        recycle,
                    );
                    evict_stale_to(
                        &mut self.elisions,
                        g,
                        elision_budget,
                        TRIM_MAX_AGE_COMMITS,
                        |e| e.used == g || Rc::strong_count(&e.value.layout) > 1,
                    );
                    evict_stale_to(&mut self.runs, g, run_budget, TRIM_MAX_AGE_COMMITS, |e| {
                        e.used == g || Rc::strong_count(&e.value) > 1
                    });
                }
                #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
                TrimMode::ActiveSoft | TrimMode::ColdTrim => {
                    self.layouts
                        .retain(|_, e| e.used == g || Rc::strong_count(&e.value) > 1);
                    if self.layouts.len() < layouts_before {
                        self.shapes.mark_untracked();
                    }
                    self.paragraphs
                        .retain(|_, e| e.used == g || Rc::strong_count(&e.value) > 1);
                    self.elisions
                        .retain(|_, e| e.used == g || Rc::strong_count(&e.value.layout) > 1);
                    self.runs
                        .retain(|_, e| e.used == g || Rc::strong_count(&e.value) > 1);
                }
            }
        }
        match mode {
            TrimMode::IdleRest | TrimMode::IdleRestHeldOnly | TrimMode::LocalMeasurer => {
                self.grid_layouts.trim_idle()
            }
            TrimMode::ColdTrim => self.grid_layouts.trim_cold(),
            TrimMode::ActiveSoft => self.grid_layouts.trim_active_soft(),
        }
        fn shrink_cache<T>(c: &mut Cache<T>, floor: usize) {
            let cap = c.len().saturating_add(c.len() >> 2).max(floor);
            if c.capacity() > crate::hash_usable_cap(cap) {
                c.shrink_to(cap);
            }
        }
        if self.layouts.len() < layouts_before
            || self.shapes.evict_debt() > 0
            || self.shapes.is_untracked()
        {
            retain_shapes(&mut self.shapes, &self.layouts);
        }
        self.superseded.clear();
        self.last_paragraphs = None;
        self.last_diff = None;
        self.line_scan = None;
        if mode == TrimMode::IdleRest {
            self.paragraphs.trim_idle_unpinned();
        }
        if matches!(mode, TrimMode::IdleRest | TrimMode::IdleRestHeldOnly | TrimMode::ColdTrim) {
            self.layouts.clear_l1();
        }
        shrink_cache(&mut self.layouts, 64);
        shrink_cache(&mut self.paragraphs, 32);
        shrink_cache(&mut self.elisions, 32);
        shrink_cache(&mut self.runs, 32);
        self.shapes.shrink_to_floor(64);
        if self.ascii.len() > 64 {
            self.ascii.clear();
        }
        shrink_map(&mut self.ascii, 32);
        if self.primary_traks.len() > 64 {
            self.primary_traks.clear();
        }
        shrink_map(&mut self.primary_traks, 32);
        if self.primary_axes.len() > 64 {
            self.primary_axes.clear();
        }
        shrink_map(&mut self.primary_axes, 32);
        if self.primary_family_features.len() > 64 {
            self.primary_family_features.clear();
        }
        shrink_map(&mut self.primary_family_features, 32);
        if self.family_feature_blobs.len() > 64 {
            self.family_feature_blobs.clear();
        }
        shrink_map(&mut self.family_feature_blobs, 32);
        if self.superseded.capacity() > 64 {
            self.superseded.shrink_to(0);
        }
        #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
        if !matches!(mode, TrimMode::ActiveSoft | TrimMode::ColdTrim) {
            self.layout_cx.reset();
            parley_engine::trim_thread_caches();
            self.layout_cx_scratch.step(LayoutCxScratchEvent::Cleared);
        } else if self.layout_cx_scratch != LayoutCxScratch::Normal {
            self.layout_cx.reset();
            self.layout_cx_scratch.step(LayoutCxScratchEvent::Cleared);
        }
        #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
        {
            self.layout_cx.reset();
            parley_engine::trim_thread_caches();
            self.layout_cx_scratch.step(LayoutCxScratchEvent::Cleared);
        }
        self.cluster_scratch.clear();
        self.ink_spans.clear();
        self.coords_scratch.clear();
        shrink_vec(&mut self.cluster_scratch, 64);
        shrink_vec(&mut self.ink_spans, 64);
        shrink_vec(&mut self.coords_scratch, 32);
        let reclaimed_atlas_pages = if matches!(
            mode,
            TrimMode::IdleRest | TrimMode::IdleRestHeldOnly | TrimMode::ColdTrim
        ) {
            self.atlas.reclaim_idle_pages()
        } else {
            false
        };
        self.atlas.trim_unused();
        if idle_rest && self.color_bytes > crate::atlas::COLOR_GLYPH_IDLE_BUDGET {
            self.evict_unused_color_glyphs(true);
        }
        shrink_map(&mut self.color_glyphs, 16);
        shrink_vec(&mut self.color_pixels, 16);
        shrink_vec(&mut self.color_used, 16);
        self.trim_masks(idle_rest);
        self.paths.trim();
        crate::outline::trim_thread_scratch(idle_rest);
        if idle_rest {
            crate::icon::area::shrink_idle_scratch();
            crate::raster::effects::shrink_idle_scratch();
        }
        self.windows.trim(idle_rest);
        self.apple.trim();
        self.family_stacks.clear();
        self.color_icons.trim();
        self.animated_icons.trim(keep_held);
        self.dynamic_icons.trim();
        if idle_rest || self.glyph_cache.is_empty() {
            self.glyph_cache.trim(idle_rest);
        } else {
            let mut cache_only = rune_core::HashSet::default();
            for e in self.layouts.values() {
                if Rc::strong_count(&e.value) == 1 && Rc::weak_count(&e.value) > 0 {
                    cache_only.insert(Rc::as_ptr(&e.value).addr());
                }
            }
            for e in self.elisions.values() {
                if Rc::strong_count(&e.value.layout) == 1 && Rc::weak_count(&e.value.layout) > 0 {
                    cache_only.insert(Rc::as_ptr(&e.value.layout).addr());
                }
            }
            for e in self.grid_layouts.values() {
                if Rc::strong_count(&e.value) == 1 && Rc::weak_count(&e.value) > 0 {
                    cache_only.insert(Rc::as_ptr(&e.value).addr());
                }
            }
            self.glyph_cache
                .trim_with(false, |ptr| cache_only.contains(&ptr));
        }
        if idle_rest {
            self.feature_cache.clear();
            self.color_faces.clear();
            if !self.isolated {
                crate::fonts::system_fonts::rest_platform();
            }
        }
        if !self.isolated {
            crate::fonts::system_fonts::blobs::trim_idle();
        }
        self.sync_fonts_gauge();
        self.shapes.reset_kept_touch();
        if trim_measurer {
            crate::measure::rest();
        }
        reclaimed_atlas_pages
    }

    /// The keys of the layouts held now, for [`Self::keep_prepared`].
    #[doc(hidden)]
    pub fn layout_keys(&self) -> rune_core::HashSet<u64> {
        self.layouts.keys().copied().collect()
    }

    /// Marks the layouts made since `before` was read as prepared, then keeps at most `budget`
    /// bytes of prepared layouts no view holds, by the cache's own count: past it the oldest pass's
    /// go first, and never one a mounted text holds. How many this pass added.
    #[doc(hidden)]
    pub fn keep_prepared<S: std::hash::BuildHasher>(
        &mut self,
        before: &std::collections::HashSet<u64, S>,
        budget: usize,
    ) -> usize {
        thread_local! { static PASS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) }; }
        let pass = PASS.with(|p| {
            let next = (p.get().wrapping_add(1) & PREPARED_MASK).max(1);
            p.set(next);
            next
        });
        let mut added = 0;
        for (k, e) in self.layouts.iter_mut() {
            if !before.contains(k) {
                e.set_prepared_pass(pass);
                added += 1;
            }
        }
        let held = |e: &Entry<Rc<Layout<Ink>>>| Rc::strong_count(&e.value) > 1;
        let mut loose: Vec<(u32, u64, usize)> = self
            .layouts
            .iter()
            .filter(|(_, e)| e.prepared_pass() != 0 && !held(e))
            .map(|(k, e)| {
                (
                    pass.wrapping_sub(e.prepared_pass()) & PREPARED_MASK,
                    *k,
                    e.cost as usize,
                )
            })
            .collect();
        let mut total: usize = loose.iter().map(|l| l.2).sum();
        // Oldest pass first: the largest age.
        loose.sort_unstable_by(|a, b| b.0.cmp(&a.0).then(b.2.cmp(&a.2)));
        for (_, k, cost) in loose {
            if total <= budget {
                break;
            }
            self.layouts.remove_recycling(
                &k,
                &mut self.shapes,
                &mut self.layout_ids,
                &mut self.glyph_cache,
            );
            total -= cost;
        }
        if self.shapes.evict_debt() >= SHAPES_RETAIN_DEBT {
            retain_shapes(&mut self.shapes, &self.layouts);
        }
        added
    }

    #[inline]
    #[doc(hidden)]
    pub fn get_elision(&mut self, key: u64) -> Option<CachedElision> {
        let g = self.generation;
        let e = self.elisions.get_mut_touch(&key, g)?;
        Some(e.value.clone())
    }

    #[inline]
    #[doc(hidden)]
    pub fn insert_elision(&mut self, key: u64, shape: u64, drawn_len: usize, value: CachedElision) {
        let g = self.generation;
        self.elisions
            .insert(key, Entry::new(value, g, drawn_len, shape));
    }

    /// A live run owns its latest layout; don't retain every timer tick in the commit cache.
    #[doc(hidden)]
    pub fn layout_live(&mut self, text: &str, style: TextStyle, scale: f32) -> Rc<Layout<Ink>> {
        let key = shape_key(text, &[], style, scale, false, &[]);
        let cached = self.layouts.contains_key(&key);
        let prev_shape = self.shapes.get(&key).copied();
        let layout = self.layout_rich(text, &[], style, scale, None);
        if !cached {
            self.layouts.remove(&key);
            match prev_shape {
                // `layout_rich` can move an unheld stale layout out of `prev` during in-place re-break.
                Some(prev) if self.layouts.contains_key(&prev) => {
                    self.shapes.insert(key, prev);
                }
                _ => {
                    self.shapes.remove(&key);
                }
            }
        }
        layout
    }

    fn run_kept_touch(&mut self, g: u32, deferred_since: Option<u32>) {
        #[cfg(test)]
        KEPT_TOUCH_SCANS.with(|c| c.set(c.get() + 1));
        let in_window = |used: u32| -> bool {
            deferred_since
                .is_some_and(|last_gen| used.wrapping_sub(last_gen) < g.wrapping_sub(last_gen))
        };
        self.layouts
            .touch_where(g, |v, used| in_window(used) || Rc::strong_count(v) > 1);
        self.paragraphs
            .touch_where(g, |v, used| in_window(used) || Rc::strong_count(v) > 1);
        self.elisions.touch_where(g, |v, used| {
            in_window(used) || Rc::strong_count(&v.layout) > 1
        });
        self.runs
            .touch_where(g, |v, used| in_window(used) || Rc::strong_count(v) > 1);
        self.shapes.mark_kept_touch_fresh(g);
    }

    fn flush_pending_kept_touch(&mut self) {
        if let Some((last_gen, pending_g)) = self.shapes.take_pending_kept_touch() {
            self.run_kept_touch(pending_g, Some(last_gen));
        }
    }

    /// Refreshes `used` to the current commit generation for cached layouts, paragraphs, and
    /// elisions still held by mounted nodes (`Rc::strong_count > 1`) when a commit fast-pathed
    /// reused text nodes past [`Self::layout_text`]. Keeps those entries live across
    /// [`Self::end_commit`] and [`Self::rest`] so a subsequent resize can still re-break in place.
    #[doc(hidden)]
    pub fn touch_kept_layouts(&mut self) {
        let g = self.generation;
        if !self.layouts.has_probationary()
            && !self.paragraphs.has_probationary()
            && self.elisions.len() == 0
            && self.runs.len() == 0
            && self
                .layouts
                .heap_bytes()
                .saturating_add(self.paragraphs.heap_bytes())
                <= (STALE_BYTES * 3) / 4
            && self
                .shapes
                .try_defer_kept_touch(g, KEPT_TOUCH_DEFER_MAX_COMMITS)
        {
            return;
        }
        self.run_kept_touch(g, None);
    }

    /// Immediately scans cached layouts, paragraphs, elisions, and runs without deferral,
    /// refreshing `used` only for entries still held (`Rc::strong_count > 1`) and clearing any
    /// pending deferred-touch window so dropped exiting layouts are never kept alive by `in_window`.
    #[doc(hidden)]
    pub fn touch_kept_layouts_now(&mut self) {
        let g = self.generation;
        self.run_kept_touch(g, None);
    }

    #[doc(hidden)]
    pub fn cached_layout_count(&self) -> usize {
        self.layouts.len()
    }

    #[doc(hidden)]
    pub fn cached_layout_bytes(&self) -> u64 {
        self.layouts.total_bytes()
    }

    #[doc(hidden)]
    pub fn cached_elision_count(&self) -> usize {
        self.elisions.len()
    }
}

#[cfg(test)]
#[path = "maintenance_tests.rs"]
mod tests;
