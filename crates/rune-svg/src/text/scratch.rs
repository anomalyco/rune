//! Per-compile text shaping scratch buffers, bounded [`ShapePlan`] LRU cache, and direct glyph
//! outlining sink with checkpoint rollback.

use rune_font::{
    Direction, F2Dot14, FeatureSetting, FontError, FontRef, GlyphScratch, OutlineSink,
    ShapeBuffer, ShapePlan, Tag,
};

use crate::path_stroke::PathBuilder;

use super::fallback::FallbackScratch;
use super::layout::TextLayoutScratch;

/// Maximum number of compiled [`ShapePlan`] entries retained for a single SVG compile pass.
pub(crate) const SHAPE_PLAN_CACHE_CAP: usize = 16;

/// Borrowed exact lookup key covering every input passed to [`ShapePlan::new`].
#[derive(Clone, Copy, Debug)]
pub(crate) struct ShapePlanKeyRef<'a> {
    pub(crate) blob_id: u64,
    pub(crate) face_index: u32,
    pub(crate) script: Tag,
    pub(crate) language: Option<Tag>,
    pub(crate) direction: Direction,
    pub(crate) features: &'a [FeatureSetting],
    pub(crate) coords: &'a [F2Dot14],
}

#[derive(Debug)]
struct ShapePlanKey {
    blob_id: u64,
    face_index: u32,
    script: Tag,
    language: Option<Tag>,
    direction: Direction,
    features: Box<[FeatureSetting]>,
    coords: Box<[F2Dot14]>,
}

impl ShapePlanKey {
    #[inline]
    fn from_ref(key: ShapePlanKeyRef<'_>) -> Self {
        Self {
            blob_id: key.blob_id,
            face_index: key.face_index,
            script: key.script,
            language: key.language,
            direction: key.direction,
            features: Box::from(key.features),
            coords: Box::from(key.coords),
        }
    }

    #[inline]
    fn matches(&self, key: ShapePlanKeyRef<'_>) -> bool {
        self.blob_id == key.blob_id
            && self.face_index == key.face_index
            && self.script == key.script
            && self.language == key.language
            && self.direction == key.direction
            && self.features.as_ref() == key.features
            && self.coords.as_ref() == key.coords
    }
}

#[derive(Debug)]
struct ShapePlanEntry {
    key: ShapePlanKey,
    plan: ShapePlan,
    last_used: u64,
}

/// Bounded per-compile LRU cache of compiled [`ShapePlan`] entries.
///
/// Stores entries in a flat `Vec` capped at [`SHAPE_PLAN_CACHE_CAP`] with exact key equality so
/// untrusted SVG script/language/feature/variation inputs cannot cause hash collisions or HashDoS,
/// hits remain allocation-free, and repeated alternating lookups never shift cached plans.
#[derive(Debug, Default)]
pub(crate) struct ShapePlanCache {
    entries: Vec<ShapePlanEntry>,
    clock: u64,
    #[cfg(all(test, feature = "text"))]
    hits: usize,
    #[cfg(all(test, feature = "text"))]
    misses: usize,
}

impl ShapePlanCache {
    #[inline]
    pub(crate) const fn new() -> Self {
        Self {
            entries: Vec::new(),
            clock: 0,
            #[cfg(all(test, feature = "text"))]
            hits: 0,
            #[cfg(all(test, feature = "text"))]
            misses: 0,
        }
    }

    #[inline]
    fn tick(&mut self) -> u64 {
        let stamp = self.clock;
        self.clock = self.clock.wrapping_add(1);
        stamp
    }

