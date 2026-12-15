//! The outline store: every glyph outline the GPU draws, in one texture of `[u32; 4]` texels
//! the renderer uploads by rows (`Renderer::prepare`), with CoreGraphics' hint transforms
//! beside them. It only grows within a frame; past its budget it empties at the next frame.

use std::collections::HashMap;
use std::sync::OnceLock;

use rune_core::shape::{DiagramPathSpec, DiagramPathTransform, PathBudget, PathFallbackReason};

use super::build::Built;
use super::diagram::{
    DEFAULT_MAX_DIAGRAM_STORE_TEXELS, DiagramPathCache, DiagramPathResolution,
    ResolvedAnalyticPath, check_compiled_budget, compile_diagram_path_with_scale,
};

struct DiagramCacheHooks {
    trim_unused_for: fn(&mut DiagramPathCache, u64),
    release: fn(&mut DiagramPathCache),
    clear_residents: fn(&mut DiagramPathCache),
}

static DIAGRAM_CACHE_HOOK: OnceLock<DiagramCacheHooks> = OnceLock::new();

#[inline]
fn register_diagram_cache_hooks() {
    if DIAGRAM_CACHE_HOOK.get().is_some() {
        return;
    }
    register_diagram_cache_hooks_cold();
}

#[cold]
#[inline(never)]
fn register_diagram_cache_hooks_cold() {
    DIAGRAM_CACHE_HOOK
        .set(DiagramCacheHooks {
            trim_unused_for: DiagramPathCache::trim_unused_for,
            release: DiagramPathCache::release,
            clear_residents: DiagramPathCache::clear_residents,
        })
        .ok();
}

mod backing;
pub use backing::OutlineBacking;
use backing::push_texels;

#[cfg(test)]
#[path = "store_tests.rs"]
mod store_tests;

pub(super) static OUTLINE_GAUGE: procwatch::Gauge = procwatch::Gauge::heap("rune.text.outline");

/// Texels per row of the store's texture.
#[doc(hidden)]
pub const WIDTH: u32 = 1024;
/// Rows the store may fill (32 MiB of texels) before it starts again.
#[cfg(not(target_arch = "wasm32"))]
const MAX_ROWS: u32 = 2048;
/// Rows the store may fill on `wasm32` (512 rows = 8 MiB of texels) before it starts again.
#[cfg(target_arch = "wasm32")]
const MAX_ROWS: u32 = 512;
/// Minimum bounded growth headroom (4 rows = 64 KiB) and maximum cap (64 rows = 1 MiB)
/// so `texels` grows logarithmically without 2× geometric over-allocation.
const OUTLINE_GROW_ROWS: usize = 4;
const OUTLINE_MAX_GROW_ROWS: usize = 64;
/// Hard cap on entries in `OutlineStore::glyphs` (both outlined glyphs and cached `None` misses).
#[cfg(not(target_arch = "wasm32"))]
const MAX_GLYPHS: usize = 32_768;
/// Hard cap on entries in `OutlineStore::glyphs` on `wasm32`.
#[cfg(target_arch = "wasm32")]
const MAX_GLYPHS: usize = 12_288;
/// Cap on cached `None` (empty/failed) entries before pruning them in place without invalidating
/// live GPU outline records.
const MAX_EMPTY_GLYPHS: usize = 8_192;

/// A glyph outline: font, face index, glyph, variation coordinates, synthetic oblique, and the
/// ppem its TrueType hints ran at (f32 bits; 0 for the design outline).
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct Key {
    pub font: u64,
    pub index: u32,
    pub glyph: u32,
    pub coords: u64,
    pub skew: u8,
    pub hinted: u64,
}

/// Where a glyph's record starts, its ink box in font units (x0, y0, x1, y1, y up) and the
/// font's units per em.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Glyph {
    pub record: u32,
    pub bbox: [f32; 4],
    pub upem: f32,
}

