//! Retention, eviction, and reuse of shaped layouts across commits.

use std::rc::Rc;

#[cfg(test)]
use super::LAYOUT_CX_RESETS;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use super::evict::{
    COLD_TRIM_ELISION_BYTES, COLD_TRIM_RUN_BYTES, COLD_TRIM_STALE_BYTES, TRIM_MAX_AGE_COMMITS,
    evict_stale_to,
};
use super::culled::CULLED_SHAPE_ACTIVE_SOFT_BYTES;
use super::evict::PROB_STALE_BYTES;
use super::{
    Cache, CachedElision, Entry, PREPARED_MASK,
    SHAPES_RETAIN_DEBT, STALE_BYTES, STALE_ELISION_BYTES, STALE_RUN_BYTES, evict_shared_slru,
    evict_to, retain_shapes,
};
use crate::layout::shaper_gauge;
use crate::{BrokenParagraph, ParagraphLayout, TextStyle, TextSystem, shape_key};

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
    /// commit-age bounds while keeping normal `engine_scratch` caches warm on native
    /// desktop; drops unreferenced stale entries aggressively on `wasm32`, `ios`, and `android`.
    ActiveSoft,
    /// Explicit post-close cold trim (`TextSystem::trim_after_view_close` / `Tx::request_cold_trim`):
    /// immediately evicts unreferenced stale layouts down to `COLD_TRIM_STALE_BYTES` (`512 KiB` on
    /// desktop, `0` on mobile/web) and resets oversized `engine_scratch` while keeping mounted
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
                self.font_state.family_features_hash,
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
        let had_retired_before = self.layouts.has_retired_paragraphs();
        // Release per-commit paragraph cross-width helper before eviction so evicted
        // `ParagraphLayout`s have `Rc::strong_count == 1` and recycle their inner `BrokenParagraph`s.
        if let Some(last) = self.last_paragraphs.take() {
            self.retire_paragraph_layout(last);
        }
        self.last_diff = None;
        self.line_scan = None;
        if !self.superseded.is_empty() {
            self.flush_pending_kept_touch();
            const SUPERSEDED_DIRECT_LIMIT: usize = 512;
            let gone = &self.superseded;
            if self.layouts.len() > 0 {
                let mut used_direct = false;
                if gone.len() <= SUPERSEDED_DIRECT_LIMIT && self.shape_index.is_exact(self.layouts.len())
                {
                    let mut desynced = false;
                    let mut evicted = false;
                    for &shape in gone {
                        let Some(&key) = self.shape_index.get(&shape) else {
                            continue;
                        };
                        match self.layouts.get(&key) {
                            Some(e) if e.shape == shape => {
                                if e.used != g
                                    && self.layouts.remove_recycling_deferred(
                                        &key,
                                        &mut self.shape_index,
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
                        self.layouts.finish_recycling_batch();
                    }
                    used_direct = !desynced;
                }
                if !used_direct {
                    self.layouts.retain_evicting(
                        &mut self.shape_index,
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
                    true,
                    |_, e| e.used == g || !gone.contains(&e.shape),
                );
            }
            self.layouts.remove_superseded_culled_shapes(gone);
            self.superseded.clear();
        }
        if let Some(pending_g) = self.shape_index.pending_kept_touch_gen() {
            let prob_overflow = (self.layouts.has_probationary()
                && self.layouts.prob_ring_overflow())
                || (self.paragraphs.has_probationary() && self.paragraphs.prob_ring_overflow());
            let over_budget = self
                .layouts
                .heap_bytes()
                .saturating_add(self.paragraphs.heap_bytes())
                > STALE_BYTES
                || self
                    .layouts
                    .prob_bytes()
                    .saturating_add(self.paragraphs.prob_bytes())
                    > PROB_STALE_BYTES as u64;
            if prob_overflow || over_budget || self.elisions.len() > 0 || self.runs.len() > 0 {
                self.flush_pending_kept_touch();
            } else {
                if self.layouts.has_probationary() {
                    self.layouts.touch_pinned_prob(pending_g);
                }
                if self.paragraphs.has_probationary() {
                    self.paragraphs.touch_pinned_prob(pending_g);
                }
            }
        }
        evict_shared_slru(
            &mut self.layouts,
            &mut self.paragraphs,
            &mut self.shape_index,
            g,
            STALE_BYTES,
            None,
            true,
            &mut self.slru_scratch,
        );
        // Individual streaming evictions remove their own `shapes` entry in O(1); amortise the
        // full `retain_shapes` repointing sweep behind `SHAPES_RETAIN_DEBT`.
        if self.shape_index.evict_debt() >= SHAPES_RETAIN_DEBT {
            retain_shapes(&mut self.shape_index, &self.layouts);
        }
        evict_to(&mut self.elisions, g, STALE_ELISION_BYTES, &mut self.slru_scratch);
        evict_to(&mut self.runs, g, STALE_RUN_BYTES, &mut self.slru_scratch);
        if self.engine_scratch.end_commit() {
            #[cfg(test)]
            LAYOUT_CX_RESETS.with(|c| c.set(c.get() + 1));
        } else {
            shaper_gauge::sync_shaper_gauge();
        }
        if had_retired_before {
            self.layouts.step_retired_end_commit_fallback();
        }
        self.generation = g.wrapping_add(1);
    }

    /// A window at rest (`window::rest`): drops every layout not used by the last commit,
    /// shrinks sparse cache tables and scratch buffers, evicts cold glyph runs not painted on
    /// the latest frame, and caps retained glyph cache storage. Active stale LRU retention stays
    /// in `end_commit` within `STALE_BYTES`; at rest only what redraws the current screen stays cached.
    #[doc(hidden)]
    pub fn rest(&mut self) -> bool {
        self.zoom_masks.clear();
        self.trim_caches(TrimMode::IdleRest)
    }

    /// Runtime idle rest: like [`Self::rest`], retaining only layout entries held by live
    /// external `Rc` refs (`Rc::strong_count > 1`) so unheld last-commit width probes,
    /// pre-elision layouts, and idle-deferred overscan layouts evict immediately.
    #[doc(hidden)]
    pub fn rest_held_only(&mut self) -> bool {
        self.zoom_masks.clear();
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
    /// intact, resets oversized `EngineScratch`, and trims sparse tables and glyph
    /// caches without waiting for `REST_AFTER` or hitting `STALE_BYTES`.
    #[doc(hidden)]
    pub fn trim_after_view_close(&mut self) -> bool {
        self.zoom_masks.clear();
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
        self.last_plain_hit = None;
        self.layouts.clear_ephemeral();
        if clear_probe_and_pool {
            self.layouts.clear_hints();
            self.layouts.clear_recycled();
            self.paragraphs.clear_ghost();
            self.incremental_edit.clear();
            self.stream_append.clear();
        }
        let layouts_before = self.layouts.len();
        if self.generation > 0 {
            // `end_commit` moved the generation on after the last commit.
            let g = self.generation.wrapping_sub(1);
            match mode {
                TrimMode::IdleRest => {
                    self.layouts.retain_broken(
                        &self.shape_index,
                        |_, e| e.used == g || Rc::strong_count(&e.value) > 1,
                    );
                    if self.layouts.len() < layouts_before {
                        self.shape_index.mark_untracked();
                    }
                    self.paragraphs
                        .retain(|_, e| e.used == g || Rc::strong_count(&e.value) > 1);
                    self.elisions
                        .retain(|_, e| e.used == g || Rc::strong_count(&e.value.layout) > 1);
                    self.runs
                        .retain(|_, e| e.used == g || Rc::strong_count(&e.value) > 1);
                }
                TrimMode::IdleRestHeldOnly => {
                    self.layouts
                        .retain_broken(&self.shape_index, |_, e| Rc::strong_count(&e.value) > 1);
                    if self.layouts.len() < layouts_before {
                        self.shape_index.mark_untracked();
                    }
                    self.paragraphs.retain(|_, e| Rc::strong_count(&e.value) > 1);
                    self.elisions
                        .retain(|_, e| Rc::strong_count(&e.value.layout) > 1);
                    self.runs.retain(|_, e| Rc::strong_count(&e.value) > 1);
                }
                TrimMode::LocalMeasurer => {
                    self.layouts.retain_broken(
                        &self.shape_index,
                        |_, e| e.used == g || Rc::strong_count(&e.value) > 1,
                    );
                    if self.layouts.len() < layouts_before {
                        self.shape_index.mark_untracked();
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
                    if let Some(last) = self.last_paragraphs.take() {
                        self.retire_paragraph_layout(last);
                    }
                    evict_shared_slru(
                        &mut self.layouts,
                        &mut self.paragraphs,
                        &mut self.shape_index,
                        g,
                        shared_budget,
                        Some(TRIM_MAX_AGE_COMMITS),
                        recycle,
                        &mut self.slru_scratch,
                    );
                    evict_stale_to(
                        &mut self.elisions,
                        g,
                        elision_budget,
                        TRIM_MAX_AGE_COMMITS,
                        &mut self.slru_scratch,
                        |e| e.used == g || Rc::strong_count(&e.value.layout) > 1,
                    );
                    evict_stale_to(
                        &mut self.runs,
                        g,
                        run_budget,
                        TRIM_MAX_AGE_COMMITS,
                        &mut self.slru_scratch,
                        |e| e.used == g || Rc::strong_count(&e.value) > 1,
                    );
                }
                #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
                TrimMode::ActiveSoft | TrimMode::ColdTrim => {
                    self.layouts.retain_broken(
                        &self.shape_index,
                        |_, e| e.used == g || Rc::strong_count(&e.value) > 1,
                    );
                    if self.layouts.len() < layouts_before {
                        self.shape_index.mark_untracked();
                    }
                    self.paragraphs.retain_evicting(
                        &mut self.layouts,
                        false,
                        |_, e| e.used == g || Rc::strong_count(&e.value) > 1,
                    );
                    self.elisions
                        .retain(|_, e| e.used == g || Rc::strong_count(&e.value.layout) > 1);
                    self.runs
                        .retain(|_, e| e.used == g || Rc::strong_count(&e.value) > 1);
                }
            }
        }
        match mode {
            TrimMode::IdleRest | TrimMode::IdleRestHeldOnly | TrimMode::LocalMeasurer => {
                self.grid_layouts.trim_idle();
                self.layouts.clear_culled_shapes();
            }
            TrimMode::ColdTrim => {
                self.grid_layouts.trim_cold();
                self.layouts.clear_culled_shapes();
            }
            TrimMode::ActiveSoft => {
                self.grid_layouts.trim_active_soft();
                self.layouts.trim_culled_shapes(CULLED_SHAPE_ACTIVE_SOFT_BYTES);
            }
        }
        let keep_live_aux = mode == TrimMode::ActiveSoft;
        self.tabular.trim(keep_live_aux);
        fn shrink_cache<T>(c: &mut Cache<T>, floor: usize) {
            let cap = c.len().saturating_add(c.len() >> 2).max(floor);
            if c.capacity() > crate::hash_usable_cap(cap) {
                c.shrink_to(cap);
            }
        }
        if self.layouts.len() < layouts_before
            || self.shape_index.evict_debt() > 0
            || self.shape_index.is_untracked()
        {
            retain_shapes(&mut self.shape_index, &self.layouts);
        }
        self.superseded.clear();
        if let Some(last) = self.last_paragraphs.take() {
            self.retire_paragraph_layout(last);
        }
        if matches!(
            mode,
            TrimMode::IdleRest | TrimMode::IdleRestHeldOnly | TrimMode::LocalMeasurer
        ) {
            self.layouts.flush_retired();
        }
        self.last_diff = None;
        self.line_scan = None;
        if mode == TrimMode::IdleRest {
            self.paragraphs.trim_idle_unpinned();
        }
        if idle_rest {
            self.paragraphs.trim_idle_wrap_caches();
        }
        if matches!(mode, TrimMode::IdleRest | TrimMode::IdleRestHeldOnly | TrimMode::ColdTrim) {
            self.layouts.clear_l1();
        }
        if matches!(
            mode,
            TrimMode::IdleRest
                | TrimMode::IdleRestHeldOnly
                | TrimMode::ColdTrim
                | TrimMode::LocalMeasurer
        ) {
            self.layouts.drop_prob_ring();
            self.paragraphs.drop_prob_ring();
            self.elisions.drop_prob_ring();
            self.runs.drop_prob_ring();
            self.layouts.trim_evict_scratch(0);
            self.paragraphs.trim_evict_scratch(0);
            self.slru_scratch.trim(0);
        } else {
            self.layouts.trim_evict_scratch(64);
            self.paragraphs.trim_evict_scratch(64);
            self.slru_scratch.trim(64);
        }
        shrink_cache(&mut self.layouts, 64);
        shrink_cache(&mut self.paragraphs, 32);
        shrink_cache(&mut self.elisions, 32);
        shrink_cache(&mut self.runs, 32);
        self.shape_index.shrink_to_floor(64);
        if self.ascii.len() > 64 {
            self.ascii.clear();
        }
        shrink_map(&mut self.ascii, 32);
        if self.font_state.primary_traks.len() > 64 {
            self.font_state.primary_traks.clear();
        }
        shrink_map(&mut self.font_state.primary_traks, 32);
        if self.font_state.primary_axes.len() > 64 {
            self.font_state.primary_axes.clear();
        }
        shrink_map(&mut self.font_state.primary_axes, 32);
        if self.font_state.primary_extents.len() > 64 {
            self.font_state.primary_extents.clear();
        }
        shrink_map(&mut self.font_state.primary_extents, 32);
        if self.font_state.primary_family_features.len() > 64 {
            self.font_state.primary_family_features.clear();
        }
        shrink_map(&mut self.font_state.primary_family_features, 32);
        if self.font_state.family_feature_blobs.len() > 64 {
            self.font_state.family_feature_blobs.clear();
        }
        shrink_map(&mut self.font_state.family_feature_blobs, 32);
        if self.superseded.capacity() > 64 {
            self.superseded.shrink_to(0);
        }
        #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
        if !matches!(mode, TrimMode::ActiveSoft | TrimMode::ColdTrim) || self.engine_scratch.is_oversized() {
            self.engine_scratch.reset();
        }
        #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
        {
            self.engine_scratch.reset();
        }
        self.cluster_scratch.clear();
        self.raster.ink_spans.clear();
        self.coords_scratch.clear();
        shrink_vec(&mut self.cluster_scratch, 64);
        shrink_vec(&mut self.raster.ink_spans, 64);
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
        if idle_rest && self.raster.color_bytes > crate::atlas::COLOR_GLYPH_IDLE_BUDGET {
            self.evict_unused_color_glyphs(true);
        }
        shrink_map(&mut self.raster.color_glyphs, 16);
        shrink_vec(&mut self.raster.color_pixels, 16);
        shrink_vec(&mut self.raster.color_used, 16);
        self.trim_masks(idle_rest);
        self.raster.paths.trim();
        crate::outline::trim_thread_scratch(idle_rest);
        if idle_rest {
            crate::measure::ink::clear_cache();
            crate::atlas::baseline_cal::clear_cache();
            crate::layout::decorations::skip_ink::clear_cache();
            crate::icon::shrink_idle_scratch();
            crate::raster::effects::shrink_idle_scratch();
            crate::raster::synthetic_bold::shrink_idle_scratch();
        }
        self.raster.windows.trim(idle_rest);
        self.raster.apple.trim();
        self.family_stacks.clear();
        self.font_state.active_ids.clear();
        self.raster.color_icons.trim_with_mode(keep_held);
        self.raster.animated_icons.trim(keep_held);
        self.raster.dynamic_icons.trim();
        if idle_rest {
            self.feature_cache.clear();
            self.raster.color_faces.clear();
            self.raster.hvgl_faces.clear();
            if !self.font_state.isolated {
                crate::fonts::system_fonts::rest_platform();
            }
        }
        if !self.font_state.isolated {
            crate::fonts::system_fonts::blobs::trim_idle();
        }
        self.sync_fonts_gauge();
        self.shape_index.reset_kept_touch();
        if trim_measurer {
            crate::measure::rest();
        }
        if clear_probe_and_pool {
            crate::engine::breaker::glyph_pool::clear();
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
        rune_core::tls::thread_local! { static PASS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) }; }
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
        let held = |e: &Entry<Rc<BrokenParagraph>>| Rc::strong_count(&e.value) > 1;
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
        rune_core::sort::small_sort_unstable_by(&mut loose, |a, b| b.0.cmp(&a.0).then(b.2.cmp(&a.2)).is_lt());
        for (_, k, cost) in loose {
            if total <= budget {
                break;
            }
            self.layouts.remove_recycling(
                &k,
                &mut self.shape_index,
                );
            total -= cost;
        }
        if self.shape_index.evict_debt() >= SHAPES_RETAIN_DEBT {
            retain_shapes(&mut self.shape_index, &self.layouts);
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
    pub fn layout_live(&mut self, text: &str, style: TextStyle, scale: f32) -> Rc<BrokenParagraph> {
        let key = shape_key(text, &[], style, scale, false, &[]);
        let cached = self.layouts.contains_key(&key);
        let prev_shape = self.shape_index.get(&key).copied();
        let layout = self.layout_rich(text, &[], style, scale, None);
        if !cached {
            self.layouts.remove(&key);
            match prev_shape {
                Some(prev) if self.layouts.contains_key(&prev) => {
                    self.shape_index.insert(key, prev);
                }
                _ => {
                    self.shape_index.remove(&key);
                }
            }
        }
        if layout.cache_shape_key.get() != 0 {
            if Rc::strong_count(&layout) == 1 {
                layout.cache_shape_key.set(0);
            } else {
                return Rc::new(BrokenParagraph::clone(&layout));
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
        self.layouts.touch_where(g, |v, used, promoted| {
            (promoted && in_window(used)) || Rc::strong_count(v) > 1
        });
        self.paragraphs.touch_where(g, |v, used, promoted| {
            (promoted && in_window(used)) || Rc::strong_count(v) > 1
        });
        self.elisions.touch_where(g, |v, used, promoted| {
            (promoted && in_window(used)) || Rc::strong_count(&v.layout) > 1
        });
        self.runs.touch_where(g, |v, used, promoted| {
            (promoted && in_window(used)) || Rc::strong_count(v) > 1
        });
        self.shape_index.mark_kept_touch_fresh(g);
    }

    fn flush_pending_kept_touch(&mut self) {
        if let Some((last_gen, pending_g)) = self.shape_index.take_pending_kept_touch() {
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
        let prob_tracked = (!self.layouts.has_probationary() || !self.layouts.prob_ring_overflow())
            && (!self.paragraphs.has_probationary() || !self.paragraphs.prob_ring_overflow());
        if prob_tracked
            && self.elisions.len() == 0
            && self.runs.len() == 0
            && self
                .layouts
                .heap_bytes()
                .saturating_add(self.paragraphs.heap_bytes())
                <= (STALE_BYTES * 3) / 4
            && self
                .layouts
                .prob_bytes()
                .saturating_add(self.paragraphs.prob_bytes())
                <= PROB_STALE_BYTES as u64
            && self
                .shape_index
                .try_defer_kept_touch(g, KEPT_TOUCH_DEFER_MAX_COMMITS)
        {
            if self.layouts.has_probationary() {
                self.layouts.touch_pinned_prob(g);
            }
            if self.paragraphs.has_probationary() {
                self.paragraphs.touch_pinned_prob(g);
            }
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
