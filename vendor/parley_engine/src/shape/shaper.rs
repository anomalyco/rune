// Copyright 2026 the Parley Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Shaping of text.

use alloc::vec::Vec;
use core::mem;
use core::sync::atomic::{AtomicUsize, Ordering};
use harfrust::ShapeOptions as HarfShapeOptions;
use linebender_resource_handle::{Blob, FontData};
use parlance::{FontFeature, FontVariation, Language};

use crate::shape::ascii_table;
use crate::shape::shaped_text::FontMetrics;
use crate::{
    Analysis, CharInfo, ShapedText,
    itemize::{Item, Segment, TextRange},
    lru_cache::LruCache,
    shape::{CharCluster, cache},
};

/// Shaping options for one item.
///
/// These are styling options relevant for shaping. They're styling, in that they're not derived
/// from the underlying text. When you [shape the text][`Shaper::shape_text`], you should split the
/// text into [`Item`]s at the points where these options change.
#[derive(Debug)]
pub struct ShapeOptions<'a> {
    /// The font size to shape the item with.
    pub font_size: f32,
    /// The language to shape the item with.
    pub language: Option<Language>,
    /// The font features to shape the item with.
    ///
    /// If there are font features with duplicate [tags][`FontFeature::tag`], later values override
    /// earlier values.
    pub features: &'a [FontFeature],
    /// The font variations that are constant over an item.
    pub variations: &'a [FontVariation],
}

/// The font instance to shape an item with.
#[derive(Clone, Debug, PartialEq)]
pub struct FontInstance {
    /// The font.
    pub font: FontData,
    /// Font synthesis suggestions.
    // TODO: Synthesis carries more than we need, and ties us to `fontique`. We can likely change
    // this to opaque user data.
    pub synthesis: fontique::Synthesis,
}

impl FontInstance {
    /// Borrow this font instance.
    #[inline]
    pub fn as_ref(&self) -> FontInstanceRef<'_> {
        FontInstanceRef {
            data: &self.font.data,
            index: self.font.index,
            synthesis: &self.synthesis,
        }
    }
}

/// A borrowed [`FontInstance`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FontInstanceRef<'a> {
    /// Blob containing the content of the font file.
    pub data: &'a Blob<u8>,
    /// Index of the font in a collection, or 0 for a single font.
    pub index: u32,
    /// Font synthesis suggestions.
    pub synthesis: &'a fontique::Synthesis,
}

impl From<FontInstanceRef<'_>> for FontInstance {
    #[inline]
    fn from(font: FontInstanceRef<'_>) -> Self {
        Self {
            font: FontData {
                data: font.data.clone(),
                index: font.index,
            },
            synthesis: *font.synthesis,
        }
    }
}

static TOTAL_SHAPER_BYTES: AtomicUsize = AtomicUsize::new(0);

/// Retained-capacity ceiling for segmented ASCII dirty-glyph scratch once oversized work subsides
/// (Rune: `vendor/parley_engine.patch`).
const SEG_SCRATCH_SHRINK_CAP: usize = 4_096;
/// Consecutive `<= SEG_SCRATCH_SHRINK_CAP`-char `shape_text` calls before shrinking oversized
/// segmented ASCII scratch buffers back to [`SEG_SCRATCH_SHRINK_CAP`].
const SEG_OVERSIZED_QUIET_LIMIT: u8 = 32;

fn shrink_oversized_seg_scratch(
    seg_glyph_infos: &mut Vec<harfrust::GlyphInfo>,
    seg_glyph_positions: &mut Vec<harfrust::GlyphPosition>,
    seg_oversized_quiet_runs: &mut u8,
) -> bool {
    if seg_glyph_infos.capacity() <= SEG_SCRATCH_SHRINK_CAP
        && seg_glyph_positions.capacity() <= SEG_SCRATCH_SHRINK_CAP
    {
        return false;
    }
    seg_glyph_infos.clear();
    seg_glyph_positions.clear();
    seg_glyph_infos.shrink_to(SEG_SCRATCH_SHRINK_CAP);
    seg_glyph_positions.shrink_to(SEG_SCRATCH_SHRINK_CAP);
    *seg_oversized_quiet_runs = 0;
    true
}

#[cfg(feature = "std")]
struct AsciiFontHint {
    font: FontInstance,
    coverage_mask: u128,
}

#[cfg(feature = "std")]
std::thread_local! {
    static ASCII_FONT_HINT: core::cell::RefCell<Option<AsciiFontHint>> =
        const { core::cell::RefCell::new(None) };
}

#[inline]
fn match_ascii_font_hint(used_mask: u128, style_indices: &[u16]) -> Option<FontInstance> {
    #[cfg(feature = "std")]
    {
        if used_mask == 0 {
            return None;
        }
        ASCII_FONT_HINT.with(|slot| {
            let borrow = slot.borrow();
            let hint = borrow.as_ref()?;
            if (used_mask & !hint.coverage_mask) != 0 {
                return None;
            }
            let first = *style_indices.first()?;
            style_indices
                .iter()
                .all(|&s| s == first)
                .then(|| hint.font.clone())
        })
    }
    #[cfg(not(feature = "std"))]
    {
        let _ = (used_mask, style_indices);
        None
    }
}

/// Reusable scratch to shape text using [`Self::shape_text`].
pub struct Shaper {
    shape_data_cache: LruCache<cache::ShapeDataKey, harfrust::ShaperData>,
    shape_instance_cache: LruCache<cache::ShapeInstanceId, harfrust::ShaperInstance>,
    shape_plan_cache: LruCache<cache::ShapePlanId, harfrust::ShapePlan>,
    /// Each run's font metrics and units per em (Rune: `vendor/parley_engine.patch`).
    run_metrics_cache: LruCache<cache::RunMetricsId, (FontMetrics, f32)>,
    /// Lazily verified per-`ShapePlan` ASCII shaping fast-path tables
    /// (Rune: `vendor/parley_engine.patch`).
    ascii_table_cache: cache::AsciiTableCache,
    ascii_fast_path_enabled: bool,
    ascii_table_hits: usize,
    unicode_buffer: Option<harfrust::UnicodeBuffer>,
    seg_glyph_infos: Vec<harfrust::GlyphInfo>,
    seg_glyph_positions: Vec<harfrust::GlyphPosition>,
    seg_span_glyphs: Vec<(u32, u32, u32)>,
    seg_oversized_quiet_runs: u8,
    features: Vec<harfrust::Feature>,
    char_cluster: CharCluster,
    peak_buffer_chars: usize,
    reported_bytes: usize,
}

