// Copyright 2026 the Parley Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Data structures to store the result of shaping.

use core::ops::Range;

use alloc::vec::Vec;
use parlance::{BidiLevel, NormalizedCoord};
use skrifa::MetadataProvider;

use crate::{
    CharInfo, FontInstance, Glyph,
    itemize::{Segment, TextRange},
};

use super::{
    Character, CharacterFlags, ShapedCluster, ShapedClusterFlags, Whitespace,
    ascii_table::AsciiShapeTable, atom::ShapedSlice, shaper::ShapeOptions,
};

/// Metrics that apply to the glyphs of a font.
///
/// These metrics are scaled by the font size.
///
/// The `underline_*` and `strikethrough_*` fields are derived if not set by the font.
///
// TODO: Perhaps it'd be nicer if we exposed unscaled metrics (design units) instead. This currently
// just follows what `parley` used to do in its `RunMetrics`. If we go unscaled, we should then
// either also store units per em, or em-normalize the values like CSS does.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FontMetrics {
    /// Distance from the baseline to the top of the alignment box.
    pub ascent: f32,
    /// Distance from the baseline to the bottom of the alignment box.
    pub descent: f32,
    /// Recommended additional spacing between lines.
    pub leading: f32,
    /// Offset of the top of underline decoration from the baseline.
    pub underline_offset: f32,
    /// Thickness of the underline decoration.
    pub underline_size: f32,
    /// Offset of the top of strikethrough decoration from the baseline.
    pub strikethrough_offset: f32,
    /// Thickness of the strikethrough decoration.
    pub strikethrough_size: f32,
    /// Distance from the baseline to the top of a typical English capital.
    pub cap_height: Option<f32>,
    /// Distance from the baseline to the top of the lowercase "x" or
    /// similar character.
    pub x_height: Option<f32>,
}

#[cfg(feature = "std")]
type FontMetricsMemo = Vec<(
    u64,
    u32,
    fontique::Synthesis,
    u32,
    Vec<parlance::FontVariation>,
    Option<FontMetrics>,
)>;

#[cfg(feature = "std")]
std::thread_local! {
    static FONT_METRICS_MEMO: core::cell::RefCell<FontMetricsMemo> =
        const { core::cell::RefCell::new(Vec::new()) };
}

pub(crate) fn trim_font_metrics_memo() {
    #[cfg(feature = "std")]
    let _ = FONT_METRICS_MEMO.try_with(|cell| {
        if let Ok(mut memo) = cell.try_borrow_mut() {
            *memo = Vec::new();
        }
    });
}

impl FontMetrics {
    /// Metrics to use when no font is available at all.
    ///
    /// These roughly match common Latin fonts, so that a layout without fonts still has plausible
    /// line heights.
    pub const fn fallback(font_size: f32) -> Self {
        Self {
            ascent: font_size * 0.8,
            descent: font_size * 0.2,
            leading: 0.,
            underline_offset: 0.,
            underline_size: 0.,
            strikethrough_offset: 0.,
            strikethrough_size: 0.,
            cap_height: None,
            x_height: None,
        }
    }

    /// Compute the metrics of `font` at `font_size`, positioned at the variable font location
    /// given by the `synthesis` and `variations` axis settings.
    ///
    /// Returns `None` if the font data cannot be parsed.
    pub fn from_font_instance(
        font: &FontInstance,
        font_size: f32,
        variations: &[parlance::FontVariation],
    ) -> Option<Self> {
        // A style's metrics depend on its font instance, size and variations alone; a style
        // table asks for the same few again in every layout (Rune: vendor/parley_engine.patch).
        #[cfg(feature = "std")]
        {
            let (id, index, size) = (font.font.data.id(), font.font.index, font_size.to_bits());
            let found = FONT_METRICS_MEMO.with_borrow(|memo| {
                memo.iter()
                    .find(|m| {
                        m.0 == id
                            && m.1 == index
                            && m.2 == font.synthesis
                            && m.3 == size
                            && m.4 == variations
                    })
                    .map(|m| m.5)
            });
            if let Some(metrics) = found {
                return metrics;
            }
            let metrics = Self::compute_from_font_instance(font, font_size, variations);
            FONT_METRICS_MEMO.with_borrow_mut(|memo| {
                if memo.len() >= 64 {
                    memo.remove(0);
                }
                memo.push((id, index, font.synthesis, size, variations.to_vec(), metrics));
            });
            return metrics;
        }
        #[cfg(not(feature = "std"))]
        Self::compute_from_font_instance(font, font_size, variations)
    }

    /// Number of entries currently cached in this thread's [`Self`] memo
    /// (Rune: `vendor/parley_engine.patch`).
    #[doc(hidden)]
    #[inline]
    pub fn memo_len() -> usize {
        #[cfg(feature = "std")]
        {
            FONT_METRICS_MEMO
                .try_with(|cell| cell.try_borrow().map_or(0, |memo| memo.len()))
                .unwrap_or(0)
        }
        #[cfg(not(feature = "std"))]
        {
            0
        }
    }

    fn compute_from_font_instance(
        font: &FontInstance,
        font_size: f32,
        variations: &[parlance::FontVariation],
    ) -> Option<Self> {
        let font_ref =
            skrifa::FontRef::from_index(font.font.data.as_ref(), font.font.index).ok()?;
        let location = font_ref.axes().location(
            font.synthesis
                .variation_settings()
                .iter()
                .map(|(tag, value)| (skrifa::Tag::new(&tag.to_be_bytes()), *value))
                .chain(
                    variations
                        .iter()
                        .map(|v| (skrifa::Tag::new(&v.tag.to_bytes()), v.value)),
                ),
        );
        Some(Self::from_skrifa_metrics(
            &skrifa::metrics::Metrics::new(
                &font_ref,
                skrifa::prelude::Size::new(font_size),
                &location,
            ),
            font_size,
        ))
    }

