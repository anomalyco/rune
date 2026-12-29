//! Lazy, bounded system-font fallback for CJK glyphs missing from the bundled KaTeX font pack.
//!
//! RaTeX already lays out CJK characters at a full `1 em` advance with `font = "CJK-Regular"`,
//! while the bundled KaTeX fonts contain no CJK outlines. On native targets this module resolves
//! missing CJK codepoints through Rune's shared platform fallback discovery (`CoreText`,
//! `DirectWrite`, `fontconfig`, Android `fonts.xml`) and memory-mapped `blobs::load_blob` cache,
//! keeping only faces with readable monochrome SFNT outlines (`glyf`, `CFF `, or `CFF2`) and
//! dropping every cached handle when `FontStore` is cleared on rest or worker hibernation. On
//! browser `wasm32`, missing CJK glyphs are drawn by Canvas 2D `sans-serif` fallback text.

use rune::text::fonts::system_fonts::is_cjk;
use rune_font::GlyphScratch;

use super::raster::RasterBackend;
use super::wire::{DisplayItem, DisplayList};

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(super) use native::FallbackCache;

/// Pre-resolved CJK fallback glyphs and extra canvas extents (in `em`) beyond RaTeX's box.
#[derive(Default)]
pub(super) struct PreparedFallbacks {
    pub(super) extra_top_em: f32,
    pub(super) extra_bottom_em: f32,
    pub(super) extra_right_em: f32,
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    glyphs: rune_core::HashMap<char, native::ResolvedFallback>,
}

impl PreparedFallbacks {
    #[allow(clippy::too_many_arguments)]
    fn expand(&mut self, dl: &DisplayList<'_>, x: f32, y: f32, scale: f32, min_y: f32, max_y: f32, max_x: f32) {
        self.extra_top_em = self.extra_top_em.max(max_y * scale - y);
        self.extra_bottom_em = self.extra_bottom_em.max((y - min_y * scale) - (dl.height + dl.depth));
        self.extra_right_em = self.extra_right_em.max((x + max_x * scale) - dl.width);
    }

    /// Draws a previously prepared CJK fallback glyph, or returns `None` if `ch` is unresolved.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw<B: RasterBackend>(
        &self,
        backend: &mut B,
        ch: char,
        font_px: f32,
        #[cfg_attr(all(target_arch = "wasm32", target_os = "unknown"), allow(unused_variables))]
        scratch: &mut GlyphScratch,
        gx: f32,
        gy: f32,
        rgba: [u8; 4],
        offscreen: bool,
    ) -> Option<()> {
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        {
            let resolved = self.glyphs.get(&ch)?;
            if offscreen {
                return Some(());
            }
            let fb_font = resolved.face.font_ref()?;
            backend.draw_glyph(&fb_font, resolved.gid, font_px / resolved.face.units_per_em, scratch, gx, gy, rgba)
        }
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        {
            if !is_cjk(ch) {
                return None;
            }
            if offscreen {
                return Some(());
            }
            backend.draw_fallback_char(ch, font_px, gx, gy, rgba)
        }
    }
}

/// Returns `true` when `dl` contains at least one non-whitespace CJK glyph.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(super) fn has_cjk_glyph(dl: &DisplayList<'_>) -> bool {
    dl.items.iter().any(|item| {
        matches!(item, DisplayItem::Glyph { char_code, .. }
            if char::from_u32(*char_code).is_some_and(|ch| !ch.is_whitespace() && is_cjk(ch)))
    })
}