impl Default for Shaper {
    fn default() -> Self {
        const MAX_SHAPE_DATA_ENTRIES: usize = 12;
        const MAX_SHAPE_INSTANCE_ENTRIES: usize = 12;
        const MAX_SHAPE_PLAN_ENTRIES: usize = 12;
        const MAX_RUN_METRICS_ENTRIES: usize = 16;
        const MAX_ASCII_TABLE_ENTRIES: usize = 12;
        Self {
            shape_data_cache: LruCache::new(MAX_SHAPE_DATA_ENTRIES),
            shape_instance_cache: LruCache::new(MAX_SHAPE_INSTANCE_ENTRIES),
            shape_plan_cache: LruCache::new(MAX_SHAPE_PLAN_ENTRIES),
            run_metrics_cache: LruCache::new(MAX_RUN_METRICS_ENTRIES),
            ascii_table_cache: cache::AsciiTableCache::new(MAX_ASCII_TABLE_ENTRIES),
            ascii_fast_path_enabled: true,
            ascii_table_hits: 0,
            unicode_buffer: Some(harfrust::UnicodeBuffer::new()),
            seg_glyph_infos: Vec::new(),
            seg_glyph_positions: Vec::new(),
            seg_span_glyphs: Vec::new(),
            seg_oversized_quiet_runs: 0,
            features: Vec::new(),
            char_cluster: CharCluster::default(),
            peak_buffer_chars: 0,
            reported_bytes: 0,
        }
    }
}

impl Drop for Shaper {
    fn drop(&mut self) {
        if self.reported_bytes > 0 {
            TOTAL_SHAPER_BYTES.fetch_sub(self.reported_bytes, Ordering::Relaxed);
            self.reported_bytes = 0;
        }
    }
}

impl core::fmt::Debug for Shaper {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Shaper").finish_non_exhaustive()
    }
}

impl Shaper {
    /// Approximate heap bytes retained by this shaper's LRU caches and scratch buffers
    /// (Rune: `vendor/parley_engine.patch`).
    pub fn retained_bytes(&self) -> usize {
        // Conservative per-entry Rust-heap overhead for opaque HarfRust `OtCache`/`AatCache`
        // lookup tables inside `ShaperData` and `hb_ot_map_t` vectors inside `ShapePlan`.
        const SHAPE_DATA_OVERHEAD: usize = 8_192;
        const SHAPE_PLAN_OVERHEAD: usize = 1_024;

        let shape_data = self.shape_data_cache.retained_vec_bytes()
            + self.shape_data_cache.len() * SHAPE_DATA_OVERHEAD;
        let shape_instances = self.shape_instance_cache.retained_vec_bytes()
            + self
                .shape_instance_cache
                .entries()
                .iter()
                .map(|e| e.id.heap_bytes())
                .sum::<usize>();
        let shape_plans = self.shape_plan_cache.retained_vec_bytes()
            + self.shape_plan_cache.len() * SHAPE_PLAN_OVERHEAD
            + self
                .shape_plan_cache
                .entries()
                .iter()
                .map(|e| e.id.heap_bytes())
                .sum::<usize>();
        let run_metrics = self.run_metrics_cache.retained_vec_bytes()
            + self
                .run_metrics_cache
                .entries()
                .iter()
                .map(|e| e.id.heap_bytes())
                .sum::<usize>();
        let ascii_caches = self.ascii_table_cache.retained_bytes();
        let seg_scratch = self.seg_glyph_infos.capacity() * size_of::<harfrust::GlyphInfo>()
            + self.seg_glyph_positions.capacity() * size_of::<harfrust::GlyphPosition>()
            + self.seg_span_glyphs.capacity() * size_of::<(u32, u32, u32)>();
        let features = self.features.capacity() * size_of::<harfrust::Feature>();
        let char_cluster = self.char_cluster.retained_bytes();
        let unicode_buffer = self.peak_buffer_chars
            * (size_of::<harfrust::GlyphInfo>() + size_of::<harfrust::GlyphPosition>());

        shape_data
            + shape_instances
            + shape_plans
            + run_metrics
            + ascii_caches
            + seg_scratch
            + features
            + char_cluster
            + unicode_buffer
    }

    /// Total approximate heap bytes retained across all live [`Self`] instances
    /// (Rune: `vendor/parley_engine.patch`).
    #[inline]
    pub fn total_retained_bytes() -> usize {
        TOTAL_SHAPER_BYTES.load(Ordering::Relaxed)
    }

    /// Enables or disables the verified `AsciiShapeTable` fast path for differential testing
    /// against full HarfRust shaping (Rune: `vendor/parley_engine.patch`).
    #[doc(hidden)]
    #[inline]
    pub fn set_ascii_fast_path_enabled(&mut self, enabled: bool) {
        self.ascii_fast_path_enabled = enabled;
    }

    /// Number of shaped runs served by `AsciiShapeTable` on this shaper instance
    /// (Rune: `vendor/parley_engine.patch`).
    #[doc(hidden)]
    #[inline]
    pub fn ascii_table_hits(&self) -> usize {
        self.ascii_table_hits
    }