    pub(crate) fn from_skrifa_metrics(metrics: &skrifa::metrics::Metrics, font_size: f32) -> Self {
        // Default values from HarfBuzz: https://github.com/harfbuzz/harfbuzz/blob/12ee77ee00514c442bcd28f9aa9d56b708c37382/src/hb-ot-metrics.cc#L355-L372
        let fallback_decoration_size = font_size / 18.0;

        let (underline_offset, underline_size) = if let Some(underline) = metrics.underline {
            (underline.offset, underline.thickness)
        } else {
            (-fallback_decoration_size, fallback_decoration_size)
        };
        let (strikethrough_offset, strikethrough_size) = if let Some(strikeout) = metrics.strikeout
        {
            (strikeout.offset, strikeout.thickness)
        } else {
            (metrics.ascent / 2.0, fallback_decoration_size)
        };

        Self {
            ascent: metrics.ascent,
            descent: -metrics.descent,
            leading: metrics.leading,
            underline_offset,
            underline_size,
            strikethrough_offset,
            strikethrough_size,
            x_height: metrics.x_height,
            cap_height: metrics.cap_height,
        }
    }
}

/// The result of shaping.
///
/// After [analyzing][crate::Analysis] your text, [shape the text][crate::Shaper::shape_text],
/// writing the result into this [`ShapedText`]. This then holds your shaped paragraph of text.
///
/// This shaped text holds spans of the source text's characters that were shaped into
/// [`ShapedCluster`]s. Note that the boundaries of shaped clusters and graphemes need not coincide;
/// see [`ShapedCluster`]s documentation for more information.
///
/// Use [`Self::run_slice`] to get a run's [`ShapedSlice`]. From there, you can interact with slices
/// of shaped text, such as walking [atoms](crate::Atom) (e.g., [`ShapedSlice::atoms_start`]) and
/// [graphemes](crate::Grapheme) (e.g., [`ShapedSlice::graphemes_start`]).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ShapedText {
    runs: Vec<ShapedRun>,
    characters: Vec<Character>,
    shaped_clusters: Vec<ShapedCluster>,
    glyphs: Vec<Glyph>,
    fonts: Vec<FontInstance>,
    normalized_coords: Vec<NormalizedCoord>,
}

impl ShapedText {
    /// Create a reusable [`ShapedText`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Reserve quantized capacity for `additional_chars` characters and clusters, rounding up to a
    /// 16-entry bucket when capacity must grow so recycled [`ShapedText`] buffers absorb small
    /// length deltas (such as counter ticks crossing a digit boundary) without reallocating.
    ///
    /// Out-of-line `glyphs` stay unreserved until a multi-glyph or non-zero-offset cluster
    /// pushes into them, since single-glyph zero-offset clusters inline into [`ShapedCluster`].
    #[inline]
    pub(crate) fn reserve(&mut self, additional_chars: usize) {
        if additional_chars == 0 {
            return;
        }
        let need_chars = self.characters.len().saturating_add(additional_chars);
        if need_chars > self.characters.capacity() {
            let target = need_chars.checked_next_multiple_of(16).unwrap_or(need_chars);
            self.characters.reserve_exact(target - self.characters.len());
        }
        let need_clusters = self.shaped_clusters.len().saturating_add(additional_chars);
        if need_clusters > self.shaped_clusters.capacity() {
            let target = need_clusters
                .checked_next_multiple_of(16)
                .unwrap_or(need_clusters);
            self.shaped_clusters
                .reserve_exact(target - self.shaped_clusters.len());
        }
    }

    /// Clear the result while retaining capacity.
    #[inline]
    pub fn clear(&mut self) {
        self.runs.clear();
        self.characters.clear();
        self.shaped_clusters.clear();
        self.glyphs.clear();
        self.fonts.clear();
        self.normalized_coords.clear();
    }

