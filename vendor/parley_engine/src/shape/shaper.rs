// Copyright 2026 the Parley Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Shaping of text.

use alloc::boxed::Box;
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

/// Reusable scratch to shape text using [`Self::shape_text`].
pub struct Shaper {
    shape_data_cache: LruCache<cache::ShapeDataKey, harfrust::ShaperData>,
    shape_instance_cache: LruCache<cache::ShapeInstanceId, harfrust::ShaperInstance>,
    shape_plan_cache: LruCache<cache::ShapePlanId, harfrust::ShapePlan>,
    /// Each run's font metrics and units per em (Rune: `vendor/parley_engine.patch`).
    run_metrics_cache: LruCache<cache::RunMetricsId, (FontMetrics, f32)>,
    /// Cached 128-bit printable-ASCII cmap coverage per `(font_id, font_index)`
    /// (Rune: `vendor/parley_engine.patch`).
    ascii_cmap_cache: LruCache<cache::ShapeDataKey, u128>,
    /// Lazily verified per-`ShapePlan` ASCII shaping fast-path tables
    /// (Rune: `vendor/parley_engine.patch`).
    ascii_table_cache: cache::AsciiTableCache,
    unicode_buffer: Option<harfrust::UnicodeBuffer>,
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
        const MAX_ASCII_CMAP_ENTRIES: usize = 16;
        const MAX_ASCII_TABLE_ENTRIES: usize = 12;
        Self {
            shape_data_cache: LruCache::new(MAX_SHAPE_DATA_ENTRIES),
            shape_instance_cache: LruCache::new(MAX_SHAPE_INSTANCE_ENTRIES),
            shape_plan_cache: LruCache::new(MAX_SHAPE_PLAN_ENTRIES),
            run_metrics_cache: LruCache::new(MAX_RUN_METRICS_ENTRIES),
            ascii_cmap_cache: LruCache::new(MAX_ASCII_CMAP_ENTRIES),
            ascii_table_cache: cache::AsciiTableCache::new(MAX_ASCII_TABLE_ENTRIES),
            unicode_buffer: Some(harfrust::UnicodeBuffer::new()),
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
        let ascii_caches = self.ascii_cmap_cache.retained_vec_bytes()
            + self.ascii_table_cache.retained_bytes();
        let features = self.features.capacity() * size_of::<harfrust::Feature>();
        let char_cluster = self.char_cluster.retained_bytes();
        let unicode_buffer = self.peak_buffer_chars
            * (size_of::<harfrust::GlyphInfo>() + size_of::<harfrust::GlyphPosition>());

        shape_data
            + shape_instances
            + shape_plans
            + run_metrics
            + ascii_caches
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
        let text_is_ascii = text.is_ascii();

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
                    text_is_ascii,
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
    text_is_ascii: bool,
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
    let run_ascii_mask =
        if direction == harfrust::Direction::LeftToRight && hb_script == harfrust::script::LATIN {
            known_ascii_mask.or_else(|| {
                (range.byte_range.len() == range.char_range.len())
                    .then(|| {
                        ascii_table::scan_plain_ascii(run_text.as_bytes()).map(|(all, _, _)| all)
                    })
                    .flatten()
            })
        } else {
            None
        };

    let mut build_ascii_table = false;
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
        let mut need_insert_cold = false;
        match scx.ascii_table_cache.get_mut(&plan_key) {
            Some(cache::AsciiTableState::Ready(table)) => {
                if table.can_shape(run_text.as_bytes(), used_mask, text_is_ascii) {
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
                    return;
                }
            }
            Some(cache::AsciiTableState::Cold) => {
                build_ascii_table = true;
            }
            Some(cache::AsciiTableState::Ineligible) => {}
            None => {
                need_insert_cold = true;
            }
        }
        if need_insert_cold {
            scx.ascii_table_cache.insert_cold(plan_key);
            *shaper_grew = true;
        }
    }