    /// Runs `f` with a verified single-face ASCII font hint for uniform-style plain-ASCII
    /// segments (Rune: `vendor/parley_engine.patch`).
    ///
    /// When [`FontSelector::select_ascii_run`] returns `None` on a uniform-style plain-ASCII
    /// segment whose `used_mask` is a subset of `coverage_mask`, shaping resolves the entire
    /// segment to `font` in one check without per-grapheme [`FontSelector::select_font`] calls.
    /// Needs `std`.
    pub fn with_ascii_font_hint<R>(
        font: &FontInstance,
        coverage_mask: u128,
        f: impl FnOnce() -> R,
    ) -> R {
        #[cfg(feature = "std")]
        {
            struct Reset(Option<AsciiFontHint>);
            impl Drop for Reset {
                fn drop(&mut self) {
                    ASCII_FONT_HINT.with(|slot| *slot.borrow_mut() = self.0.take());
                }
            }
            let prev = ASCII_FONT_HINT.with(|slot| {
                slot.borrow_mut().replace(AsciiFontHint {
                    font: font.clone(),
                    coverage_mask,
                })
            });
            let _reset = Reset(prev);
            f()
        }
        #[cfg(not(feature = "std"))]
        {
            let _ = (font, coverage_mask);
            f()
        }
    }

    fn sync_retained_bytes(&mut self) {
        let bytes = self.retained_bytes();
        if bytes > self.reported_bytes {
            TOTAL_SHAPER_BYTES.fetch_add(bytes - self.reported_bytes, Ordering::Relaxed);
        } else if bytes < self.reported_bytes {
            TOTAL_SHAPER_BYTES.fetch_sub(self.reported_bytes - bytes, Ordering::Relaxed);
        }
        self.reported_bytes = bytes;
    }

    /// Shape text into glyphs, overwriting `shaped_text`.
    ///
    /// The `text` passed in must be the same as used for producing `analysis`.
    ///
    /// This uses the items returned by `items`, and further itemizes the text into
    /// individually-shapeable segments of constant bidi level and script. `items` should be used to
    /// split on properties like shaping-relevant style changes (e.g., font size) or properties like
    /// language.
    ///
    /// `char_style_indices` holds per-character style indices; these are copied onto
    /// [`Character`][super::Character] and [`ShapedCluster`][super::ShapedCluster]. A shaped
    /// cluster's style index is that of its logically first constituent character.
    ///
    /// Characters that don't have a particular script have their script resolved based on
    /// surrounding context (see [`Segment::script`]).
    ///
    /// Each segment is then broken into runs of maximal sequences of character clusters for which
    /// `select_font` returns the same font.
    ///
    /// # Panics
    ///
    /// Panics if `items` does not cover the entire source text, or the font returned by
    /// `select_font` is malformed.
    pub fn shape_text<'options>(
        &mut self,
        text: &str,
        analysis: &Analysis,
        // TODO: rename to something like `user_data` (s.t. we don't assume it's a style per se).
        char_style_indices: &[u16],
        items: impl IntoIterator<Item = Item<'options>>,
        mut select_font: impl FontSelector,
        shaped_text: &mut ShapedText,
    ) {
        let char_count = analysis.char_info().len();
        if char_count > SEG_SCRATCH_SHRINK_CAP {
            self.seg_oversized_quiet_runs = 0;
        }
        shaped_text.clear();
        shaped_text.reserve(char_count);

        debug_assert_eq!(
            char_style_indices.len(),
            char_count,
            "The number of character style indices must be equal to the character count"
        );

        let features_cap_before = self.features.capacity();
        let cluster_bytes_before = self.char_cluster.retained_bytes();
        let mut shaper_grew = false;
        let text_is_plain_ascii = ascii_table::is_plain_ascii_text(text.as_bytes());

        let mut previous_item_end = 0;
        let mut itemizer = analysis.itemize(text);

        for item in items {
            assert!(
                item.char_end > previous_item_end,
                "item ends must be strictly increasing"
            );
            assert!(
                item.char_end as usize <= char_count,
                "items must not span past the text"
            );

            loop {
                let segment = itemizer
                    .next_up_to(item.char_end as usize)
                    .expect("A segment must be yielded, given items tile the full text exactly");

                if shape_segment(
                    self,
                    text,
                    text_is_plain_ascii,
                    &segment,
                    &item.options,
                    &mut select_font,
                    analysis.char_info(),
                    char_style_indices,
                    shaped_text,
                    &mut shaper_grew,
                )
                .is_err()
                {
                    // Abort on error. This happens iff `FontSelector::select_font` failed to return a
                    // font. By aborting we ensure `ShapedText` covers the source text contiguously (as
                    // we need a font to construct `ShapedRun`).
                    if shaper_grew
                        || self.features.capacity() != features_cap_before
                        || self.char_cluster.retained_bytes() != cluster_bytes_before
                    {
                        self.sync_retained_bytes();
                    }
                    return;
                }

                debug_assert!(
                    segment.range.char_range.end <= item.char_end as usize,
                    "Segments must not span past the item."
                );
                if segment.range.char_range.end == item.char_end as usize {
                    break;
                }
            }

            previous_item_end = item.char_end;
        }

        if char_count <= SEG_SCRATCH_SHRINK_CAP
            && (self.seg_glyph_infos.capacity() > SEG_SCRATCH_SHRINK_CAP
                || self.seg_glyph_positions.capacity() > SEG_SCRATCH_SHRINK_CAP)
        {
            self.seg_oversized_quiet_runs = self.seg_oversized_quiet_runs.saturating_add(1);
            if self.seg_oversized_quiet_runs >= SEG_OVERSIZED_QUIET_LIMIT
                && shrink_oversized_seg_scratch(
                    &mut self.seg_glyph_infos,
                    &mut self.seg_glyph_positions,
                    &mut self.seg_oversized_quiet_runs,
                )
            {
                shaper_grew = true;
            }
        }

        if shaper_grew
            || self.features.capacity() != features_cap_before
            || self.char_cluster.retained_bytes() != cluster_bytes_before
        {
            self.sync_retained_bytes();
        }

        assert_eq!(
            previous_item_end as usize, char_count,
            "`items` does not cover the entire source text"
        );
        debug_assert_eq!(
            shaped_text.characters().len(),
            char_count,
            "All characters must have been processed"
        );
    }
}