    /// Get a [`ShapedSlice`] of the run at `run_index`.
    pub fn run_slice(&self, run_index: u32) -> ShapedSlice<'_> {
        let run = &self.runs[run_index as usize];
        ShapedSlice {
            characters: &self.characters,

            shaped_clusters: &self.shaped_clusters,
            glyphs: &self.glyphs,

            clusters: (
                run.shaped_clusters_range.start,
                run.shaped_clusters_range.end,
            ),
        }
    }

    /// The shaped runs.
    ///
    /// Each run contains glyphs that can be rendered with a single font.
    #[inline(always)]
    pub fn runs(&self) -> &[ShapedRun] {
        &self.runs
    }

    /// Escape hatch for `parley` tests that remap style indices to check whether layouts are
    /// otherwise identical. This is not for public consumption!
    #[doc(hidden)]
    #[inline(always)]
    pub fn remap_styles(&mut self, remap: &[u16]) {
        for character in self.characters.iter_mut() {
            character.style_index = remap[character.style_index as usize];
        }
        for shaped_cluster in self.shaped_clusters.iter_mut() {
            shaped_cluster.style_index = remap[shaped_cluster.style_index as usize];
        }
    }

    /// The character data of the text, in logical order.
    ///
    /// [`ShapedRun::characters_range`] indexes into this. The nth [`Character`] corresponds exactly
    /// to the nth character of the source text (in the Unicode scalar value sense). This contains
    /// every character of the source text unless shaping was aborted due to
    /// [`FontSelector::select_font`][crate::FontSelector::select_font] failing to return a font.
    #[inline(always)]
    pub fn characters(&self) -> &[Character] {
        &self.characters
    }

    /// The shaped clusters.
    ///
    /// [`ShapedRun::shaped_clusters_range`] indexes into this.
    #[inline(always)]
    pub fn shaped_clusters(&self) -> &[ShapedCluster] {
        &self.shaped_clusters
    }

    /// The shaped glyphs.
    ///
    /// [`ShapedRun::glyphs_range`] indexes into this.
    #[inline(always)]
    pub fn glyphs(&self) -> &[Glyph] {
        &self.glyphs
    }

    /// The fonts.
    ///
    /// [`ShapedRun::font_index`] indexes into this.
    #[inline(always)]
    pub fn fonts(&self) -> &[FontInstance] {
        &self.fonts
    }

    /// The normalized font coordinates used by runs in this shaped text.
    ///
    /// [`ShapedRun::normalized_coords_range`] splits this into per-run slices.
    #[inline(always)]
    pub fn normalized_coords(&self) -> &[NormalizedCoord] {
        &self.normalized_coords
    }

    /// Allocated capacity of the character buffer (Rune: `vendor/parley_engine.patch`).
    #[doc(hidden)]
    #[inline]
    pub fn characters_capacity(&self) -> usize {
        self.characters.capacity()
    }

    /// Allocated capacity of the shaped cluster buffer (Rune: `vendor/parley_engine.patch`).
    #[doc(hidden)]
    #[inline]
    pub fn shaped_clusters_capacity(&self) -> usize {
        self.shaped_clusters.capacity()
    }

    /// Allocated capacity of the out-of-line glyph buffer (Rune: `vendor/parley_engine.patch`).
    #[doc(hidden)]
    #[inline]
    pub fn glyphs_capacity(&self) -> usize {
        self.glyphs.capacity()
    }

    /// Allocated capacity of the shaped run buffer (Rune: `vendor/parley_engine.patch`).
    #[doc(hidden)]
    #[inline]
    pub fn runs_capacity(&self) -> usize {
        self.runs.capacity()
    }

    /// Allocated capacity of the font table buffer (Rune: `vendor/parley_engine.patch`).
    #[doc(hidden)]
    #[inline]
    pub fn fonts_capacity(&self) -> usize {
        self.fonts.capacity()
    }

    #[expect(clippy::cast_possible_truncation, reason = "Deferred")]
    pub(crate) fn push_run(
        &mut self,
        text: &str,
        range: TextRange,
        segment: &Segment,
        options: &ShapeOptions<'_>,
        char_info: &[CharInfo],
        char_style_indices: &[u16],
        font: &FontInstance,
        glyph_infos: &[harfrust::GlyphInfo],
        glyph_positions: &[harfrust::GlyphPosition],
        normalized_coords: &[harfrust::NormalizedCoord],
        (font_metrics, units_per_em): (FontMetrics, f32),
    ) {
        debug_assert_eq!(
            range.char_range.len(),
            text[range.byte_range.clone()].chars().count(),
            "The claimed character range and the text's covered byte range should agree"
        );

        let normalized_coords_range = {
            let start = self.normalized_coords.len();
            self.normalized_coords.extend(
                normalized_coords
                    .iter()
                    .map(|c| NormalizedCoord::from_bits(c.to_bits())),
            );
            start..self.normalized_coords.len()
        };

        let font_index = self
            .fonts
            .iter()
            .position(|f| f == font)
            .unwrap_or_else(|| {
                let index = self.fonts.len();
                if self.fonts.is_empty() {
                    self.fonts.reserve_exact(1);
                }
                self.fonts.push(font.clone());
                index
            });

        // `HarfRust` returns glyphs in visual order, so we need to process them as such while
        // maintaining logical ordering of clusters.

        let scale_factor = options.font_size / units_per_em;
        let shaped_clusters_start = self.shaped_clusters.len();

        // Push all characters.
        let characters_start = self.characters.len();
        for (((byte_offset, ch), info), style_index) in text[range.byte_range.clone()]
            .char_indices()
            .zip(&char_info[range.char_range.clone()])
            .zip(&char_style_indices[range.char_range.clone()])
        {
            self.characters.push(Character {
                text_byte_start: (range.byte_range.start + byte_offset) as u32,
                style_index: *style_index,
                whitespace: Whitespace::from_char(ch),
                flags: CharacterFlags::new(
                    ch,
                    info.is_word_boundary(),
                    info.is_soft_wrap_opportunity(),
                ),
                grapheme_start: info.is_grapheme_start(),
            });
        }
        // TODO: we force a grapheme break at the start of the run, as itemization could have split
        // a grapheme into two. Ideally, grapheme segmentation should be performed after
        // itemization, at which case this will always be true.
        self.characters[characters_start].grapheme_start = true;

        let glyphs_start = self.glyphs.len();
        if segment.bidi_level.is_ltr() {
            process_shaped_clusters(
                &mut self.shaped_clusters,
                &mut self.glyphs,
                scale_factor,
                glyph_infos.iter(),
                glyph_positions.iter(),
                &self.characters,
                characters_start,
            );
        } else {
            process_shaped_clusters(
                &mut self.shaped_clusters,
                &mut self.glyphs,
                scale_factor,
                glyph_infos.iter().rev(),
                glyph_positions.iter().rev(),
                &self.characters,
                characters_start,
            );
            // Reverse each cluster's glyphs, such that they are in paint order.
            //
            // TODO: could this become a single `reverse` over the range?
            for cluster in &self.shaped_clusters[shaped_clusters_start..] {
                if !cluster.has_inline_glyph() && cluster.glyph_len() > 1 {
                    let start = cluster.glyph_offset as usize;
                    self.glyphs[start..start + cluster.glyph_len() as usize].reverse();
                }
            }
        }

        let shaped_clusters_range = shaped_clusters_start as u32..self.shaped_clusters.len() as u32;
        let run_advance = self.shaped_clusters[shaped_clusters_start..]
            .iter()
            .map(|cluster| cluster.advance)
            .sum();

        if self.runs.is_empty() {
            self.runs.reserve_exact(1);
        }
        self.runs.push(ShapedRun {
            range,
            font_size: options.font_size,
            font_index,
            characters_range: characters_start as u32..self.characters.len() as u32,
            shaped_clusters_range,
            glyphs_range: glyphs_start..self.glyphs.len(),
            normalized_coords_range,
            bidi_level: segment.bidi_level,
            advance: run_advance,
            font_metrics,
        });
    }

    /// Fast single-pass run builder for HarfRust-verified plain-ASCII LTR runs
    /// (Rune: `vendor/parley_engine.patch`), producing bit-for-bit identical [`ShapedText`]
    /// output to [`Self::push_run`] without touching `UnicodeBuffer` or out-of-line `glyphs`.
    #[expect(clippy::cast_possible_truncation, reason = "Deferred")]
    pub(crate) fn push_ascii_run(
        &mut self,
        text: &str,
        range: TextRange,
        segment: &Segment,
        options: &ShapeOptions<'_>,
        char_info: &[CharInfo],
        char_style_indices: &[u16],
        font: &FontInstance,
        table: &AsciiShapeTable,
        (font_metrics, units_per_em): (FontMetrics, f32),
    ) {
        let run_bytes = &text.as_bytes()[range.byte_range.clone()];
        debug_assert_eq!(
            range.char_range.len(),
            run_bytes.len(),
            "ASCII run byte length must equal character count"
        );

        let normalized_coords_range = {
            let start = self.normalized_coords.len();
            self.normalized_coords.extend(
                table
                    .normalized_coords()
                    .iter()
                    .map(|c| NormalizedCoord::from_bits(c.to_bits())),
            );
            start..self.normalized_coords.len()
        };

        let font_index = self
            .fonts
            .iter()
            .position(|f| f == font)
            .unwrap_or_else(|| {
                let index = self.fonts.len();
                if self.fonts.is_empty() {
                    self.fonts.reserve_exact(1);
                }
                self.fonts.push(font.clone());
                index
            });

        let scale_factor = options.font_size / units_per_em;
        let characters_start = self.characters.len();
        let shaped_clusters_start = self.shaped_clusters.len();
        let glyphs_start = self.glyphs.len();
        let byte_base = range.byte_range.start;
        let run_char_info = &char_info[range.char_range.clone()];
        let run_styles = &char_style_indices[range.char_range.clone()];

        let mut run_advance = 0.0_f32;
        for i in 0..run_bytes.len() {
            let b = run_bytes[i];
            let ch = char::from(b);
            let info = run_char_info[i];
            let style_index = run_styles[i];
            let whitespace = Whitespace::from_char(ch);
            let soft_wrap = info.is_soft_wrap_opportunity();
            let grapheme_start = i == 0 || info.is_grapheme_start();

            self.characters.push(Character {
                text_byte_start: (byte_base + i) as u32,
                style_index,
                whitespace,
                flags: CharacterFlags::new(ch, info.is_word_boundary(), soft_wrap),
                grapheme_start,
            });

            let (glyph_offset, glyph_len, inline_glyph, advance) =
                if whitespace == Whitespace::Newline {
                    (glyphs_start as u32, 0_u8, false, 0.0_f32)
                } else {
                    let idx = usize::from(b - 0x20);
                    let mut adv_units = table.base_x_advance(idx);
                    if i + 1 < run_bytes.len() {
                        let next_b = run_bytes[i + 1];
                        if next_b >= 0x20 {
                            adv_units = adv_units.saturating_add(table.pair_delta(b, next_b));
                        }
                    }
                    // Add `0.0` to match `process_shaped_clusters`'s accumulator for `-0.0`.
                    let adv = 0.0_f32 + (adv_units as f32) * scale_factor;
                    run_advance += adv;
                    (u32::from(table.glyph_id(idx)), 1_u8, true, adv)
                };

            let flags = ShapedClusterFlags::new(glyph_len)
                .with_grapheme_start(grapheme_start)
                .with_safe_to_break_before(false)
                .with_inline_glyph(inline_glyph)
                .with_first_char(soft_wrap, whitespace);
            let packed_start = u32::try_from(characters_start + i).unwrap_or(u32::MAX);
            self.shaped_clusters.push(ShapedCluster::new(
                packed_start,
                1,
                style_index,
                glyph_offset,
                flags,
                advance,
            ));
        }

        if self.runs.is_empty() {
            self.runs.reserve_exact(1);
        }
        self.runs.push(ShapedRun {
            range,
            font_size: options.font_size,
            font_index,
            characters_range: characters_start as u32..self.characters.len() as u32,
            shaped_clusters_range: shaped_clusters_start as u32..self.shaped_clusters.len() as u32,
            glyphs_range: glyphs_start..self.glyphs.len(),
            normalized_coords_range,
            bidi_level: segment.bidi_level,
            advance: run_advance,
            font_metrics,
        });
    }

    /// Fast direct run builder for segmented plain-ASCII LTR runs (Rune:
    /// `vendor/parley_engine.patch`), emitting clean intervals directly from `table` without
    /// intermediate `GlyphInfo`/`GlyphPosition` buffers while delegating only verified dirty
    /// spans in `dirty_span_glyphs` (`(d_start, d_end, glyph_end)`) to
    /// `process_shaped_clusters`.
    #[expect(clippy::cast_possible_truncation, reason = "Deferred")]
    pub(crate) fn push_segmented_ascii_run(
        &mut self,
        text: &str,
        range: TextRange,
        segment: &Segment,
        options: &ShapeOptions<'_>,
        char_info: &[CharInfo],
        char_style_indices: &[u16],
        font: &FontInstance,
        table: &AsciiShapeTable,
        dirty_span_glyphs: &[(u32, u32, u32)],
        dirty_glyph_infos: &[harfrust::GlyphInfo],
        dirty_glyph_positions: &[harfrust::GlyphPosition],
        (font_metrics, units_per_em): (FontMetrics, f32),
    ) {
        let run_bytes = &text.as_bytes()[range.byte_range.clone()];
        let n = run_bytes.len();
        debug_assert_eq!(
            range.char_range.len(),
            n,
            "ASCII run byte length must equal character count"
        );

        let normalized_coords_range = {
            let start = self.normalized_coords.len();
            self.normalized_coords.extend(
                table
                    .normalized_coords()
                    .iter()
                    .map(|c| NormalizedCoord::from_bits(c.to_bits())),
            );
            start..self.normalized_coords.len()
        };

        let font_index = self
            .fonts
            .iter()
            .position(|f| f == font)
            .unwrap_or_else(|| {
                let index = self.fonts.len();
                if self.fonts.is_empty() {
                    self.fonts.reserve_exact(1);
                }
                self.fonts.push(font.clone());
                index
            });

        let scale_factor = options.font_size / units_per_em;
        let characters_start = self.characters.len();
        let shaped_clusters_start = self.shaped_clusters.len();
        let glyphs_start = self.glyphs.len();
        let byte_base = range.byte_range.start;
        let run_char_info = &char_info[range.char_range.clone()];
        let run_styles = &char_style_indices[range.char_range.clone()];

        let emit_clean = |characters: &mut Vec<Character>,
                          shaped_clusters: &mut Vec<ShapedCluster>,
                          glyphs_len: usize,
                          c_start: usize,
                          c_end: usize| {
            for i in c_start..c_end {
                let b = run_bytes[i];
                let ch = char::from(b);
                let info = run_char_info[i];
                let style_index = run_styles[i];
                let whitespace = Whitespace::from_char(ch);
                let soft_wrap = info.is_soft_wrap_opportunity();
                let grapheme_start = i == 0 || info.is_grapheme_start();

                characters.push(Character {
                    text_byte_start: (byte_base + i) as u32,
                    style_index,
                    whitespace,
                    flags: CharacterFlags::new(ch, info.is_word_boundary(), soft_wrap),
                    grapheme_start,
                });

                let (glyph_offset, glyph_len, inline_glyph, advance) =
                    if whitespace == Whitespace::Newline {
                        (glyphs_len as u32, 0_u8, false, 0.0_f32)
                    } else {
                        let idx = usize::from(b - 0x20);
                        let mut adv_units = table.base_x_advance(idx);
                        if i + 1 < n {
                            let next_b = run_bytes[i + 1];
                            if next_b >= 0x20 {
                                adv_units = adv_units.saturating_add(table.pair_delta(b, next_b));
                            }
                        }
                        // Add `0.0` to match `process_shaped_clusters`'s accumulator for `-0.0`.
                        let adv = 0.0_f32 + (adv_units as f32) * scale_factor;
                        (u32::from(table.glyph_id(idx)), 1_u8, true, adv)
                    };

                let flags = ShapedClusterFlags::new(glyph_len)
                    .with_grapheme_start(grapheme_start)
                    .with_safe_to_break_before(false)
                    .with_inline_glyph(inline_glyph)
                    .with_first_char(soft_wrap, whitespace);
                let packed_start = u32::try_from(characters_start + i).unwrap_or(u32::MAX);
                shaped_clusters.push(ShapedCluster::new(
                    packed_start,
                    1,
                    style_index,
                    glyph_offset,
                    flags,
                    advance,
                ));
            }
        };

        let mut cursor = 0_usize;
        let mut g_start = 0_usize;
        for &(d_start_u32, d_end_u32, g_end_u32) in dirty_span_glyphs {
            let d_start = d_start_u32 as usize;
            let d_end = d_end_u32 as usize;
            let g_end = g_end_u32 as usize;
            if cursor < d_start {
                emit_clean(
                    &mut self.characters,
                    &mut self.shaped_clusters,
                    self.glyphs.len(),
                    cursor,
                    d_start,
                );
            }
            for i in d_start..d_end {
                let ch = char::from(run_bytes[i]);
                let info = run_char_info[i];
                let style_index = run_styles[i];
                let soft_wrap = info.is_soft_wrap_opportunity();
                self.characters.push(Character {
                    text_byte_start: (byte_base + i) as u32,
                    style_index,
                    whitespace: Whitespace::from_char(ch),
                    flags: CharacterFlags::new(ch, info.is_word_boundary(), soft_wrap),
                    grapheme_start: i == 0 || info.is_grapheme_start(),
                });
            }
            process_shaped_clusters(
                &mut self.shaped_clusters,
                &mut self.glyphs,
                scale_factor,
                dirty_glyph_infos[g_start..g_end].iter(),
                dirty_glyph_positions[g_start..g_end].iter(),
                &self.characters,
                characters_start + d_start,
            );
            cursor = d_end;
            g_start = g_end;
        }
        if cursor < n {
            emit_clean(
                &mut self.characters,
                &mut self.shaped_clusters,
                self.glyphs.len(),
                cursor,
                n,
            );
        }

        let shaped_clusters_range = shaped_clusters_start as u32..self.shaped_clusters.len() as u32;
        let run_advance = self.shaped_clusters[shaped_clusters_start..]
            .iter()
            .map(|cluster| cluster.advance)
            .sum();

        if self.runs.is_empty() {
            self.runs.reserve_exact(1);
        }
        self.runs.push(ShapedRun {
            range,
            font_size: options.font_size,
            font_index,
            characters_range: characters_start as u32..self.characters.len() as u32,
            shaped_clusters_range,
            glyphs_range: glyphs_start..self.glyphs.len(),
            normalized_coords_range,
            bidi_level: segment.bidi_level,
            advance: run_advance,
            font_metrics,
        });
    }
}