/// What the renderer can do with outlines: its shader machine (render/variant.rs) as text sees
/// it, set at each upload, or `MasksOnly` when the CPU painter fills queued atlas masks.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Support {
    /// No renderer has said: its shader may still become one that draws outlines.
    #[default]
    Untried,
    /// The renderer fills queued outline masks in batch (`cpu_boot::fill_masks`) and samples
    /// cached atlas masks for both resting and moving text instead of emitting per-pixel
    /// `Emit::Outline` primitives.
    MasksOnly,
    /// The renderer draws outline glyphs directly and fills queued outline masks.
    Drawn,
    /// It can't: text draws from the atlas alone.
    Unavailable,
}

impl Support {
    /// Whether moving text may emit per-pixel `Emit::Outline` primitives (the GPU Windfoil
    /// shader is built, or untried so it may still adopt one).
    #[inline]
    pub const fn draws_outlines(self) -> bool {
        matches!(self, Self::Untried | Self::Drawn)
    }

    /// Whether resting outline glyphs queue fills for a batch mask filler (GPU `atlas_fill` or
    /// CPU `cpu_boot::fill_masks`) rather than filling one by one on the layout thread.
    #[inline]
    pub const fn queues_fills(self) -> bool {
        matches!(self, Self::MasksOnly | Self::Drawn)
    }
}

/// What [`OutlineStore::glyph`] found.
pub(crate) enum Found {
    Outline(Glyph),
    /// The glyph draws nothing (a space).
    Empty,
    /// No room this frame: draw it another way.
    Full,
}

#[doc(hidden)]
pub struct OutlineStore {
    /// Backing mode (`Cpu` retains the full texel shadow; `Gpu` retains only the pending tail).
    backing: OutlineBacking,
    /// Whole rows of texels in `Cpu` mode, or only the pending tail starting at `texel_base` in
    /// `Gpu` mode. Texel 0 stays unused, so record 0 means none.
    texels: Vec<[u32; 4]>,
    /// Logical texel index corresponding to `texels[0]` (always `0` in `Cpu` mode or before the
    /// first GPU upload drain; equals the uploaded prefix length once `Gpu` mode drops CPU texels).
    texel_base: usize,
    used: usize,
    glyphs: HashMap<Key, Option<Glyph>, std::hash::BuildHasherDefault<rune_motion::Fx>>,
    /// Number of `None` entries currently cached in `glyphs`.
    empty_glyphs: usize,
    hints: rune_core::HashMap<[u32; 11], u32>,
    /// Texel span `[start, end)` changed since the last upload.
    dirty_texels: Option<(usize, usize)>,
    /// A record didn't fit: start again at the next frame.
    full: bool,
    support: Support,
    /// Rows the device's texture can hold: `MAX_ROWS` or its largest texture side, if smaller.
    max_rows: u32,
    /// Monotonic reset epoch bumped whenever `texels` is cleared (`begin_frame` / `release`).
    generation: u64,
    /// Diagram texels uploaded in the current `generation` (bounded by `max_diagram_texels`).
    diagram_texels_used: usize,
    /// Hard per-generation ceiling on diagram texels inside `texels` (default 2 MiB).
    max_diagram_texels: usize,
    /// Bounded LRU cache, current-generation residency table and negative rejection cache.
    diagrams: DiagramPathCache,
    gauge: procwatch::Lease,
}

impl Default for OutlineStore {
    fn default() -> Self {
        // Grown lazily on first `push` so measure-only and non-outline text systems allocate 0 B.
        Self::empty()
    }
}

impl OutlineStore {
    /// Rows the GPU outline texture starts at and shrinks back to when settled (64 KiB).
    #[doc(hidden)]
    pub const MIN_ROWS: u32 = 4;
    /// Active soft ceiling (256 rows = 4 MiB) enforced on unpinned frame boundaries so the store
    /// never drifts toward [`MAX_ROWS`] (32 MiB) across long sessions while still permitting
    /// single-frame bursts and pinned text flights up to [`MAX_ROWS`].
    pub(crate) const ACTIVE_SOFT_ROWS: u32 = 256;