/// Resolves cached run font metrics and units-per-em for `(font, options, coords)`.
fn resolve_run_metrics(
    run_metrics_cache: &mut LruCache<cache::RunMetricsId, (FontMetrics, f32)>,
    font: &FontInstance,
    options: &ShapeOptions<'_>,
    coords: &[harfrust::NormalizedCoord],
    shaper_grew: &mut bool,
) -> (FontMetrics, f32) {
    *run_metrics_cache.entry(
        cache::RunMetricsKey::new(
            cache::ShapeInstanceKey::new(
                font.font.data.id(),
                font.font.index,
                &font.synthesis,
                Some(options.variations),
            ),
            options.font_size,
        ),
        || {
            *shaper_grew = true;
            let font_ref =
                skrifa::FontRef::from_index(font.font.data.as_ref(), font.font.index).unwrap();
            let metrics = skrifa::metrics::Metrics::new(
                &font_ref,
                skrifa::prelude::Size::new(options.font_size),
                coords,
            );
            (
                FontMetrics::from_skrifa_metrics(&metrics, options.font_size),
                metrics.units_per_em as f32,
            )
        },
    )
}

/// Shape a single run of `segment` with `font`, appending it to `shaped_text`.
fn shape_run(
    scx: &mut Shaper,
    text: &str,
    text_is_plain_ascii: bool,
    segment: &Segment,
    options: &ShapeOptions<'_>,
    direction: harfrust::Direction,
    hb_script: harfrust::Script,
    language: Option<&harfrust::Language>,
    char_info: &[CharInfo],
    char_style_indices: &[u16],
    font: &FontInstance,
    range: TextRange,
    known_ascii_mask: Option<u128>,
    shaped_text: &mut ShapedText,
    shaper_grew: &mut bool,
) {
    // The platform's face: its host measures the run and draws it (`platform`).
    if let Some(platform) = crate::platform::shaper(font.font.data.id()) {
        shape_platform_run(
            platform,
            text,
            range,
            segment,
            options,
            char_info,
            char_style_indices,
            font,
            shaped_text,
        );
        return;
    }

    let run_text = &text[range.byte_range.clone()];
    let run_ascii_mask = if scx.ascii_fast_path_enabled
        && direction == harfrust::Direction::LeftToRight
        && hb_script == harfrust::script::LATIN
    {
        known_ascii_mask.or_else(|| {
            (range.byte_range.len() == range.char_range.len())
                .then(|| ascii_table::scan_plain_ascii(run_text.as_bytes()))
                .flatten()
        })
    } else {
        None
    };

    let whole_text = range.byte_range.start == 0 && range.byte_range.end == text.len();
    let mut build_ascii_table = false;
    let mut segmented_plan: Option<ascii_table::SegmentPlan> = None;
    if let Some(used_mask) = run_ascii_mask {
        let plan_key = cache::ShapePlanKey::new(
            font.font.data.id(),
            font.font.index,
            &font.synthesis,
            direction,
            hb_script,
            language.cloned(),
            &scx.features,
            Some(options.variations),
        );
        let large_ascii_run = run_text.len() >= cache::ASCII_TABLE_WARMUP_BYTES;
        let mut need_insert_cold = false;
        match scx.ascii_table_cache.get_mut(&plan_key) {
            Some(cache::AsciiTableState::Ready(table)) => {
                if table.can_shape(
                    run_text.as_bytes(),
                    used_mask,
                    text_is_plain_ascii,
                    whole_text,
                ) {
                    let metrics = resolve_run_metrics(
                        &mut scx.run_metrics_cache,
                        font,
                        options,
                        table.normalized_coords(),
                        shaper_grew,
                    );
                    shaped_text.push_ascii_run(
                        text,
                        range,
                        segment,
                        options,
                        char_info,
                        char_style_indices,
                        font,
                        table,
                        metrics,
                    );
                    scx.ascii_table_hits += 1;
                    return;
                }
                segmented_plan = table.plan_segments(
                    run_text.as_bytes(),
                    used_mask,
                    text_is_plain_ascii,
                    whole_text,
                );
            }
            Some(cache::AsciiTableState::Cold(runs)) => {
                *runs = runs.saturating_add(1);
                if *runs >= cache::ASCII_TABLE_WARMUP_RUNS || large_ascii_run {
                    build_ascii_table = true;
                }
            }
            Some(cache::AsciiTableState::Ineligible) => {}
            None => {
                need_insert_cold = true;
                if large_ascii_run {
                    build_ascii_table = true;
                }
            }
        }
        if need_insert_cold {
            scx.ascii_table_cache.insert_cold(plan_key);
            *shaper_grew = true;
        }
    }

    // TODO: How do we want to handle errors like this?
    let font_ref = harfrust::FontRef::from_index(font.font.data.as_ref(), font.font.index).unwrap();

    // Create harfrust shaper
    let shaper_data = scx.shape_data_cache.entry(
        cache::ShapeDataKey::new(font.font.data.id(), font.font.index),
        || {
            *shaper_grew = true;
            harfrust::ShaperData::new(&font_ref)
        },
    );
    let instance = scx.shape_instance_cache.entry(
        cache::ShapeInstanceKey::new(
            font.font.data.id(),
            font.font.index,
            &font.synthesis,
            Some(options.variations),
        ),
        || {
            *shaper_grew = true;
            harfrust::ShaperInstance::from_variations(
                &font_ref,
                variations_iter(&font.synthesis, options.variations),
            )
        },
    );

    let harf_shaper = shaper_data
        .shaper(&font_ref)
        .instance(Some(instance))
        .build();
    let shaper_plan = scx.shape_plan_cache.entry(
        cache::ShapePlanKey::new(
            font.font.data.id(),
            font.font.index,
            &font.synthesis,
            direction,
            hb_script,
            language.cloned(),
            &scx.features,
            Some(options.variations),
        ),
        || {
            *shaper_grew = true;
            harfrust::ShapePlan::new(
                &harf_shaper,
                direction,
                Some(hb_script),
                language,
                &scx.features,
            )
        },
    );

    let mut buffer = mem::take(&mut scx.unicode_buffer).unwrap();
    if build_ascii_table {
        let (built, returned_buf) = ascii_table::AsciiShapeTable::build(
            font.font.data.as_ref(),
            font.font.index,
            &harf_shaper,
            shaper_plan,
            language,
            &scx.features,
            buffer,
        );
        buffer = returned_buf;
        let plan_key = cache::ShapePlanKey::new(
            font.font.data.id(),
            font.font.index,
            &font.synthesis,
            direction,
            hb_script,
            language.cloned(),
            &scx.features,
            Some(options.variations),
        );
        if let Some(slot) = scx.ascii_table_cache.get_mut(&plan_key) {
            *slot = match built {
                Some(table) => cache::AsciiTableState::Ready(table),
                None => cache::AsciiTableState::Ineligible,
            };
            *shaper_grew = true;
            if let Some(used_mask) = run_ascii_mask
                && let cache::AsciiTableState::Ready(table) = &*slot
            {
                if table.can_shape(
                    run_text.as_bytes(),
                    used_mask,
                    text_is_plain_ascii,
                    whole_text,
                ) {
                    let metrics = resolve_run_metrics(
                        &mut scx.run_metrics_cache,
                        font,
                        options,
                        table.normalized_coords(),
                        shaper_grew,
                    );
                    shaped_text.push_ascii_run(
                        text,
                        range,
                        segment,
                        options,
                        char_info,
                        char_style_indices,
                        font,
                        table,
                        metrics,
                    );
                    scx.ascii_table_hits += 1;
                    scx.unicode_buffer = Some(buffer);
                    return;
                }
                segmented_plan = table.plan_segments(
                    run_text.as_bytes(),
                    used_mask,
                    text_is_plain_ascii,
                    whole_text,
                );
            }
        }
    }

    if let Some(plan) = segmented_plan {
        let plan_key = cache::ShapePlanKey::new(
            font.font.data.id(),
            font.font.index,
            &font.synthesis,
            direction,
            hb_script,
            language.cloned(),
            &scx.features,
            Some(options.variations),
        );
        if let Some(cache::AsciiTableState::Ready(table)) = scx.ascii_table_cache.get_mut(&plan_key)
        {
            if plan.dirty_bytes() > SEG_SCRATCH_SHRINK_CAP {
                scx.seg_oversized_quiet_runs = 0;
            }
            let (ok, returned_buf) = try_shape_ascii_segmented(
                text,
                &range,
                options,
                direction,
                hb_script,
                language,
                &scx.features,
                &harf_shaper,
                shaper_plan,
                table,
                &plan,
                buffer,
                &mut scx.peak_buffer_chars,
                &mut scx.seg_glyph_infos,
                &mut scx.seg_glyph_positions,
                &mut scx.seg_span_glyphs,
                shaper_grew,
            );
            buffer = returned_buf;
            if ok {
                let metrics = resolve_run_metrics(
                    &mut scx.run_metrics_cache,
                    font,
                    options,
                    table.normalized_coords(),
                    shaper_grew,
                );
                shaped_text.push_segmented_ascii_run(
                    text,
                    range,
                    segment,
                    options,
                    char_info,
                    char_style_indices,
                    font,
                    table,
                    &scx.seg_span_glyphs,
                    &scx.seg_glyph_infos,
                    &scx.seg_glyph_positions,
                    metrics,
                );
                scx.ascii_table_hits += 1;
                scx.unicode_buffer = Some(buffer);
                return;
            }
            if shrink_oversized_seg_scratch(
                &mut scx.seg_glyph_infos,
                &mut scx.seg_glyph_positions,
                &mut scx.seg_oversized_quiet_runs,
            ) {
                *shaper_grew = true;
            }
        }
    }

    // Prepare harfrust buffer
    buffer.clear();
    buffer.set_cluster_level(harfrust::BufferClusterLevel::MonotoneCharacters);

    // Use the entire run text including newlines.
    let run_chars = range.char_range.len();
    buffer.reserve(run_chars);
    if run_chars > scx.peak_buffer_chars {
        scx.peak_buffer_chars = run_chars;
        *shaper_grew = true;
    }
    #[expect(clippy::cast_possible_truncation, reason = "Deferred")]
    for (i, ch) in run_text.chars().enumerate() {
        // Ensure that each cluster's index matches the index into `infos`. This is required
        // for efficient cluster lookup within `data.rs`.
        //
        // In other words, instead of using `buffer.push_str`, which iterates `run_text`
        // with `char_indices`, push each char individually via `.chars` with a cluster index
        // that matches its `infos` counterpart. This allows us to lookup `infos` via cluster
        // index in `data.rs`.
        buffer.add(ch, i as u32);
    }

    buffer.set_pre_context(&text[..range.byte_range.start]);
    buffer.set_post_context(&text[range.byte_range.end..]);
    buffer.set_direction(direction);
    buffer.set_script(hb_script);

    if let Some(lang) = language {
        buffer.set_language(lang.clone());
    }

    let glyph_buffer = harf_shaper.shape(
        buffer,
        HarfShapeOptions::new()
            .plan(Some(shaper_plan))
            .features(&scx.features)
            .point_size(Some(options.font_size)),
    );

    let metrics = resolve_run_metrics(
        &mut scx.run_metrics_cache,
        font,
        options,
        harf_shaper.coords(),
        shaper_grew,
    );
    shaped_text.push_run(
        text,
        range,
        segment,
        options,
        char_info,
        char_style_indices,
        font,
        glyph_buffer.glyph_infos(),
        glyph_buffer.glyph_positions(),
        harf_shaper.coords(),
        metrics,
    );

    // Replace buffer to reuse allocation in the next run.
    scx.unicode_buffer = Some(glyph_buffer.clear());
}

