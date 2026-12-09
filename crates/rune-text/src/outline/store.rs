//! The outline store: every glyph outline the GPU draws, in one texture of `[u32; 4]` texels
//! the renderer uploads by rows (`Renderer::prepare`), with CoreGraphics' hint transforms
//! beside them. It only grows within a frame; past its budget it empties at the next frame.

use std::collections::HashMap;

use rune_core::shape::{DiagramPathSpec, DiagramPathTransform, PathBudget, PathFallbackReason};

use super::build::Built;
use super::diagram::{
    DEFAULT_MAX_DIAGRAM_STORE_TEXELS, DiagramPathCache, DiagramPathResolution,
    ResolvedAnalyticPath, check_compiled_budget, compile_diagram_path_with_scale,
};

#[cfg(test)]
#[path = "store_tests.rs"]
mod store_tests;

static OUTLINE_GAUGE: procwatch::Gauge = procwatch::Gauge::heap("rune.text.outline");

/// Texels per row of the store's texture.
#[doc(hidden)]
pub const WIDTH: u32 = 1024;
/// Rows the store may fill (32 MiB of texels) before it starts again.
const MAX_ROWS: u32 = 2048;
/// Minimum bounded growth headroom (4 rows = 64 KiB) and maximum cap (64 rows = 1 MiB)
/// so `texels` grows logarithmically without 2× geometric over-allocation.
const OUTLINE_GROW_ROWS: usize = 4;
const OUTLINE_MAX_GROW_ROWS: usize = 64;
/// Hard cap on entries in `OutlineStore::glyphs` (both outlined glyphs and cached `None` misses).
const MAX_GLYPHS: usize = 32_768;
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
/// it, set at each upload.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Support {
    /// No renderer has said: its shader may still become one that draws outlines.
    #[default]
    Untried,
    /// The renderer draws outline glyphs.
    Drawn,
    /// It can't: text draws from the atlas alone.
    Unavailable,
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
    /// Whole rows of texels; `used` of them hold records. Texel 0 stays unused, so record 0
    /// means none.
    texels: Vec<[u32; 4]>,
    used: usize,
    glyphs: HashMap<Key, Option<Glyph>, std::hash::BuildHasherDefault<rune_motion::Fx>>,
    /// Number of `None` entries currently cached in `glyphs`.
    empty_glyphs: usize,
    hints: HashMap<[u32; 11], u32>,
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
    /// An unallocated placeholder store, for [`crate::TextSystem::empty`].
    pub(crate) fn empty() -> Self {
        OutlineStore {
            texels: Vec::new(),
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
        self.gauge.set(self.texels.capacity().saturating_mul(std::mem::size_of::<[u32; 4]>()));
    }

    fn prune_empty_glyphs(&mut self) {
        if self.empty_glyphs > 0 {
            self.glyphs.retain(|_, v| v.is_some());
            self.empty_glyphs = 0;
        }
    }

    /// The record of `key`, built by `build` the first time it's asked for.
    pub(crate) fn glyph(&mut self, key: Key, build: impl FnOnce() -> Option<Built>) -> Found {
        if let Some(g) = self.glyphs.get(&key) {
            return g.map_or(Found::Empty, Found::Outline);
        }
        let Some(built) = build() else {
            if self.empty_glyphs >= MAX_EMPTY_GLYPHS || self.glyphs.len() >= MAX_GLYPHS {
                self.prune_empty_glyphs();
            }
            if self.glyphs.len() < MAX_GLYPHS {
                self.glyphs.insert(key, None);
                self.empty_glyphs += 1;
            }
            return Found::Empty;
        };
        if self.glyphs.len() >= MAX_GLYPHS {
            self.prune_empty_glyphs();
            if self.glyphs.len() >= MAX_GLYPHS {
                self.full = true;
                return Found::Full;
            }
        }
        let Some(record) = self.push(&built.texels, true) else { return Found::Full };
        let g = Glyph { record, bbox: built.bbox, upem: built.upem };
        self.glyphs.insert(key, Some(g));
        Found::Outline(g)
    }

    /// The record of a CoreGraphics hint transform (`HintTransform::values`), or 0 without room.
    pub(crate) fn hint(&mut self, values: [f64; 11]) -> u32 {
        let bits = values.map(|v| (v as f32).to_bits());
        if let Some(&at) = self.hints.get(&bits) {
            return at;
        }
        let texels = [[bits[0], bits[1], bits[2], bits[3]], [bits[4], bits[5], bits[6], bits[7]], [bits[8], bits[9], bits[10], 0]];
        let Some(at) = self.push(&texels, false) else { return 0 };
        self.hints.insert(bits, at);
        at
    }

    /// Appends `texels`, moving a glyph record's offsets (`relative`) to where it lands.
    fn push(&mut self, texels: &[[u32; 4]], relative: bool) -> Option<u32> {
        let record = push_texels(
            &mut self.texels,
            &mut self.used,
            &mut self.dirty_texels,
            &mut self.gauge,
            self.max_rows,
            texels,
            relative,
            0,
        );
        if record.is_none() {
            self.full = true;
        }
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
                &mut self.texels,
                &mut self.used,
                &mut self.dirty_texels,
                &mut self.gauge,
                self.max_rows,
                texels,
                true,
                budget.min_store_headroom_texels,
            ) else {
                return DiagramPathResolution::Fallback(PathFallbackReason::OutlineStoreCapacity);
            };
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
            &mut self.texels,
            &mut self.used,
            &mut self.dirty_texels,
            &mut self.gauge,
            self.max_rows,
            &compiled.texels,
            true,
            budget.min_store_headroom_texels,
        ) else {
            return DiagramPathResolution::Fallback(PathFallbackReason::OutlineStoreCapacity);
        };
        self.diagram_texels_used = self.diagram_texels_used.saturating_add(needed);
        let (bbox, stats) = (compiled.bbox, compiled.stats);
        self.diagrams.insert_compiled_and_resident(spec.clone(), compiled, generation, record);
        DiagramPathResolution::Analytic(ResolvedAnalyticPath { record, bbox, scale, stats })
    }

    /// Starts again when a record didn't fit last frame, unless glyphs drawn earlier must stay
    /// (`pinned`); whether it did. Records are valid until then.
    pub(crate) fn begin_frame(&mut self, pinned: bool) -> bool {
        if !self.full || pinned {
            return false;
        }
        self.full = false;
        self.used = usize::from(!self.texels.is_empty());
        self.texels.truncate((self.max_rows * WIDTH) as usize);
        self.clamp_dirty_to_rows();
        self.glyphs.clear();
        self.empty_glyphs = 0;
        self.hints.clear();
        self.generation = self.generation.wrapping_add(1);
        self.diagram_texels_used = 0;
        self.diagrams.clear_residents();
        true
    }

    fn clamp_dirty_to_rows(&mut self) {
        let max_len = self.texels.len();
        self.dirty_texels = self.dirty_texels.and_then(|(start, end)| {
            let end = end.min(max_len);
            (end > start).then_some((start, end))
        });
    }

    /// Shrinks `texels` spare capacity down to active rows and trims lookup tables at rest
    /// without discarding any live outline record or pending dirty texel.
    pub(crate) fn trim_unused(&mut self) {
        self.clamp_dirty_to_rows();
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
        let glyphs_cap = self.glyphs.len().saturating_mul(2).max(64);
        if self.glyphs.capacity() > glyphs_cap {
            self.glyphs.shrink_to(glyphs_cap);
        }
        let hints_cap = self.hints.len().saturating_mul(2).max(16);
        if self.hints.capacity() > hints_cap {
            self.hints.shrink_to(hints_cap);
        }
        self.diagrams.trim_unused_for(self.generation);
        self.sync_gauge();
    }

    /// Releases every outline record and frees its backing storage, keeping the renderer's
    /// [`Support`] and row limit.
    pub(crate) fn release(&mut self) {
        self.texels = Vec::new();
        self.used = 0;
        self.glyphs = Default::default();
        self.empty_glyphs = 0;
        self.hints = Default::default();
        self.dirty_texels = None;
        self.full = false;
        self.generation = self.generation.wrapping_add(1);
        self.diagram_texels_used = 0;
        self.diagrams.release();
        self.sync_gauge();
    }

    /// The texels records fill so far (texel 0 included), as a recording keeps them.
    #[doc(hidden)]
    pub fn used_texels(&self) -> &[[u32; 4]] { &self.texels[..self.used] }

    /// A store holding `texels` (a recording's `used_texels`) and nothing else.
    #[doc(hidden)]
    pub fn from_texels(texels: Vec<[u32; 4]>) -> OutlineStore {
        let mut store = OutlineStore { used: texels.len(), texels, ..OutlineStore::default() };
        store.sync_gauge();
        store
    }

    /// Texel `i`, zero past the end.
    #[doc(hidden)]
    pub fn texel(&self, i: u32) -> [u32; 4] {
        self.texels.get(i as usize).copied().unwrap_or_default()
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
    pub fn rows(&self) -> u32 { (self.texels.len() as u32).div_ceil(WIDTH) }

    /// Discards pending dirty tracking without uploading (used when rows exceed a device limit).
    #[doc(hidden)]
    pub fn clear_dirty(&mut self) {
        self.dirty_texels = None;
    }

    /// Drains the exact changed texel range since the last upload as 1–3 tightly packed texture
    /// rectangles `(x, y, width, height, bytes)` in `WIDTH`-wide texture coordinates.
    #[doc(hidden)]
    pub fn drain_dirty_rects(&mut self, mut upload: impl FnMut(u32, u32, u32, u32, &[u8])) {
        let Some((start, raw_end)) = self.dirty_texels.take() else { return };
        let end = raw_end.min(self.texels.len());
        if end <= start {
            return;
        }
        let w = WIDTH as usize;
        let mut cur = start;
        let col = cur % w;
        if col != 0 {
            let take = (w - col).min(end - cur);
            let y = (cur / w) as u32;
            upload(col as u32, y, take as u32, 1, bytemuck::cast_slice(&self.texels[cur..cur + take]));
            cur += take;
        }
        let full_rows = (end - cur) / w;
        if full_rows > 0 {
            let y = (cur / w) as u32;
            let count = full_rows * w;
            upload(0, y, WIDTH, full_rows as u32, bytemuck::cast_slice(&self.texels[cur..cur + count]));
            cur += count;
        }
        if cur < end {
            let y = (cur / w) as u32;
            let rem = end - cur;
            upload(0, y, rem as u32, 1, bytemuck::cast_slice(&self.texels[cur..end]));
        }
    }

    /// The changed rows and their texels, as bytes, since the last call.
    #[doc(hidden)]
    pub fn take_dirty(&mut self) -> Option<(u32, &[u8])> {
        let (start, raw_end) = self.dirty_texels.take()?;
        let end = raw_end.min(self.texels.len());
        if end <= start { return None; }
        let y0 = (start / WIDTH as usize) as u32;
        let y1 = (end as u32).div_ceil(WIDTH).min(self.rows());
        if y1 <= y0 { return None; }
        let start_idx = (y0 * WIDTH) as usize;
        let end_idx = ((y1 * WIDTH) as usize).min(self.texels.len());
        if end_idx <= start_idx { return None; }
        Some((y0, bytemuck::cast_slice(&self.texels[start_idx..end_idx])))
    }

    /// Marks every used texel for upload (a new texture or lost staging).
    #[doc(hidden)]
    pub fn invalidate(&mut self) {
        let end = self.used.min(self.texels.len());
        self.dirty_texels = (end > 0).then_some((0, end));
    }
}