    /// An unallocated placeholder store, for [`crate::TextSystem::empty`].
    pub(crate) fn empty() -> Self {
        OutlineStore {
            backing: OutlineBacking::Cpu,
            texels: Vec::new(),
            texel_base: 0,
            used: 0,
            glyphs: Default::default(),
            empty_glyphs: 0,
            hints: Default::default(),
            dirty_texels: None,
            full: false,
            support: Support::Untried,
            max_rows: MAX_ROWS,
            generation: 0,
            diagram_texels_used: 0,
            max_diagram_texels: DEFAULT_MAX_DIAGRAM_STORE_TEXELS,
            diagrams: DiagramPathCache::default(),
            gauge: procwatch::Lease::empty(&OUTLINE_GAUGE),
        }
    }

    #[inline]
    fn sync_gauge(&mut self) {
        self.gauge.set(self.cpu_heap_bytes());
    }

    fn prune_empty_glyphs(&mut self) {
        if self.empty_glyphs > 0 {
            self.glyphs.retain(|_, v| v.is_some());
            self.empty_glyphs = 0;
        }
    }

    /// The record of `key`, built by `build` the first time it's asked for.
    #[allow(dead_code)] pub(crate) fn glyph(&mut self, key: Key, build: impl FnOnce() -> Option<Built>) -> Found {
        if let Some(g) = self.glyphs.get(&key) {
            return g.map_or(Found::Empty, Found::Outline);
        }
        let Some(built) = build() else {
            self.record_empty_glyph(key);
            return Found::Empty;
        };
        self.insert_glyph_texels(key, &built.texels, built.bbox, built.upem)
    }

    /// Like [`Self::glyph`], reusing `scratch` for extracted `[u32; 4]` texels so repeated
    /// re-extractions avoid temporary `Vec` ownership churn and clones.
    pub(crate) fn glyph_with(
        &mut self,
        key: Key,
        scratch: &mut Vec<[u32; 4]>,
        build: impl FnOnce(&mut Vec<[u32; 4]>) -> Option<super::ExtractedMeta>,
    ) -> Found {
        if let Some(g) = self.glyphs.get(&key) {
            return g.map_or(Found::Empty, Found::Outline);
        }
        let Some(meta) = build(scratch) else {
            self.record_empty_glyph(key);
            return Found::Empty;
        };
        self.insert_glyph_texels(key, scratch, meta.bbox, meta.upem)
    }

    /// Inserts an already-extracted `texels` slice under `key` without copying into a `Built`.
    pub(crate) fn insert_glyph_texels(
        &mut self,
        key: Key,
        texels: &[[u32; 4]],
        bbox: [f32; 4],
        upem: f32,
    ) -> Found {
        if self.glyphs.len() >= MAX_GLYPHS {
            self.prune_empty_glyphs();
            if self.glyphs.len() >= MAX_GLYPHS {
                self.full = true;
                return Found::Full;
            }
        }
        let Some(record) = self.push(texels, true) else { return Found::Full };
        let g = Glyph { record, bbox, upem };
        self.glyphs.insert(key, Some(g));
        self.sync_gauge();
        Found::Outline(g)
    }

    pub(super) fn record_empty_glyph(&mut self, key: Key) {
        if self.empty_glyphs >= MAX_EMPTY_GLYPHS || self.glyphs.len() >= MAX_GLYPHS {
            self.prune_empty_glyphs();
        }
        if self.glyphs.len() < MAX_GLYPHS {
            self.glyphs.insert(key, None);
            self.empty_glyphs += 1;
            self.sync_gauge();
        }
    }

    /// The record of a CoreGraphics hint transform (`HintTransform::values`), or 0 without room.
    pub(crate) fn hint(&mut self, values: [f64; 11]) -> u32 {
        self.push_hint_bits(values.map(|v| (v as f32).to_bits()))
    }

    /// Pushes raw f32-bit hint transform values, deduplicated by bit pattern, or 0 without room.
    pub(crate) fn push_hint_bits(&mut self, bits: [u32; 11]) -> u32 {
        if let Some(&at) = self.hints.get(&bits) {
            return at;
        }
        let texels = [
            [bits[0], bits[1], bits[2], bits[3]],
            [bits[4], bits[5], bits[6], bits[7]],
            [bits[8], bits[9], bits[10], 0],
        ];
        let Some(at) = self.push(&texels, false) else { return 0 };
        self.hints.insert(bits, at);
        self.sync_gauge();
        at
    }

    /// Appends `texels`, moving a glyph record's offsets (`relative`) to where it lands.
    fn push(&mut self, texels: &[[u32; 4]], relative: bool) -> Option<u32> {
        let record = push_texels(
            self.backing,
            &mut self.texels,
            &mut self.texel_base,
            &mut self.used,
            &mut self.dirty_texels,
            self.max_rows,
            texels,
            relative,
            0,
        );
        if record.is_none() {
            self.full = true;
        }
        self.sync_gauge();
        record
    }

    /// Texels still available inside `max_rows * WIDTH`.
    #[doc(hidden)]
    #[inline]
    pub fn remaining_texels(&self) -> usize {
        (self.max_rows as usize).saturating_mul(WIDTH as usize).saturating_sub(self.used.max(1))
    }

    /// Whether `needed_texels` fit while keeping at least `reserve_texels` free for glyph outlines.
    #[doc(hidden)]
    #[inline]
    pub fn has_headroom(&self, needed_texels: usize, reserve_texels: usize) -> bool {
        needed_texels.checked_add(reserve_texels).is_some_and(|total| total <= self.remaining_texels())
    }

    /// Monotonic generation bumped on every store reset or release.
    #[doc(hidden)]
    #[inline]
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Read-only access to the bounded diagram path geometry cache.
    #[doc(hidden)]
    #[inline]
    pub fn diagram_cache(&self) -> &DiagramPathCache {
        &self.diagrams
    }

    /// Mutable access to the bounded diagram path geometry cache.
    #[doc(hidden)]
    #[inline]
    pub fn diagram_cache_mut(&mut self) -> &mut DiagramPathCache {
        register_diagram_cache_hooks();
        &mut self.diagrams
    }

    /// Diagram texels uploaded into `OutlineStore` during the current generation.
    #[doc(hidden)]
    #[inline]
    pub fn diagram_texels_used(&self) -> usize {
        self.diagram_texels_used
    }

    /// Hard per-generation cap on diagram texels stored inside `OutlineStore`.
    #[doc(hidden)]
    #[inline]
    pub fn max_diagram_texels(&self) -> usize {
        self.max_diagram_texels
    }

    /// Updates the per-generation diagram texel ceiling inside `OutlineStore`.
    #[doc(hidden)]
    #[inline]
    pub fn set_max_diagram_texels(&mut self, limit: usize) {
        self.max_diagram_texels = limit;
    }

    /// Whether `needed_texels` fit within the per-generation diagram texel ceiling.
    #[doc(hidden)]
    #[inline]
    pub fn has_diagram_texel_budget(&self, needed_texels: usize) -> bool {
        self.diagram_texels_used
            .checked_add(needed_texels)
            .is_some_and(|total| total <= self.max_diagram_texels)
    }

    /// Resolves an opt-in diagram path against `transform`, `budget` and store headroom.
    ///
    /// Current-generation residency is checked separately from the compiled-texel CPU LRU so LRU
    /// eviction never re-uploads duplicate records. Cacheability, residency-table capacity, and
    /// the per-generation diagram texel cap are all checked **before** calling `push_texels`, and
    /// `self.full` is never set so diagram paths cannot evict live glyph outlines.
    #[doc(hidden)]
    pub fn resolve_diagram_path(
        &mut self,
        spec: &DiagramPathSpec,
        transform: DiagramPathTransform,
        budget: &PathBudget,
    ) -> DiagramPathResolution {
        register_diagram_cache_hooks();
        if self.support == Support::Unavailable {
            return DiagramPathResolution::Fallback(PathFallbackReason::OutlinesUnavailable);
        }
        let scale = match spec.classify_preflight(transform, budget) {
            Ok(scale) => scale,
            Err(reason) => return DiagramPathResolution::Fallback(reason),
        };
        let generation = self.generation;
        if let Some((record, bbox, stats)) = self.diagrams.lookup_resident(spec, generation) {
            if let Err(reason) = check_compiled_budget(stats, bbox, scale, budget) {
                return DiagramPathResolution::Fallback(reason);
            }
            return DiagramPathResolution::Analytic(ResolvedAnalyticPath {
                record,
                bbox,
                scale,
                stats,
            });
        }
        if let Some(reason) = self.diagrams.lookup_rejected(spec, budget) {
            return DiagramPathResolution::Fallback(reason);
        }
        let can_track = self.diagrams.can_track_resident(spec);
        let reupload = if let Some((texels, bbox, stats)) = self.diagrams.lookup_compiled(spec) {
            if let Err(reason) = check_compiled_budget(stats, bbox, scale, budget) {
                return DiagramPathResolution::Fallback(reason);
            }
            let needed = texels.len();
            if !can_track
                || self
                    .diagram_texels_used
                    .checked_add(needed)
                    .is_none_or(|total| total > self.max_diagram_texels)
            {
                return DiagramPathResolution::Fallback(PathFallbackReason::OutlineStoreCapacity);
            }
            let Some(record) = push_texels(
                self.backing,
                &mut self.texels,
                &mut self.texel_base,
                &mut self.used,
                &mut self.dirty_texels,
                self.max_rows,
                texels,
                true,
                budget.min_store_headroom_texels,
            ) else {
                return DiagramPathResolution::Fallback(PathFallbackReason::OutlineStoreCapacity);
            };
            self.sync_gauge();
            Some((record, needed, bbox, stats))
        } else {
            None
        };
        if let Some((record, needed, bbox, stats)) = reupload {
            self.diagram_texels_used = self.diagram_texels_used.saturating_add(needed);
            self.diagrams.record_resident(spec.clone(), generation, record, bbox, stats);
            return DiagramPathResolution::Analytic(ResolvedAnalyticPath {
                record,
                bbox,
                scale,
                stats,
            });
        }
        if !can_track
            || self.diagrams.max_entries() == 0
            || self.diagram_texels_used >= self.max_diagram_texels
        {
            return DiagramPathResolution::Fallback(PathFallbackReason::OutlineStoreCapacity);
        }
        self.diagrams.note_miss();
        let mut compiled = match compile_diagram_path_with_scale(spec, scale, budget) {
            Ok(compiled) => compiled,
            Err(reason) => {
                self.diagrams.insert_rejected(spec, reason, budget);
                return DiagramPathResolution::Fallback(reason);
            }
        };
        compiled.texels.shrink_to_fit();
        let needed = compiled.texels.len();
        if !self.diagrams.can_cache(spec, &compiled) || !self.has_diagram_texel_budget(needed) {
            return DiagramPathResolution::Fallback(PathFallbackReason::OutlineStoreCapacity);
        }
        let Some(record) = push_texels(
            self.backing,
            &mut self.texels,
            &mut self.texel_base,
            &mut self.used,
            &mut self.dirty_texels,
            self.max_rows,
            &compiled.texels,
            true,
            budget.min_store_headroom_texels,
        ) else {
            return DiagramPathResolution::Fallback(PathFallbackReason::OutlineStoreCapacity);
        };
        self.sync_gauge();
        self.diagram_texels_used = self.diagram_texels_used.saturating_add(needed);
        let (bbox, stats) = (compiled.bbox, compiled.stats);
        self.diagrams.insert_compiled_and_resident(spec.clone(), compiled, generation, record);
        DiagramPathResolution::Analytic(ResolvedAnalyticPath { record, bbox, scale, stats })
    }

    /// Looks up the glyph key that owns `record` (for rare on-demand CPU re-extraction).
    pub(crate) fn glyph_key_for_record(&self, record: u32) -> Option<Key> {
        self.glyphs.iter().find_map(|(&k, v)| v.filter(|g| g.record == record).map(|_| k))
    }

    /// Collects every distinct font blob ID still referenced by a live outline record.
    pub(crate) fn live_font_ids(&self, out: &mut rune_core::HashSet<u64>) {
        for (key, glyph) in &self.glyphs {
            if glyph.is_some() {
                out.insert(key.font);
            }
        }
    }

    /// Collects `(record -> Key)` mappings for every record in `wanted` in one pass over `glyphs`.
    pub(crate) fn collect_keys_for_records(
        &self,
        wanted: &rune_core::HashSet<u32>,
    ) -> rune_core::HashMap<u32, Key> {
        let mut out = rune_core::HashMap::with_capacity_and_hasher(wanted.len(), Default::default());
        for (&k, v) in &self.glyphs {
            if let Some(g) = v && wanted.contains(&g.record) {
                out.insert(g.record, k);
            }
        }
        out
    }

    /// Looks up the raw f32-bit hint transform values for `record`.
    pub(crate) fn hint_bits_for_record(&self, record: u32) -> Option<[u32; 11]> {
        self.hints.iter().find_map(|(&bits, &at)| (at == record).then_some(bits))
    }

    /// Whether live texels grew past [`Self::ACTIVE_SOFT_ROWS`] (4 MiB), signalling a GPU-backed
    /// [`crate::Atlas`] to promote settled fills into `Residency::GpuMask` and compact the store
    /// on an unpinned frame boundary without evicting warm masks.
    #[inline]
    pub(crate) fn exceeds_active_soft_rows(&self) -> bool {
        (self.used as u32).div_ceil(WIDTH) > Self::ACTIVE_SOFT_ROWS.min(self.max_rows)
    }

    /// Starts again when a record didn't fit last frame, unless glyphs drawn earlier must stay
    /// (`pinned`); whether it did. Records are valid until then.
    pub(crate) fn begin_frame(&mut self, pinned: bool) -> bool {
        if !self.full || pinned {
            return false;
        }
        self.full = false;
        if self.backing == OutlineBacking::Gpu {
            self.texels = Vec::new();
            self.texel_base = 0;
            self.used = 0;
            self.dirty_texels = None;
            self.sync_gauge();
        } else {
            self.used = usize::from(!self.texels.is_empty());
            self.texels.truncate((self.max_rows * WIDTH) as usize);
            self.clamp_dirty_to_rows();
        }
        self.glyphs.clear();
        self.empty_glyphs = 0;
        self.hints.clear();
        self.generation = self.generation.wrapping_add(1);
        self.diagram_texels_used = 0;
        if let Some(h) = DIAGRAM_CACHE_HOOK.get() {
            (h.clear_residents)(&mut self.diagrams);
        }
        self.sync_gauge();
        true
    }

    fn clamp_dirty_to_rows(&mut self) {
        let max_len = self.texel_base.saturating_add(self.texels.len());
        self.dirty_texels = self.dirty_texels.and_then(|(start, end)| {
            let start = start.max(self.texel_base);
            let end = end.min(max_len);
            (end > start).then_some((start, end))
        });
    }

    /// Shrinks `texels` spare capacity down to active rows and trims lookup tables at rest
    /// without discarding any live outline record or pending dirty texel.
    pub(crate) fn trim_unused(&mut self) {
        self.clamp_dirty_to_rows();
        if self.backing == OutlineBacking::Gpu {
            if self.dirty_texels.is_none() {
                if self.texels.capacity() > 0 {
                    self.texels = Vec::new();
                    self.texel_base = self.used;
                }
            } else if self.texels.capacity() > self.texels.len().saturating_add(WIDTH as usize) {
                self.texels.shrink_to_fit();
            }
        } else {
            let dirty_end = self.dirty_texels.map_or(0, |(_, end)| end);
            if self.used <= 1 && dirty_end == 0 {
                if self.texels.capacity() > 0 {
                    self.texels = Vec::new();
                    self.used = 0;
                }
            } else {
                let used_rows = (self.used.max(dirty_end) as u32).div_ceil(WIDTH);
                let target_len = used_rows as usize * WIDTH as usize;
                if self.texels.len() > target_len {
                    self.texels.truncate(target_len);
                }
                if self.texels.capacity() > target_len.saturating_add(OUTLINE_GROW_ROWS * WIDTH as usize) {
                    self.texels.shrink_to(target_len);
                }
            }
        }
        let glyphs_cap = self.glyphs.len().saturating_mul(2).max(64);
        if self.glyphs.capacity() > glyphs_cap {
            self.glyphs.shrink_to(glyphs_cap);
        }
        let hints_cap = self.hints.len().saturating_mul(2).max(16);
        if self.hints.capacity() > hints_cap {
            self.hints.shrink_to(hints_cap);
        }
        if let Some(h) = DIAGRAM_CACHE_HOOK.get() {
            (h.trim_unused_for)(&mut self.diagrams, self.generation);
        }
        self.sync_gauge();
    }

    /// Releases every outline record and frees its backing storage, keeping the renderer's
    /// [`Support`] and row limit.
    pub(crate) fn release(&mut self) {
        self.release_inner(true);
    }

    /// Like [`Self::release`], preserving [`OutlineBacking`] and the compiled design-space
    /// diagram LRU so live GPU windows purge stale-scale records without falling back to flat CPU
    /// texel retention.
    pub(crate) fn release_keeping_backing(&mut self) {
        self.release_inner(false);
    }

    fn release_inner(&mut self, reset_backing: bool) {
        if reset_backing {
            self.backing = OutlineBacking::Cpu;
        }
        self.texels = Vec::new();
        self.texel_base = 0;
        self.used = 0;
        self.glyphs = Default::default();
        self.empty_glyphs = 0;
        self.hints = Default::default();
        self.dirty_texels = None;
        self.full = false;
        self.generation = self.generation.wrapping_add(1);
        self.diagram_texels_used = 0;
        if let Some(h) = DIAGRAM_CACHE_HOOK.get() {
            if reset_backing {
                (h.release)(&mut self.diagrams);
            } else {
                (h.clear_residents)(&mut self.diagrams);
            }
        }
        self.sync_gauge();
    }

    /// The texels records fill so far (texel 0 included), when retained on CPU (`&[]` once
    /// [`OutlineBacking::Gpu`] has dropped the uploaded prefix).
    #[doc(hidden)]
    pub fn used_texels(&self) -> &[[u32; 4]] {
        if self.texel_base == 0 { &self.texels[..self.used.min(self.texels.len())] } else { &[] }
    }

    /// A store holding `texels` (a recording's `used_texels`) and nothing else.
    #[doc(hidden)]
    pub fn from_texels(texels: Vec<[u32; 4]>) -> OutlineStore {
        let len = texels.len();
        let mut store = OutlineStore {
            used: len,
            dirty_texels: (len > 0).then_some((0, len)),
            texels,
            ..OutlineStore::default()
        };
        store.sync_gauge();
        store
    }

    /// Texel `i`, zero past the end or when dropped in [`OutlineBacking::Gpu`].
    #[doc(hidden)]
    pub fn texel(&self, i: u32) -> [u32; 4] {
        (i as usize)
            .checked_sub(self.texel_base)
            .and_then(|rel| self.texels.get(rel))
            .copied()
            .unwrap_or_default()
    }

    /// Whether any glyph has been drawn from its outline.
    #[doc(hidden)]
    pub fn has_records(&self) -> bool { self.used > 1 }

    #[doc(hidden)]
    pub fn support(&self) -> Support { self.support }

    #[doc(hidden)]
    pub fn set_support(&mut self, support: Support) {
        self.support = support;
        crate::raster::support::note_outlines(support);
    }

    /// Holds the store to `rows` rows (a device's largest texture side). Records past it already
    /// made start again at the next frame.
    #[doc(hidden)]
    pub fn limit_rows(&mut self, rows: u32) {
        self.max_rows = rows.clamp(1, MAX_ROWS);
        if self.used > (self.max_rows * WIDTH) as usize { self.full = true; }
    }

    /// Rows the texture needs (rounding up any partial last row from `from_texels`).
    #[doc(hidden)]
    pub fn rows(&self) -> u32 {
        let total = self.used.max(self.texel_base.saturating_add(self.texels.len()));
        (total as u32).div_ceil(WIDTH)
    }

    /// CPU heap residency `(allocated_bytes, used_bytes, pinned_bytes, evictable_bytes)` for the
    /// outline texel store, matching [`OutlineBacking::Gpu`] tail-drop and [`Self::trim_unused`].
    pub fn cpu_residency_bytes(&self) -> (u64, u64, u64, u64) {
        let elem = std::mem::size_of::<[u32; 4]>() as u64;
        let allocated = (self.texels.capacity() as u64).saturating_mul(elem);
        if allocated == 0 {
            return (0, 0, 0, 0);
        }
        let cpu_live = self.used.saturating_sub(self.texel_base).min(self.texels.len());
        let used = (cpu_live as u64).saturating_mul(elem).min(allocated);
        let evictable = if self.backing == OutlineBacking::Gpu {
            if self.dirty_texels.is_none() {
                allocated
            } else if self.texels.capacity() > self.texels.len().saturating_add(WIDTH as usize) {
                allocated.saturating_sub((self.texels.len() as u64).saturating_mul(elem))
            } else {
                0
            }
        } else {
            let dirty_end = self.dirty_texels.map_or(0, |(_, end)| end);
            if self.used <= 1 && dirty_end == 0 {
                allocated
            } else {
                let used_rows = (self.used.max(dirty_end) as u32).div_ceil(WIDTH);
                let target_len = used_rows as usize * WIDTH as usize;
                let keep_cap = target_len.saturating_add(OUTLINE_GROW_ROWS * WIDTH as usize);
                if self.texels.capacity() > keep_cap {
                    allocated.saturating_sub((target_len as u64).saturating_mul(elem))
                } else {
                    0
                }
            }
        };
        (allocated, used, allocated.saturating_sub(evictable), evictable)
    }

    /// Whether any newly appended outline texels have not yet been uploaded to the GPU.
    #[doc(hidden)]
    #[inline]
    pub fn has_dirty_texels(&self) -> bool {
        self.dirty_texels.is_some()
    }

    /// Advances the outline generation counter (used when settled GPU-only masks are invalidated
    /// after the outline store was already released).
    #[inline]
    pub(crate) fn bump_generation(&mut self) {
        self.generation = self.generation.wrapping_add(1);
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn glyph_entries(&self) -> usize {
        self.glyphs.len()
    }

    #[cfg(all(test, not(target_arch = "wasm32")))]
    #[inline]
    pub(crate) fn hint_entries(&self) -> usize {
        self.hints.len()
    }

    /// Discards pending dirty tracking without uploading (used when rows exceed a device limit).
    #[doc(hidden)]
    pub fn clear_dirty(&mut self) {
        self.dirty_texels = None;
    }

}