/// Shapes only the padded contextual/ligature dirty spans in `plan` via `harf_shaper` with
/// relative cluster indices, verifying boundary guards for 0-ULP parity with full-run `harfrust`
/// shaping before any clean bytes are emitted.
fn try_shape_ascii_segmented(
    text: &str,
    range: &TextRange,
    options: &ShapeOptions<'_>,
    direction: harfrust::Direction,
    hb_script: harfrust::Script,
    language: Option<&harfrust::Language>,
    features: &[harfrust::Feature],
    harf_shaper: &harfrust::Shaper<'_>,
    shaper_plan: &harfrust::ShapePlan,
    table: &ascii_table::AsciiShapeTable,
    plan: &ascii_table::SegmentPlan,
    mut buffer: harfrust::UnicodeBuffer,
    peak_buffer_chars: &mut usize,
    seg_glyph_infos: &mut Vec<harfrust::GlyphInfo>,
    seg_glyph_positions: &mut Vec<harfrust::GlyphPosition>,
    seg_span_glyphs: &mut Vec<(u32, u32, u32)>,
    shaper_grew: &mut bool,
) -> (bool, harfrust::UnicodeBuffer) {
    let run_bytes = &text.as_bytes()[range.byte_range.clone()];
    let n = run_bytes.len();
    let guard = usize::from(table.segment_guard());
    if guard == 0 {
        return (false, buffer);
    }

    let dirty_spans = plan.dirty_spans();
    let infos_cap_before = seg_glyph_infos.capacity();
    let pos_cap_before = seg_glyph_positions.capacity();
    let spans_cap_before = seg_span_glyphs.capacity();
    seg_glyph_infos.clear();
    seg_glyph_positions.clear();
    seg_span_glyphs.clear();
    seg_glyph_infos.reserve(plan.dirty_bytes());
    seg_glyph_positions.reserve(plan.dirty_bytes());
    seg_span_glyphs.reserve(dirty_spans.len());
    if seg_glyph_infos.capacity() != infos_cap_before
        || seg_glyph_positions.capacity() != pos_cap_before
        || seg_span_glyphs.capacity() != spans_cap_before
    {
        *shaper_grew = true;
    }

    for &(d_start_u32, d_end_u32) in dirty_spans {
        let d_start = d_start_u32 as usize;
        let d_end = d_end_u32 as usize;
        let d_len = d_end - d_start;
        buffer.clear();
        buffer.set_cluster_level(harfrust::BufferClusterLevel::MonotoneCharacters);
        buffer.reserve(d_len);
        if d_len > *peak_buffer_chars {
            *peak_buffer_chars = d_len;
            *shaper_grew = true;
        }
        #[expect(clippy::cast_possible_truncation, reason = "run length fits in u32")]
        for (i, &b) in run_bytes[d_start..d_end].iter().enumerate() {
            buffer.add(char::from(b), i as u32);
        }
        let abs_start = range.byte_range.start + d_start;
        let abs_end = range.byte_range.start + d_end;
        buffer.set_pre_context(&text[..abs_start]);
        buffer.set_post_context(&text[abs_end..]);
        buffer.set_direction(direction);
        buffer.set_script(hb_script);
        if let Some(lang) = language {
            buffer.set_language(lang.clone());
        }

        let gbuf = harf_shaper.shape(
            buffer,
            HarfShapeOptions::new()
                .plan(Some(shaper_plan))
                .features(features)
                .point_size(Some(options.font_size)),
        );
        let (infos, positions) = (gbuf.glyph_infos(), gbuf.glyph_positions());
        let min_needed = usize::from(d_start > 0) * guard + usize::from(d_end < n) * guard;
        if infos.len() != positions.len() || infos.len() < min_needed {
            return (false, gbuf.clear());
        }

        if d_start > 0 {
            for k in 0..guard {
                let pos = d_start + k;
                let b = run_bytes[pos];
                if b < 0x20 {
                    return (false, gbuf.clear());
                }
                let idx = usize::from(b - 0x20);
                let next_b = run_bytes[pos + 1];
                let expected_adv = table.base_x_advance(idx).saturating_add(if next_b >= 0x20 {
                    table.pair_delta(b, next_b)
                } else {
                    0
                });
                let info = &infos[k];
                let gp = &positions[k];
                #[expect(clippy::cast_possible_truncation, reason = "guard fits in u32")]
                let expected_cluster = k as u32;
                if info.cluster != expected_cluster
                    || info.glyph_id != u32::from(table.glyph_id(idx))
                    || gp.x_offset != 0
                    || gp.y_offset != 0
                    || gp.y_advance != 0
                    || gp.x_advance != expected_adv
                {
                    return (false, gbuf.clear());
                }
            }
        }
        if d_end < n {
            let tail_start = infos.len() - guard;
            for k in 0..guard {
                let pos = d_end - guard + k;
                let b = run_bytes[pos];
                if b < 0x20 {
                    return (false, gbuf.clear());
                }
                let idx = usize::from(b - 0x20);
                let expected_adv = if k + 1 < guard {
                    let next_b = run_bytes[pos + 1];
                    table.base_x_advance(idx).saturating_add(if next_b >= 0x20 {
                        table.pair_delta(b, next_b)
                    } else {
                        0
                    })
                } else {
                    table.base_x_advance(idx)
                };
                let info = &infos[tail_start + k];
                let gp = &positions[tail_start + k];
                #[expect(clippy::cast_possible_truncation, reason = "run length fits in u32")]
                let expected_cluster = (d_len - guard + k) as u32;
                if info.cluster != expected_cluster
                    || info.glyph_id != u32::from(table.glyph_id(idx))
                    || gp.x_offset != 0
                    || gp.y_offset != 0
                    || gp.y_advance != 0
                    || gp.x_advance != expected_adv
                {
                    return (false, gbuf.clear());
                }
            }
        }

        seg_glyph_infos.extend_from_slice(infos);
        seg_glyph_positions.extend_from_slice(positions);
        if d_end < n {
            let last_b = run_bytes[d_end - 1];
            let next_b = run_bytes[d_end];
            if next_b >= 0x20
                && let Some(last_pos) = seg_glyph_positions.last_mut()
            {
                last_pos.x_advance = last_pos
                    .x_advance
                    .saturating_add(table.pair_delta(last_b, next_b));
            }
        }
        let Ok(glyph_end_u32) = u32::try_from(seg_glyph_infos.len()) else {
            if seg_glyph_infos.capacity() != infos_cap_before
                || seg_glyph_positions.capacity() != pos_cap_before
                || seg_span_glyphs.capacity() != spans_cap_before
            {
                *shaper_grew = true;
            }
            return (false, gbuf.clear());
        };
        seg_span_glyphs.push((d_start_u32, d_end_u32, glyph_end_u32));
        if seg_glyph_infos.capacity() != infos_cap_before
            || seg_glyph_positions.capacity() != pos_cap_before
            || seg_span_glyphs.capacity() != spans_cap_before
        {
            *shaper_grew = true;
        }
        buffer = gbuf.clear();
    }
    (true, buffer)
}