/// One shaped run, belonging to a [`ShapedText`].
#[derive(Clone, Debug, PartialEq)]
pub struct ShapedRun {
    /// The range of text this run corresponds to.
    pub range: TextRange,
    /// Font size.
    pub font_size: f32,
    /// This run's font, as an index into [`ShapedText::fonts`].
    //
    // Note: We carry the font index instead of having `ShapedRun` carry `Arc<FontInstance>`,
    // meaning `ShapedRun` could become `Copy` once we have access to `core::range::Range`.
    pub font_index: usize,
    /// This run's characters, as a range into [`ShapedText::characters`].
    pub characters_range: Range<u32>,
    /// This run's shaped clusters, as a range into [`ShapedText::shaped_clusters`].
    pub shaped_clusters_range: Range<u32>,
    /// This run's glyphs, as a range into [`ShapedText::glyphs`].
    pub glyphs_range: Range<usize>,
    /// The normalized variation coords of this run, as a range into [`ShapedText::normalized_coords`].
    pub normalized_coords_range: Range<usize>,
    /// The bidi level of the run.
    pub bidi_level: BidiLevel,
    /// Total advance of the run.
    pub advance: f32,
    /// The font metrics of this run.
    pub font_metrics: FontMetrics,
}

/// Processes shaped glyphs from `HarfRust` and converts them into `ShapedCluster` and `Glyph`.
///
/// # Parameters
///
/// ## Output Parameters (mutated by this function):
/// * `shaped_clusters` - Vector where new `ShapedCluster` entries will be pushed.
/// * `glyphs` - Vector where new `Glyph` entries will be pushed. Note: single-glyph clusters
///   with zero offsets are inlined directly into `ShapedCluster`.
///
/// ## Input Parameters:
/// * `scale_factor` - Scaling factor used to convert font units to the target size.
/// * `glyph_infos` - `HarfRust` glyph information in logical order (i.e., reversed for RTL runs).
/// * `glyph_positions` - `HarfRust` glyph positioning data in logical order (i.e., reversed for RTL
///   runs).
/// * `characters` must contain the shaped characters whose clusters we're now processing, starting at
///   index `characters_start`.
/// * `characters_start` - See `characters`.
fn process_shaped_clusters<'a>(
    shaped_clusters: &mut Vec<ShapedCluster>,
    glyphs: &mut Vec<Glyph>,
    scale_factor: f32,
    glyph_infos: impl Iterator<Item = &'a harfrust::GlyphInfo>,
    glyph_positions: impl Iterator<Item = &'a harfrust::GlyphPosition>,
    characters: &[Character],
    characters_start: usize,
) {
    struct Cluster {
        id: u32,
        characters_start: usize,
        glyphs_start: usize,
        glyphs: u32,
        inline_glyph: Option<Glyph>,
        advance: f32,
    }

    /// Flush `cluster`, whose characters end at `char_end`, onto `shaped_clusters`.
    ///
    /// A pathological cluster spanning more than [`ShapedCluster::MAX_CHAR_LEN`] (511) characters
    /// is split into contiguous chunks of at most `MAX_CHAR_LEN` characters: the first chunk
    /// carries the cluster's glyphs and advance, and continuation chunks carry zero glyphs and
    /// zero advance while preserving each chunk's first-character flags.
    #[expect(clippy::cast_possible_truncation, reason = "Deferred")]
    fn flush(
        cluster: &mut Cluster,
        char_end: usize,
        characters: &[Character],
        shaped_clusters: &mut Vec<ShapedCluster>,
    ) {
        let mut chunk_start = cluster.characters_start;
        let mut first_chunk = true;
        loop {
            let chunk_end = chunk_start
                .saturating_add(ShapedCluster::MAX_CHAR_LEN)
                .min(char_end);
            let first_character = &characters[chunk_start];
            let (glyph_offset, glyph_len, inline_glyph, advance) = if first_chunk {
                first_chunk = false;
                let is_newline = first_character.whitespace == Whitespace::Newline;
                if is_newline {
                    // Elide glyphs of newlines.
                    (cluster.glyphs_start as u32, 0, false, 0.)
                } else if let Some(inline_glyph) = cluster.inline_glyph.take() {
                    (inline_glyph.id, 1, true, cluster.advance)
                } else {
                    (
                        cluster.glyphs_start as u32,
                        cluster.glyphs as u8,
                        false,
                        cluster.advance,
                    )
                }
            } else {
                (cluster.glyphs_start as u32, 0, false, 0.)
            };

            let char_len = chunk_end.saturating_sub(chunk_start);
            let flags = ShapedClusterFlags::new(glyph_len)
                .with_grapheme_start(first_character.grapheme_start)
                // TODO: fill with actual shaping data (`parley` currently just ignores this)
                .with_safe_to_break_before(false)
                .with_inline_glyph(inline_glyph)
                .with_first_char(
                    first_character.flags.is_soft_wrap_opportunity(),
                    first_character.whitespace,
                );
            let packed_start = u32::try_from(chunk_start).unwrap_or(u32::MAX);
            shaped_clusters.push(ShapedCluster::new(
                packed_start,
                char_len as u32,
                first_character.style_index,
                glyph_offset,
                flags,
                advance,
            ));

            if chunk_end >= char_end {
                break;
            }
            chunk_start = chunk_end;
        }
    }

    let mut cluster = Cluster {
        id: 0,
        characters_start,
        glyphs_start: glyphs.len(),
        glyphs: 0,
        inline_glyph: None,
        advance: 0.,
    };

    for (glyph_info, glyph_pos) in glyph_infos.zip(glyph_positions) {
        if glyph_info.cluster != cluster.id {
            let char_end = characters_start + glyph_info.cluster as usize;
            flush(&mut cluster, char_end, characters, shaped_clusters);

            cluster = Cluster {
                id: glyph_info.cluster,
                characters_start: char_end,
                glyphs_start: glyphs.len(),
                glyphs: 0,
                inline_glyph: None,
                advance: 0.,
            };
        }

        let glyph = Glyph {
            id: glyph_info.glyph_id,
            x: (glyph_pos.x_offset as f32) * scale_factor,
            // Convert from font space (Y-up) to layout space (Y-down)
            y: -(glyph_pos.y_offset as f32) * scale_factor,
            advance: (glyph_pos.x_advance as f32) * scale_factor,
        };
        if cluster.glyphs == 0 && glyph.x == 0. && glyph.y == 0. {
            // Defer this potential zero-offset, single glyph cluster
            cluster.inline_glyph = Some(glyph);
        } else {
            if let Some(pending_glyph) = cluster.inline_glyph.take() {
                glyphs.push(pending_glyph);
            }
            glyphs.push(glyph);
        }
        cluster.advance += glyph.advance;
        cluster.glyphs += 1;
    }

    // Flush the final cluster.
    flush(&mut cluster, characters.len(), characters, shaped_clusters);
}