/// Resolves every printable glyph missing from the bundled KaTeX fonts before allocating the
/// output bitmap. Non-CJK misses (such as colour emoji or unshaped scripts) return `None` so the
/// equation falls back to TeX source instead of leaving blank holes.
pub(super) fn prepare(
    dl: &DisplayList<'_>,
    mut in_katex: impl FnMut(&str, char) -> bool,
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))] cache: &std::sync::Mutex<FallbackCache>,
) -> Option<PreparedFallbacks> {
    let mut out = PreparedFallbacks::default();
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    let mut os_budget = native::MAX_OS_LOOKUPS_PER_EQUATION;
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    let mut scratch = GlyphScratch::new();
    for item in &dl.items {
        let DisplayItem::Glyph { x, y, scale, char_code, font, .. } = item else { continue };
        let ch = char::from_u32(*char_code)?;
        if ch.is_whitespace() || in_katex(font, ch) {
            continue;
        }
        if !is_cjk(ch) {
            return None;
        }
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        {
            let bounds = if let Some(hit) = out.glyphs.get(&ch) {
                hit.bounds
            } else {
                let hit = native::resolve_cjk(cache, ch, &mut os_budget, &mut scratch)?;
                let bounds = hit.bounds;
                out.glyphs.insert(ch, hit);
                bounds
            };
            out.expand(dl, *x, *y, *scale, bounds.min_y, bounds.max_y, bounds.max_x);
        }
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        {
            // Conservative CJK em-box extents: RaTeX reports depth 0 for `CJK-Regular`.
            out.expand(dl, *x, *y, *scale, -0.18, 0.88, 1.0);
        }
    }
    Some(out)
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
mod native {
    use std::collections::VecDeque;
    use std::path::PathBuf;
    use std::sync::Mutex;

    use rune::text::fonts::blob::FontBlob;
    use rune::text::fonts::system_fonts::{self, blobs};
    use rune_font::{FontRef, GlyphId, GlyphScratch, OutlineSink, tags};

    /// Maximum distinct fallback faces retained inside one live `FontStore`.
    const MAX_FALLBACK_FACES: usize = 8;
    /// Maximum distinct unmapped CJK codepoints remembered as misses per `FontStore` lifetime.
    const MAX_NEGATIVE_CHARS: usize = 256;
    /// Maximum candidate font files inspected per OS fallback query (matches `rune-text-fonts`).
    const MAX_CANDIDATE_FILES: usize = 16;
    /// Maximum faces inspected inside a single TrueType/OpenType collection (`.ttc`/`.otc`).
    const MAX_TTC_FACES: u32 = 64;
    /// Maximum OS fallback queries allowed while rasterising a single equation.
    pub(super) const MAX_OS_LOOKUPS_PER_EQUATION: usize = 8;

    /// On macOS 15+ / iOS 18+, CoreText may return `hvgl`-only `PingFang.ttc`, which carries no
    /// `glyf`/`CFF `/`CFF2` tables for `rune-font`. Try standard outline CJK families in order when
    /// the primary platform fallback yields no readable outline face.
    #[cfg(target_vendor = "apple")]
    const APPLE_OUTLINE_CJK_FAMILIES: &[&str] = &[
        "Hiragino Sans GB",
        "Heiti SC",
        "Heiti TC",
        "Songti SC",
        "Hiragino Sans",
        "Apple SD Gothic Neo",
    ];

    /// A shared, memory-mapped (or test-injected) SFNT face handle.
    ///
    /// Backing bytes are owned by `rune-text-fonts`'s bounded mmap cache, not the Rust heap, so they
    /// are intentionally excluded from `MATH_GAUGE` (`GaugeKind::Heap`).
    #[derive(Clone)]
    pub(super) struct FallbackFace {
        pub(super) blob: FontBlob,
        pub(super) index: u32,
        pub(super) units_per_em: f32,
    }

    impl FallbackFace {
        #[inline]
        pub(super) fn font_ref(&self) -> Option<FontRef<'_>> {
            FontRef::from_index(self.blob.data(), self.index).ok()
        }
    }

    /// Conservative glyph outline extents in normalized `em` units (y-up from the baseline).
    #[derive(Clone, Copy, Debug, Default)]
    pub(super) struct GlyphEmBounds {
        pub(super) min_y: f32,
        pub(super) max_y: f32,
        pub(super) max_x: f32,
    }

    /// Resolved fallback face, glyph ID, and outline bounds for one CJK codepoint.
    #[derive(Clone)]
    pub(super) struct ResolvedFallback {
        pub(super) face: FallbackFace,
        pub(super) gid: GlyphId,
        pub(super) bounds: GlyphEmBounds,
    }

    /// Bounded per-`FontStore` cache of resolved CJK fallback faces and negative lookups.
    #[cfg_attr(not(test), derive(Default))]
    pub(in super::super) struct FallbackCache {
        faces: VecDeque<FallbackFace>,
        misses: VecDeque<char>,
        #[cfg(test)]
        allow_system: bool,
    }

    #[cfg(test)]
    impl Default for FallbackCache {
        fn default() -> Self {
            Self {
                faces: VecDeque::new(),
                misses: VecDeque::new(),
                allow_system: true,
            }
        }
    }

    impl FallbackCache {
        #[cfg(test)]
        pub(in super::super) fn face_count(&self) -> usize {
            self.faces.len()
        }

        #[cfg(test)]
        pub(in super::super) fn replace_for_test(&mut self, blobs: Vec<FontBlob>, allow_system: bool) {
            self.faces.clear();
            self.misses.clear();
            self.allow_system = allow_system;
            for blob in blobs {
                let count = rune_font::face_count(blob.data()).unwrap_or(0).min(MAX_TTC_FACES);
                for index in 0..count {
                    let Ok(font) = FontRef::from_index(blob.data(), index) else { continue };
                    if !has_supported_outline(&font) {
                        continue;
                    }
                    let Ok(head) = font.head() else { continue };
                    let units_per_em = f32::from(head.units_per_em).max(1.0);
                    if self.faces.len() < MAX_FALLBACK_FACES {
                        self.faces.push_back(FallbackFace { blob: blob.clone(), index, units_per_em });
                    }
                }
            }
        }
    }

    struct BoundsSink {
        has_ops: bool,
        min_y: f32,
        max_y: f32,
        max_x: f32,
    }

    impl BoundsSink {
        fn new() -> Self {
            Self { has_ops: false, min_y: f32::INFINITY, max_y: f32::NEG_INFINITY, max_x: f32::NEG_INFINITY }
        }

        #[inline]
        fn push(&mut self, x: f32, y: f32) {
            if !x.is_finite() || !y.is_finite() {
                return;
            }
            self.has_ops = true;
            if y < self.min_y {
                self.min_y = y;
            }
            if y > self.max_y {
                self.max_y = y;
            }
            if x > self.max_x {
                self.max_x = x;
            }
        }
    }

    impl OutlineSink for BoundsSink {
        fn move_to(&mut self, x: f32, y: f32) {
            self.push(x, y);
        }

        fn line_to(&mut self, x: f32, y: f32) {
            self.push(x, y);
        }

        fn quad_to(&mut self, cx: f32, cy: f32, x: f32, y: f32) {
            self.push(cx, cy);
            self.push(x, y);
        }

        fn curve_to(&mut self, c1x: f32, c1y: f32, c2x: f32, c2y: f32, x: f32, y: f32) {
            self.push(c1x, c1y);
            self.push(c2x, c2y);
            self.push(x, y);
        }

        fn close(&mut self) {}
    }

    /// Returns `true` for monochrome outline faces (`glyf`, `CFF `, or `CFF2`), skipping colour/bitmap
    /// emoji tables (`COLR`, `CBDT`, `sbix`) and `hvgl`-only faces that `rune-font` cannot outline.
    fn has_supported_outline(font: &FontRef<'_>) -> bool {
        if font.table_record(tags::COLR).is_some()
            || font.table_record(tags::CBDT).is_some()
            || font.table_record(tags::SBIX).is_some()
        {
            return false;
        }
        font.table_record(tags::GLYF).is_some()
            || font.table_record(tags::CFF).is_some()
            || font.table_record(tags::CFF2).is_some()
    }

    /// Maps `ch` and verifies that `font` emits a non-empty outline so unrenderable glyphs still fall
    /// back to TeX source instead of leaving blank holes.
    fn probe_glyph(
        font: &FontRef<'_>,
        units_per_em: f32,
        ch: char,
        scratch: &mut GlyphScratch,
    ) -> Option<(GlyphId, GlyphEmBounds)> {
        let cmap = font.cmap().ok()?;
        let gid = cmap.map(ch).filter(|&g| g != GlyphId::NOTDEF)?;
        let mut sink = BoundsSink::new();
        font.outline_glyph(gid, &[], scratch, &mut sink).ok()?;
        if !sink.has_ops {
            return None;
        }
        let inv = 1.0 / units_per_em;
        let bounds = GlyphEmBounds {
            min_y: (sink.min_y * inv).clamp(-2.0, 2.0),
            max_y: (sink.max_y * inv).clamp(-2.0, 2.0),
            max_x: (sink.max_x * inv).clamp(0.0, 4.0),
        };
        Some((gid, bounds))
    }

    /// Prefers upright faces closest to Regular weight (400).
    fn face_style_score(font: &FontRef<'_>) -> (u8, u16) {
        match font.os2() {
            Ok(os2) => (u8::from(os2.is_italic() || os2.is_oblique()), os2.weight_class.abs_diff(400)),
            Err(_) => (0, 0),
        }
    }

    fn best_face_in_blob(
        blob: &FontBlob,
        ch: char,
        scratch: &mut GlyphScratch,
    ) -> Option<((u8, u16), ResolvedFallback)> {
        let count = rune_font::face_count(blob.data()).ok()?.min(MAX_TTC_FACES);
        let mut best: Option<((u8, u16), ResolvedFallback)> = None;
        for index in 0..count {
            let Ok(font) = FontRef::from_index(blob.data(), index) else { continue };
            if !has_supported_outline(&font) {
                continue;
            }
            let score = face_style_score(&font);
            if best.as_ref().is_some_and(|(best_score, _)| *best_score <= score) {
                continue;
            }
            let Ok(head) = font.head() else { continue };
            let units_per_em = f32::from(head.units_per_em).max(1.0);
            let Some((gid, bounds)) = probe_glyph(&font, units_per_em, ch, scratch) else { continue };
            let face = FallbackFace { blob: blob.clone(), index, units_per_em };
            best = Some((score, ResolvedFallback { face, gid, bounds }));
            if score == (0, 0) {
                break;
            }
        }
        best
    }

    fn select_from_paths(
        paths: impl IntoIterator<Item = PathBuf>,
        ch: char,
        scratch: &mut GlyphScratch,
    ) -> Option<ResolvedFallback> {
        let mut best: Option<((u8, u16), ResolvedFallback)> = None;
        for path in paths.into_iter().take(MAX_CANDIDATE_FILES) {
            let Some(blob) = blobs::load_blob(&path) else { continue };
            let Some((score, resolved)) = best_face_in_blob(&blob, ch, scratch) else { continue };
            if best.as_ref().is_none_or(|(best_score, _)| score < *best_score) {
                best = Some((score, resolved));
                if score == (0, 0) {
                    break;
                }
            }
        }
        best.map(|(_, resolved)| resolved)
    }

    #[cold]
    #[inline(never)]
    fn query_system_face(ch: char, scratch: &mut GlyphScratch) -> Option<ResolvedFallback> {
        if !system_fonts::system_fonts_enabled() {
            return None;
        }
        let paths = system_fonts::fallback_family_files(&[ch], None);
        if let Some(hit) = select_from_paths(paths, ch, scratch) {
            return Some(hit);
        }
        // Neutral-script CJK punctuation (such as `。`, `（`, `）`, `，`) yields no script tag in
        // Linux fontconfig's `script_tags`; retry with a representative Han character and still
        // require the returned face to map `ch` itself.
        if rune_unicode::script(ch).is_neutral() {
            let han_paths = system_fonts::fallback_family_files(&['\u{4E2D}'], None);
            if let Some(hit) = select_from_paths(han_paths, ch, scratch) {
                return Some(hit);
            }
        }
        #[cfg(target_vendor = "apple")]
        for &family in APPLE_OUTLINE_CJK_FAMILIES {
            if let Some(hit) = select_from_paths(system_fonts::installed_family_files(family), ch, scratch) {
                return Some(hit);
            }
        }
        None
    }

    /// Resolves an outline fallback glyph for a CJK character `ch`, querying the OS and mapping font
    /// files strictly outside `cache`'s mutex.
    pub(super) fn resolve_cjk(
        cache: &Mutex<FallbackCache>,
        ch: char,
        os_budget: &mut usize,
        scratch: &mut GlyphScratch,
    ) -> Option<ResolvedFallback> {
        let (cached_faces, was_miss, allow_system) = {
            let guard = cache.lock().unwrap_or_else(|e| e.into_inner());
            let faces: Vec<FallbackFace> = guard.faces.iter().cloned().collect();
            let miss = guard.misses.contains(&ch);
            #[cfg(test)]
            let allow = guard.allow_system;
            #[cfg(not(test))]
            let allow = true;
            (faces, miss, allow)
        };

        for face in cached_faces {
            if let Some(font) = face.font_ref()
                && let Some((gid, bounds)) = probe_glyph(&font, face.units_per_em, ch, scratch)
            {
                return Some(ResolvedFallback { face, gid, bounds });
            }
        }

        if was_miss || !allow_system || *os_budget == 0 {
            return None;
        }
        *os_budget -= 1;

        let resolved = query_system_face(ch, scratch);
        let mut evicted = None;
        {
            let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
            match &resolved {
                Some(hit) => {
                    let exists = guard
                        .faces
                        .iter()
                        .any(|f| f.blob.id() == hit.face.blob.id() && f.index == hit.face.index);
                    if !exists {
                        if guard.faces.len() >= MAX_FALLBACK_FACES {
                            evicted = guard.faces.pop_front();
                        }
                        guard.faces.push_back(hit.face.clone());
                    }
                }
                None => {
                    if system_fonts::system_fonts_enabled() && !guard.misses.contains(&ch) {
                        if guard.misses.len() >= MAX_NEGATIVE_CHARS {
                            guard.misses.pop_front();
                        }
                        guard.misses.push_back(ch);
                    }
                }
            }
        }
        drop(evicted);
        resolved
    }
}