/// Shape one segment.
///
/// Returns `Err(())` if shaping should be aborted, which happens iff [`FontSelector::select_font`]
/// returned `None`.
fn shape_segment(
    scx: &mut Shaper,
    text: &str,
    text_is_plain_ascii: bool,
    segment: &Segment,
    options: &ShapeOptions<'_>,
    select_font: &mut impl FontSelector,
    char_info: &[CharInfo],
    char_style_indices: &[u16],
    shaped_text: &mut ShapedText,
    shaper_grew: &mut bool,
) -> Result<(), ()> {
    select_font.begin_segment(segment, options);

    let text_range = &segment.range.byte_range;
    let char_range = &segment.range.char_range;

    let segment_text = &text[text_range.clone()];

    // Only process current segment
    let segment_char_info = &char_info[char_range.start..char_range.end];
    let segment_char_style_indices = &char_style_indices[char_range.start..char_range.end];

    if segment_text.is_empty() {
        return Ok(()); // No clusters
    }

    // Shaping inputs that are constant over the segment.
    let direction = if segment.bidi_level.is_rtl() {
        harfrust::Direction::RightToLeft
    } else {
        harfrust::Direction::LeftToRight
    };
    let hb_script = script_to_harfrust(segment.script);
    let language = options
        .language
        .as_ref()
        .and_then(|lang| lang.as_str().parse::<harfrust::Language>().ok());
    scx.features.clear();
    scx.features.extend(options.features.iter().map(|feature| {
        harfrust::Feature::new(
            harfrust::Tag::new(&feature.tag.to_bytes()),
            feature.value as u32,
            ..,
        )
    }));

    // Pre-scan plain ASCII segments once so single-run shaping avoids rescanning bytes, while
    // keeping exact per-grapheme `select_font` calls to preserve font-stack fallback priority and
    // custom selector behaviour with zero duplicate callbacks.
    let seg_ascii_mask = (segment_text.len() == segment_char_info.len())
        .then(|| ascii_table::scan_plain_ascii(segment_text.as_bytes()))
        .flatten();

    // Opt-in single-face ASCII fast path: selectors that override `select_ascii_run` can
    // verify segment-wide coverage in one `u128` check and skip per-grapheme `select_font`.
    // Callers with a verified primary face can also scope `Shaper::with_ascii_font_hint`.
    if let Some(used_mask) = seg_ascii_mask {
        let fast_font = select_font
            .select_ascii_run(segment, options, segment_char_style_indices, used_mask)
            .map(FontInstance::from)
            .or_else(|| match_ascii_font_hint(used_mask, segment_char_style_indices));
        if let Some(run_font) = fast_font {
            shape_run(
                scx,
                text,
                text_is_plain_ascii,
                segment,
                options,
                direction,
                hb_script,
                language.as_ref(),
                char_info,
                char_style_indices,
                &run_font,
                segment.range.clone(),
                Some(used_mask),
                shaped_text,
                shaper_grew,
            );
            return Ok(());
        }
    }

    // This is the run being accumulated, i.e., consecutive graphemes for which `select_font`
    // returns the same font.
    let mut run: Option<(FontInstance, TextRange)> = None;

    // The segment's characters with their analysis data and style indices.
    let mut chars = segment_text
        .chars()
        .zip(segment_char_info)
        .zip(segment_char_style_indices)
        .map(|((ch, &info), &style_index)| (ch, info, style_index));

    // The lengths of the segment's graphemes in characters.
    let grapheme_lengths = segment_char_info
        .chunk_by(|_, info| !info.is_grapheme_start())
        .map(<[_]>::len);

    // The end of the previous grapheme.
    let mut byte_end = text_range.start;
    let mut char_end = char_range.start;

    for grapheme_length in grapheme_lengths {
        let (byte_start, char_start) = (byte_end, char_end);
        scx.char_cluster
            .fill(chars.by_ref().take(grapheme_length), &mut byte_end);
        char_end += grapheme_length;
        let grapheme = TextRange {
            byte_range: byte_start..byte_end,
            char_range: char_start..char_end,
        };

        let font = select_font
            .select_font(segment, options, &mut scx.char_cluster)
            .ok_or(())?;

        if let Some((run_font, run_range)) = &mut run
            && run_font.as_ref() == font
        {
            run_range.byte_range.end = byte_end;
            run_range.char_range.end = char_end;
        } else {
            let next_font: FontInstance = font.into();
            if let Some((run_font, run_range)) = run.take() {
                // The font changed: shape the previous run.
                shape_run(
                    scx,
                    text,
                    text_is_plain_ascii,
                    segment,
                    options,
                    direction,
                    hb_script,
                    language.as_ref(),
                    char_info,
                    char_style_indices,
                    &run_font,
                    run_range,
                    None,
                    shaped_text,
                    shaper_grew,
                );
            }
            run = Some((next_font, grapheme));
        }
    }
    if let Some((run_font, run_range)) = run {
        let known_mask = (run_range == segment.range)
            .then_some(seg_ascii_mask)
            .flatten();
        shape_run(
            scx,
            text,
            text_is_plain_ascii,
            segment,
            options,
            direction,
            hb_script,
            language.as_ref(),
            char_info,
            char_style_indices,
            &run_font,
            run_range,
            known_mask,
            shaped_text,
            shaper_grew,
        );
    }

    Ok(())
}