#[cfg(test)]
mod tests {
    use alloc::{sync::Arc, vec, vec::Vec};

    use fontique::Synthesis;
    use linebender_resource_handle::{Blob, FontData};

    use crate::{
        Analysis, AnalysisOptions, Analyzer, FontInstance, FontInstanceRef, FontSelector,
        ShapeOptions, Shaper,
        itemize::{Item, Segment},
        shape::CharCluster,
    };

    use super::ShapedText;

    const ROBOTO: &[u8] =
        include_bytes!("../../../parley_dev/assets/fonts/roboto_fonts/Roboto-Regular.ttf");
    const NOTO_KUFI_ARABIC: &[u8] =
        include_bytes!("../../../parley_dev/assets/fonts/noto_fonts/NotoKufiArabic-Regular.otf");
    const NOTO_COLOR_EMOJI: &[u8] = include_bytes!(
        "../../../parley_dev/assets/fonts/noto_color_emoji/NotoColorEmoji-Subset.ttf"
    );

    /// A [`FontSelector`] shaping everything with a single font.
    struct SingleFont(FontInstance);

    impl FontSelector for SingleFont {
        fn select_font(
            &mut self,
            _item: &Segment,
            _options: &ShapeOptions<'_>,
            _cluster: &mut CharCluster,
        ) -> Option<FontInstanceRef<'_>> {
            Some(self.0.as_ref())
        }
    }

    /// A [`FontSelector`] shaping clusters starting with a particular character with one font, and
    /// all other clusters with another, to split the text into runs at that character.
    struct FontForChar {
        ch: char,
        font: FontInstance,
        other_font: FontInstance,
    }

    impl FontSelector for FontForChar {
        fn select_font(
            &mut self,
            _segment: &Segment,
            _options: &ShapeOptions<'_>,
            cluster: &mut CharCluster,
        ) -> Option<FontInstanceRef<'_>> {
            if cluster.chars()[0].ch == self.ch {
                Some(self.font.as_ref())
            } else {
                Some(self.other_font.as_ref())
            }
        }
    }

    fn analyze(text: &str) -> Analysis {
        let mut analysis = Analysis::new();
        Analyzer::new().analyze(
            text,
            &AnalysisOptions {
                line_break: &[],
                line_break_override: None,
                ..AnalysisOptions::default()
            },
            &mut analysis,
        );
        analysis
    }

    fn font_instance(font_data: &'static [u8]) -> FontInstance {
        FontInstance {
            font: FontData::new(Blob::new(Arc::new(font_data)), 0),
            synthesis: Synthesis::default(),
        }
    }

    fn shape_with_font(text: &str, font_data: &'static [u8]) -> ShapedText {
        shape_with_font_selector(text, SingleFont(font_instance(font_data)))
    }

    fn shape_with_font_selector(text: &str, select_font: impl FontSelector) -> ShapedText {
        let analysis = analyze(text);
        let mut shaper = Shaper::default();
        let mut shaped = ShapedText::new();

        let char_style_indices = vec![0; text.chars().count()];
        let items = [Item {
            char_end: text.chars().count().try_into().unwrap(),
            options: ShapeOptions {
                font_size: 32.0,
                language: None,
                features: &[],
                variations: &[],
            },
        }];
        shaper.shape_text(
            text,
            &analysis,
            &char_style_indices,
            items,
            select_font,
            &mut shaped,
        );
        shaped
    }

    /// A run can shape into no glyphs at all: `HarfRust` normally shapes `default-ignorable`
    /// characters (like a soft-hyphen) into a space glyph with zero advance, but if the space glyph
    /// is not available, it just deletes the character.
    ///
    /// This checks whether we handle that.
    #[test]
    fn run_without_glyphs_is_kept() {
        // The soft hyphen is `default-ignorable`, and is a grapheme of its own, so font selection
        // gives it a run of its own.
        let shaped = shape_with_font_selector(
            "a\u{00AD}b",
            FontForChar {
                ch: '\u{00AD}',
                // Our Noto Color Emoji subset has no space character.
                font: font_instance(NOTO_COLOR_EMOJI),
                other_font: font_instance(ROBOTO),
            },
        );

        assert_eq!(
            shaped.characters().iter().count(),
            3,
            "the characters of a run without glyphs are shaped"
        );
        let [a, soft_hyphen, b] = shaped.runs() else {
            panic!("expected three runs, got {}", shaped.runs().len());
        };
        assert_eq!(a.characters_range, 0..1);
        assert_eq!(soft_hyphen.characters_range, 1..2);
        assert_eq!(b.characters_range, 2..3);

        assert!(soft_hyphen.glyphs_range.is_empty());
        assert_eq!(soft_hyphen.advance, 0.);

        // The soft-hyphen's run should have a single cluster, and it must be without glyphs.
        let clusters = shaped.run_slice(1).shaped_clusters();
        assert_eq!(clusters.len(), 1);
        assert_eq!(clusters[0].glyph_len(), 0);
        assert_eq!(clusters[0].chars_range(), 1..2);
    }

    #[test]
    fn single_cluster_run_advance_matches_its_cluster() {
        let shaped = shape_with_font("A", ROBOTO);
        let run = &shaped.runs()[0];
        let cluster = &shaped.shaped_clusters()[run.shaped_clusters_range.start as usize];

        assert!(cluster.advance > 0.0);
        assert_eq!(run.advance, cluster.advance);
    }

    /// [U+0600 U+0623 U+064F] is a single grapheme in text-wide segmentation, but U+0600 has
    /// bidi class AN while the following characters resolve to a different bidi level, so
    /// itemization splits the grapheme into the items [U+0600] [U+0623 U+064F]. The item
    /// boundary forces a grapheme start on U+0623.
    #[test]
    fn one_grapheme_split_across_items() {
        let shaped = shape_with_font("\u{0600}\u{0623}\u{064F}", NOTO_KUFI_ARABIC);

        let grapheme_starts: Vec<bool> =
            shaped.characters.iter().map(|c| c.grapheme_start).collect();
        assert_eq!(grapheme_starts, [true, true, false]);

        let clusters: Vec<(u32, u32, bool)> = shaped
            .shaped_clusters
            .iter()
            .map(|c| {
                (
                    c.chars_range().start,
                    c.chars_range().end,
                    c.is_grapheme_start(),
                )
            })
            .collect();
        assert_eq!(clusters, [(0, 1, true), (1, 3, true)]);
    }

    /// "ffi" is three graphemes but shapes into one cluster.
    #[test]
    fn three_graphemes_one_cluster() {
        let shaped = shape_with_font("ffi", ROBOTO);

        let grapheme_starts: Vec<bool> =
            shaped.characters.iter().map(|c| c.grapheme_start).collect();
        assert_eq!(grapheme_starts, [true, true, true]);

        let clusters: Vec<(u32, u32, bool)> = shaped
            .shaped_clusters
            .iter()
            .map(|c| {
                (
                    c.chars_range().start,
                    c.chars_range().end,
                    c.is_grapheme_start(),
                )
            })
            .collect();
        assert_eq!(clusters, [(0, 3, true)]);
    }

    #[test]
    fn newlines_removed() {
        for newline in ["\n", "\r", "\u{2028}", "\u{2029}"] {
            let shaped = shape_with_font(&alloc::format!("a{newline}b"), ROBOTO);

            let index = shaped
                .shaped_clusters
                .iter()
                .position(|cluster| cluster.chars_range().start == 1)
                .unwrap();
            let newline_cluster = &shaped.shaped_clusters[index];
            assert_eq!(newline_cluster.glyph_len(), 0, "newline glyphs are removed");
            assert_eq!(newline_cluster.advance, 0., "newline advance is set to 0");
        }
    }

    /// An itemization boundary forces a cluster break in shaping, and must force a grapheme start.
    #[test]
    fn item_boundaries_force_grapheme_start() {
        // Two regional indicators forming a single flag grapheme...
        let text = "\u{1F1E6}\u{1F1E7}";
        let char_style_indices = vec![0; text.chars().count()];
        let analysis = analyze(text);
        assert_eq!(
            analysis
                .char_info()
                .iter()
                .map(|info| info.is_grapheme_start())
                .collect::<Vec<_>>(),
            [true, false]
        );

        let font = font_instance(ROBOTO);
        let mut shaper = Shaper::default();
        let mut shaped = ShapedText::new();

        // ...split over two items.
        let items = [
            Item {
                char_end: 1,
                options: ShapeOptions {
                    font_size: 32.0,
                    language: None,
                    features: &[],
                    variations: &[],
                },
            },
            Item {
                char_end: text.chars().count().try_into().unwrap(),
                options: ShapeOptions {
                    font_size: 32.0,
                    language: None,
                    features: &[],
                    variations: &[],
                },
            },
        ];
        shaper.shape_text(
            text,
            &analysis,
            &char_style_indices,
            items,
            SingleFont(font),
            &mut shaped,
        );

        let grapheme_starts: Vec<bool> =
            shaped.characters.iter().map(|c| c.grapheme_start).collect();
        assert_eq!(grapheme_starts, [true, true]);

        // But note that, had we had three regional indicator symbols, like `[R0 R1 R2]` itemized as
        // `[R0] [R1 R2]`, the last pair should form a single grapheme. We don't do that currently.
    }
}