    // TODO: How do we want to handle errors like this?
    let font_ref =
        harfrust::FontRef::from_index(font.font.data.as_ref(), font.font.index).unwrap();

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
                Some(table) => cache::AsciiTableState::Ready(Box::new(table)),
                None => cache::AsciiTableState::Ineligible,
            };
            *shaper_grew = true;
            if let Some(used_mask) = run_ascii_mask
                && let cache::AsciiTableState::Ready(table) = &*slot
                && table.can_shape(run_text.as_bytes(), used_mask, text_is_ascii)
            {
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
                scx.unicode_buffer = Some(buffer);
                return;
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

/// Shape one segment.
///
/// Returns `Err(())` if shaping should be aborted, which happens iff [`FontSelector::select_font`]
/// returned `None`.
fn shape_segment(
    scx: &mut Shaper,
    text: &str,
    text_is_ascii: bool,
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

    // Single-probe font selection for uniform-style plain-ASCII segments: probe once on the first
    // grapheme (plus the first printable byte if leading with `\r`/`\n`), check the cached 128-bit
    // ASCII cmap coverage mask, and coalesce the entire segment into one run in O(1).
    if segment_text.len() == segment_char_info.len()
        && let Some((seg_all_mask, seg_printable_mask, first_printable)) =
            ascii_table::scan_plain_ascii(segment_text.as_bytes())
        && let Some(&first_style) = segment_char_style_indices.first()
        && segment_char_style_indices.iter().all(|&s| s == first_style)
    {
        let seg_bytes = segment_text.as_bytes();
        let first_grapheme_len = if seg_bytes.len() >= 2
            && seg_bytes[0] == b'\r'
            && seg_bytes[1] == b'\n'
            && !segment_char_info[1].is_grapheme_start()
        {
            2
        } else {
            1
        };
        let mut probe_byte_end = text_range.start;
        scx.char_cluster.fill(
            (0..first_grapheme_len).map(|i| {
                (
                    char::from(seg_bytes[i]),
                    segment_char_info[i],
                    first_style,
                )
            }),
            &mut probe_byte_end,
        );
        let first_font: FontInstance = select_font
            .select_font(segment, options, &mut scx.char_cluster)
            .ok_or(())?
            .into();

        let face_covers_all = |scx: &mut Shaper, shaper_grew: &mut bool, font: &FontInstance| {
            let face_mask = *scx.ascii_cmap_cache.entry(
                cache::ShapeDataKey::new(font.font.data.id(), font.font.index),
                || {
                    *shaper_grew = true;
                    ascii_table::compute_ascii_cmap_mask(
                        font.font.data.as_ref(),
                        font.font.index,
                    )
                },
            );
            (seg_printable_mask & !face_mask) == 0
        };

        let coalesce = match first_printable {
            None => true,
            Some(0) => face_covers_all(scx, shaper_grew, &first_font),
            Some(fp) => {
                let mut fp_byte_end = text_range.start + fp;
                scx.char_cluster.fill(
                    core::iter::once((
                        char::from(seg_bytes[fp]),
                        segment_char_info[fp],
                        first_style,
                    )),
                    &mut fp_byte_end,
                );
                let printable_font = select_font
                    .select_font(segment, options, &mut scx.char_cluster)
                    .ok_or(())?;
                first_font.as_ref() == printable_font
                    && face_covers_all(scx, shaper_grew, &first_font)
            }
        };

        if coalesce {
            shape_run(
                scx,
                text,
                text_is_ascii,
                segment,
                options,
                direction,
                hb_script,
                language.as_ref(),
                char_info,
                char_style_indices,
                &first_font,
                segment.range.clone(),
                Some(seg_all_mask),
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
                    text_is_ascii,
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
        shape_run(
            scx,
            text,
            text_is_ascii,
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
        .map_or(if font.synthesis.embolden() { 700. } else { 400. }, |v| v.value);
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
}