#[inline]
fn variations_iter<'a>(
    synthesis: &'a fontique::Synthesis,
    item: &'a [FontVariation],
) -> impl Iterator<Item = harfrust::Variation> + 'a {
    synthesis
        .variation_settings()
        .iter()
        .map(|(tag, value)| harfrust::Variation {
            tag: *tag,
            value: *value,
        })
        .chain(item.iter().map(|variation| harfrust::Variation {
            tag: harfrust::Tag::new(&variation.tag.to_bytes()),
            value: variation.value,
        }))
}

/// A run in the platform's face (`platform`), appended to `shaped_text`: its host gives a glyph
/// per grapheme, with units it draws whole between the run's break opportunities.
#[expect(clippy::too_many_arguments, reason = "the shape_run inputs")]
fn shape_platform_run(
    shaper: crate::platform::PlatformShaper,
    text: &str,
    range: TextRange,
    segment: &Segment,
    options: &ShapeOptions<'_>,
    char_info: &[CharInfo],
    char_style_indices: &[u16],
    font: &FontInstance,
    shaped_text: &mut ShapedText,
) {
    let run_text = &text[range.byte_range.clone()];
    let (mut graphemes, mut units, mut clusters) = (Vec::new(), Vec::new(), Vec::new());
    let mut after_newline = false;
    for (i, ((at, ch), info)) in run_text
        .char_indices()
        .zip(&char_info[range.char_range.clone()])
        .enumerate()
    {
        let newline = matches!(
            ch,
            '\n' | '\r' | '\u{0B}' | '\u{0C}' | '\u{85}' | '\u{2028}' | '\u{2029}'
        );
        let grapheme = i == 0 || info.is_grapheme_start() || newline || after_newline;
        if grapheme {
            #[expect(clippy::cast_possible_truncation, reason = "a run is under 4 GiB")]
            {
                if i == 0 || info.is_soft_wrap_opportunity() || newline || after_newline {
                    units.push(at as u32);
                }
                graphemes.push(at as u32);
                clusters.push(i as u32);
            }
        }
        after_newline = newline;
    }
    let wght = harfrust::Tag::new(b"wght");
    let weight = variations_iter(&font.synthesis, options.variations)
        .filter(|v| v.tag == wght)
        .last()
        .map_or(
            if font.synthesis.embolden() {
                700.
            } else {
                400.
            },
            |v| v.value,
        );
    let rtl = segment.bidi_level.is_rtl();
    let mut glyphs = Vec::with_capacity(graphemes.len());
    shaper(
        &crate::platform::PlatformText {
            text: run_text,
            graphemes: &graphemes,
            units: &units,
            size: options.font_size,
            weight,
            italic: font.synthesis.skew().is_some(),
            rtl,
            language: options.language.as_ref().map(|l| l.as_str()),
        },
        &mut glyphs,
    );
    glyphs.resize(graphemes.len(), crate::platform::PlatformGlyph::default());
    let font_ref = skrifa::FontRef::from_index(font.font.data.as_ref(), font.font.index).unwrap();
    let metrics = skrifa::metrics::Metrics::new(
        &font_ref,
        skrifa::prelude::Size::new(options.font_size),
        skrifa::instance::LocationRef::default(),
    );
    let upem = metrics.units_per_em as f32;
    let units_of = |px: f32| (px * upem / options.font_size.max(1e-3)).round() as i32;
    let mut infos: Vec<harfrust::GlyphInfo> = Vec::with_capacity(glyphs.len());
    let mut positions: Vec<harfrust::GlyphPosition> = Vec::with_capacity(glyphs.len());
    for (glyph, &cluster) in glyphs.iter().zip(&clusters) {
        let mut info = harfrust::GlyphInfo::default();
        info.glyph_id = glyph.id;
        info.cluster = cluster;
        infos.push(info);
        let mut position = harfrust::GlyphPosition::default();
        position.x_advance = units_of(glyph.advance);
        position.x_offset = units_of(glyph.x_offset);
        positions.push(position);
    }
    // In visual order, as HarfRust gives them.
    if rtl {
        infos.reverse();
        positions.reverse();
    }
    shaped_text.push_run(
        text,
        range,
        segment,
        options,
        char_info,
        char_style_indices,
        font,
        &infos,
        &positions,
        &[],
        (
            FontMetrics::from_skrifa_metrics(&metrics, options.font_size),
            upem,
        ),
    );
}