    /// Returns a cached [`ShapePlan`] matching `key`, compiling and inserting one on miss.
    ///
    /// Plan compilation runs before eviction so a failing call leaves existing entries intact.
    pub(crate) fn get_or_insert(
        &mut self,
        font: &FontRef<'_>,
        key: ShapePlanKeyRef<'_>,
    ) -> Result<&ShapePlan, FontError> {
        if let Some(pos) = self.entries.iter().position(|entry| entry.key.matches(key)) {
            let stamp = self.tick();
            #[cfg(all(test, feature = "text"))]
            {
                self.hits += 1;
            }
            self.entries[pos].last_used = stamp;
            return Ok(&self.entries[pos].plan);
        }

        let plan = ShapePlan::new(
            font,
            key.script,
            key.language,
            key.direction,
            key.features,
            key.coords,
        )?;
        let stamp = self.tick();
        #[cfg(all(test, feature = "text"))]
        {
            self.misses += 1;
        }
        let entry = ShapePlanEntry {
            key: ShapePlanKey::from_ref(key),
            plan,
            last_used: stamp,
        };
        let slot = if self.entries.len() < SHAPE_PLAN_CACHE_CAP {
            self.entries.push(entry);
            self.entries.len() - 1
        } else {
            let evict = self
                .entries
                .iter()
                .enumerate()
                .min_by_key(|(_, e)| e.last_used)
                .map_or(0, |(i, _)| i);
            self.entries[evict] = entry;
            evict
        };
        Ok(&self.entries[slot].plan)
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn hits(&self) -> usize {
        self.hits
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn misses(&self) -> usize {
        self.misses
    }
}

/// Per-compile text shaping, glyph outlining, and layout scratch owned by `CompileEngine` and
/// dropped when compilation finishes (zero retained RSS after compile; zero heap allocations for
/// SVGs with no text elements).
#[derive(Debug, Default)]
pub(crate) struct TextCompileScratch {
    pub(crate) plans: ShapePlanCache,
    pub(crate) shape: ShapeBuffer,
    pub(crate) glyph: GlyphScratch,
    pub(crate) coords_heap: Vec<F2Dot14>,
    pub(crate) layout: TextLayoutScratch,
    pub(crate) fallback: FallbackScratch,
}

impl TextCompileScratch {
    /// Creates an empty scratch container with zero initial heap allocations.
    #[inline]
    pub(crate) const fn new() -> Self {
        Self {
            plans: ShapePlanCache::new(),
            shape: ShapeBuffer::new(),
            glyph: GlyphScratch::new(),
            coords_heap: Vec::new(),
            layout: TextLayoutScratch::new(),
            fallback: FallbackScratch::new(),
        }
    }
}

/// [`OutlineSink`] adapter writing font y-up coordinates directly into a shared [`PathBuilder`]
/// (translated to `(ox, oy)` and flipped to SVG y-down) while isolating each glyph's initial
/// contour from any prior glyph left open in `pb`.
pub(crate) struct SvgOutlineSink<'a> {
    pb: &'a mut PathBuilder,
    ox: f32,
    oy: f32,
    started: bool,
    has_segment: bool,
}

impl SvgOutlineSink<'_> {
    #[inline]
    fn ensure_started(&mut self) {
        if !self.started {
            self.pb.move_to(0.0, 0.0);
            self.started = true;
        }
    }
}

impl OutlineSink for SvgOutlineSink<'_> {
    fn move_to(&mut self, x: f32, y: f32) {
        self.pb.move_to(self.ox + x, self.oy - y);
        self.started = true;
    }

    fn line_to(&mut self, x: f32, y: f32) {
        self.ensure_started();
        self.pb.line_to(self.ox + x, self.oy - y);
        self.has_segment = true;
    }

    fn quad_to(&mut self, cx: f32, cy: f32, x: f32, y: f32) {
        self.ensure_started();
        self.pb
            .quad_to(self.ox + cx, self.oy - cy, self.ox + x, self.oy - y);
        self.has_segment = true;
    }

    fn curve_to(&mut self, c1x: f32, c1y: f32, c2x: f32, c2y: f32, x: f32, y: f32) {
        self.ensure_started();
        self.pb.cubic_to(
            self.ox + c1x,
            self.oy - c1y,
            self.ox + c2x,
            self.oy - c2y,
            self.ox + x,
            self.oy - y,
        );
        self.has_segment = true;
    }

    fn close(&mut self) {
        if self.started {
            self.pb.close();
            self.has_segment = true;
        }
    }
}

/// Outlines a single glyph directly into `pb` at `(ox, oy)`, rolling `pb` back to its pre-glyph
/// checkpoint when `emit` fails or emits no drawable segment or close command (including empty or
/// move-only glyphs).
#[inline]
pub(crate) fn outline_glyph_into<T, E>(
    pb: &mut PathBuilder,
    ox: f32,
    oy: f32,
    emit: impl FnOnce(&mut SvgOutlineSink<'_>) -> Result<T, E>,
) -> bool {
    let cp = pb.checkpoint();
    let mut sink = SvgOutlineSink {
        pb,
        ox,
        oy,
        started: false,
        has_segment: false,
    };
    let ok = emit(&mut sink).is_ok() && sink.has_segment;
    if !ok {
        sink.pb.restore(cp);
    }
    ok
}