#[allow(clippy::too_many_arguments)]
fn push_texels(
    buf: &mut Vec<[u32; 4]>,
    used: &mut usize,
    dirty: &mut Option<(usize, usize)>,
    gauge: &mut procwatch::Lease,
    max_rows: u32,
    texels: &[[u32; 4]],
    relative: bool,
    reserve: usize,
) -> Option<u32> {
    let at = (*used).max(1);
    let end = at.checked_add(texels.len())?;
    let limit = (max_rows as usize).saturating_mul(WIDTH as usize);
    if end.checked_add(reserve)? > limit {
        return None;
    }
    if end > buf.len() {
        let new_len = end.next_multiple_of(WIDTH as usize);
        if new_len > buf.capacity() {
            let extra = (new_len / 4).clamp(
                OUTLINE_GROW_ROWS * WIDTH as usize,
                OUTLINE_MAX_GROW_ROWS * WIDTH as usize,
            );
            let target_cap = new_len
                .saturating_add(extra)
                .next_multiple_of(WIDTH as usize)
                .min(limit)
                .max(new_len);
            buf.reserve_exact(target_cap.saturating_sub(buf.len()));
        }
        buf.resize(new_len, [0; 4]);
        gauge.set(buf.capacity().saturating_mul(std::mem::size_of::<[u32; 4]>()));
    }
    buf[at..end].copy_from_slice(texels);
    if relative {
        let bands = texels[0][1] as usize;
        for t in &mut buf[at..at + 1 + bands] {
            t[0] += at as u32;
        }
    }
    *used = end;
    let d = dirty.get_or_insert((at, end));
    *d = (d.0.min(at), d.1.max(end));
    Some(at as u32)
}