pub(crate) fn script_to_harfrust(script: fontique::Script) -> harfrust::Script {
    harfrust::Script::from_iso15924_tag(harfrust::Tag::new(&script.to_bytes()))
        .unwrap_or(harfrust::script::UNKNOWN)
}

/// Implements font selection for shaping.
pub trait FontSelector {
    /// Called when a new segment starts.
    ///
    /// This can be useful to inspect, e.g., the segment's script.
    fn begin_segment(&mut self, segment: &Segment, options: &ShapeOptions<'_>) {
        let _ = (segment, options);
    }

    /// Called once per character cluster within the current segment.
    ///
    /// A character cluster will usually be a grapheme, though if text direction or script changes
    /// mid-grapheme, it will be split over segments.
    ///
    /// Shaping is aborted if this returns `None`; [`ShapedText`] then contains a partial result.
    fn select_font(
        &mut self,
        segment: &Segment,
        options: &ShapeOptions<'_>,
        cluster: &mut CharCluster,
    ) -> Option<FontInstanceRef<'_>>;

    /// Optional single-face fast path for plain-ASCII segments (Rune: `vendor/parley_engine.patch`).
    ///
    /// `used_mask` sets bit `b` for every ASCII byte (`0x20..=0x7E`, `\r`, `\n`) present in
    /// `segment`. Returning `Some(font)` shapes the entire segment as one run without invoking
    /// [`Self::select_font`] per grapheme. Returning `None` (the default) falls back to the
    /// standard per-grapheme loop with zero duplicate callbacks.
    fn select_ascii_run(
        &mut self,
        segment: &Segment,
        options: &ShapeOptions<'_>,
        char_style_indices: &[u16],
        used_mask: u128,
    ) -> Option<FontInstanceRef<'_>> {
        let _ = (segment, options, char_style_indices, used_mask);
        None
    }
}
