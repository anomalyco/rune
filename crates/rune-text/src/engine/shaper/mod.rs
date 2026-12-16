//! `(StyleRun × Script × BidiLevel)` itemizer, `Shaper` LRU caches (`ShaperData`,
//! `ShaperInstance`, `ShapePlan`, `RunMetrics`, `AsciiTableCache`), explicit `ascii_font_hint`,
//! and `SHAPER_GAUGE` reporting (zero thread-locals).

#![forbid(unsafe_code)]

use std::ops::Range;
use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::fonts::blob::FontBlob;
use crate::fonts::collection::{FamilyId, FontCollection};
use crate::fonts::locale::{Language, Script, Synthesis};

use super::analyze::Analysis;
use super::ascii_table::{AsciiShapeTable, scan_plain_ascii};
use super::shaped::ShapedParagraphBuilder;
use super::spans::{FlattenedSpans, SpanInput};
use super::unicode::{
    is_cjk_common_char, is_cjk_script, is_neutral_script, script_to_harfrust, script_to_iso15924,
};
use super::{BidiLevel, FontMetrics, InlineBox, Variation};

mod cache;
#[cfg(test)]
mod cache_tests;
pub mod cluster_map;
mod face_select;
mod segmented;
#[cfg(test)]
mod segmented_tests;
mod window;

use cache::{
    DataKey, InstanceKey, InstanceKeyRef, MetricsKey, MetricsKeyRef, PlanKey, PlanKeyRef, SmallLru,
};

use cluster_map::{
    GraphemeCluster, SelectedFace, emit_ascii_run, emit_harfrust_run, emit_segmented_ascii_run,
    FaceBucketCache, face_covers_ascii, select_face_for_cluster_cached,
};

const DATA_CACHE_CAP: usize = 64;
const INSTANCE_CACHE_CAP: usize = 64;
const PLAN_CACHE_CAP: usize = 64;
const METRICS_CACHE_CAP: usize = 128;
const ASCII_CACHE_CAP: usize = 64;
const ASCII_WARMUP_RUNS: u8 = 4;
const ASCII_WARMUP_BYTES: usize = 64;
const EST_SHAPER_DATA_BYTES: usize = 8192;
const EST_SHAPE_PLAN_BYTES: usize = 1024;

static LIVE_ENGINE_SHAPER_BYTES: AtomicUsize = AtomicUsize::new(0);

/// Live estimated heap bytes across all [`Shaper`] instances (for `rune.text.shaper` gauge).
#[inline]
pub fn total_retained_bytes() -> usize {
    LIVE_ENGINE_SHAPER_BYTES.load(Ordering::Relaxed)
}

/// Explicit ASCII primary-face hint avoiding per-run font matching (no TLS).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct AsciiFontHint {
    pub blob_id: u64,
    pub index: u32,
}

enum AsciiTableState { Cold(u8), Ready(Arc<AsciiShapeTable>), Ineligible }

/// First-party `harfrust` shaper with LRU caches and verified-ASCII fast path.
pub struct Shaper {
    data_cache: SmallLru<DataKey, harfrust::ShaperData>,
    instance_cache: SmallLru<InstanceKey, harfrust::ShaperInstance>,
    plan_cache: SmallLru<PlanKey, harfrust::ShapePlan>,
    metrics_cache: SmallLru<MetricsKey, (FontMetrics, f32)>,
    ascii_cache: SmallLru<PlanKey, AsciiTableState>,
    buffer: Option<harfrust::UnicodeBuffer>,
    seg_scratch: segmented::SegmentedAsciiScratch,
    features_scratch: Vec<harfrust::Feature>,
    cluster_scratch: GraphemeCluster,
    family_scratch: Vec<FamilyId>,
    face_buckets: FaceBucketCache,
    char_bytes_scratch: Vec<u32>,
    char_offsets_scratch: Vec<usize>,
    peak_buffer_chars: usize,
    harf_bytes_submitted: usize,
    pub ascii_fast_path: bool,
    pub ascii_font_hint: Option<AsciiFontHint>,
    pub ascii_hits: u64,
    last_ascii_table: Option<(Arc<AsciiShapeTable>, f32)>,
    last_reported_bytes: usize,
}

impl Default for Shaper {
    fn default() -> Self { Self::new() }
}

impl Drop for Shaper {
    fn drop(&mut self) {
        LIVE_ENGINE_SHAPER_BYTES.fetch_sub(self.last_reported_bytes, Ordering::Relaxed);
    }
}

impl Shaper {
    pub fn new() -> Self {
        Self {
            data_cache: SmallLru::new(DATA_CACHE_CAP),
            instance_cache: SmallLru::new(INSTANCE_CACHE_CAP),
            plan_cache: SmallLru::new(PLAN_CACHE_CAP),
            metrics_cache: SmallLru::new(METRICS_CACHE_CAP),
            ascii_cache: SmallLru::new(ASCII_CACHE_CAP),
            buffer: Some(harfrust::UnicodeBuffer::new()),
            seg_scratch: segmented::SegmentedAsciiScratch::new(),
            features_scratch: Vec::new(),
            cluster_scratch: GraphemeCluster::default(),
            family_scratch: Vec::new(),
            face_buckets: FaceBucketCache::default(),
            char_bytes_scratch: Vec::new(),
            char_offsets_scratch: Vec::new(),
            peak_buffer_chars: 0,
            harf_bytes_submitted: 0,
            ascii_fast_path: true,
            ascii_font_hint: None,
            ascii_hits: 0,
            last_ascii_table: None,
            last_reported_bytes: 0,
        }
    }

    #[inline]
    pub(crate) fn clear_last_ascii_table(&mut self) {
        self.last_ascii_table = None;
    }

    #[inline]
    pub(crate) fn take_last_ascii_table(&mut self) -> Option<(Arc<AsciiShapeTable>, f32)> {
        self.last_ascii_table.take()
    }

    #[doc(hidden)] #[inline]
    pub fn harf_bytes_submitted(&self) -> usize { self.harf_bytes_submitted.saturating_add(self.seg_scratch.harf_bytes()) }

    #[doc(hidden)] #[inline]
    pub fn ascii_segmented_harf_calls(&self) -> usize { self.seg_scratch.harf_calls() }

    #[doc(hidden)] #[inline]
    pub fn ascii_segmented_reused_spans(&self) -> usize { self.seg_scratch.reused_spans() }

    #[doc(hidden)] #[inline]
    pub fn set_ascii_segment_reuse_enabled(&mut self, enabled: bool) {
        let before = self.seg_scratch.retained_bytes();
        self.seg_scratch.set_reuse_enabled(enabled);
        if self.seg_scratch.retained_bytes() != before { self.sync_retained_bytes(); }
    }

    pub fn clear_caches(&mut self) {
        fn drop_vec<T>(v: &mut Vec<T>) { v.clear(); v.shrink_to(0); }
        self.data_cache.clear();
        self.instance_cache.clear();
        self.plan_cache.clear();
        self.metrics_cache.clear();
        self.ascii_cache.clear();
        self.last_ascii_table = None;
        self.seg_scratch.clear_and_shrink();
        self.buffer = Some(harfrust::UnicodeBuffer::new());
        self.peak_buffer_chars = 0;
        drop_vec(&mut self.features_scratch);
        drop_vec(&mut self.cluster_scratch.chars);
        drop_vec(&mut self.family_scratch);
        self.face_buckets.clear_and_shrink();
        drop_vec(&mut self.char_bytes_scratch);
        drop_vec(&mut self.char_offsets_scratch);
        self.sync_retained_bytes();
    }

    pub fn retained_bytes(&self) -> usize {
        let ascii_bytes: usize = self.ascii_cache.entries.iter()
            .map(|(k, v, _)| k.heap_bytes() + match v { AsciiTableState::Ready(t) => t.heap_bytes(), _ => 0 })
            .sum();
        let inst_key_bytes: usize = self.instance_cache.entries.iter().map(|(k, _, _)| k.heap_bytes()).sum();
        let plan_key_bytes: usize = self.plan_cache.entries.iter().map(|(k, _, _)| k.heap_bytes()).sum();
        let metrics_key_bytes: usize = self.metrics_cache.entries.iter().map(|(k, _, _)| k.heap_bytes()).sum();
        let unicode_buffer_bytes = self.peak_buffer_chars
            * (std::mem::size_of::<harfrust::GlyphInfo>() + std::mem::size_of::<harfrust::GlyphPosition>());
        self.data_cache.entries.len() * EST_SHAPER_DATA_BYTES
            + self.plan_cache.entries.len() * EST_SHAPE_PLAN_BYTES
            + self.instance_cache.entries.len() * 128
            + self.metrics_cache.entries.len() * 96
            + inst_key_bytes
            + plan_key_bytes
            + metrics_key_bytes
            + ascii_bytes
            + self.seg_scratch.retained_bytes()
            + self.features_scratch.capacity() * std::mem::size_of::<harfrust::Feature>()
            + self.cluster_scratch.chars.capacity() * std::mem::size_of::<(char, bool, bool)>()
            + self.family_scratch.capacity() * std::mem::size_of::<FamilyId>()
            + self.face_buckets.retained_bytes()
            + self.char_bytes_scratch.capacity() * std::mem::size_of::<u32>()
            + self.char_offsets_scratch.capacity() * std::mem::size_of::<usize>()
            + unicode_buffer_bytes
    }

    fn sync_retained_bytes(&mut self) {
        let now = self.retained_bytes();
        let prev = self.last_reported_bytes;
        if now > prev { LIVE_ENGINE_SHAPER_BYTES.fetch_add(now - prev, Ordering::Relaxed); }
        else if prev > now { LIVE_ENGINE_SHAPER_BYTES.fetch_sub(prev - now, Ordering::Relaxed); }
        self.last_reported_bytes = now;
    }

    /// Itemizes `(StyleRun × Script × BidiLevel)` and shapes every run into `builder`.
    pub fn shape_into(
        &mut self,
        text: &str,
        analysis: &Analysis,
        flattened: &FlattenedSpans<'_, '_>,
        inline_boxes: &[InlineBox],
        collection: &FontCollection,
        builder: &mut ShapedParagraphBuilder,
    ) {
        if text.is_empty() || flattened.styles.is_empty() { return; }
        let char_count = analysis.char_info().len();
        self.face_buckets.begin_shape();
        self.seg_scratch.on_shape_text_start(char_count);
        let segments = itemize_segments_in(text, 0..text.len(), analysis, flattened, inline_boxes);
        let mut grew = false;
        for seg in segments {
            let style = &flattened.styles[seg.style_index as usize];
            let _ = self.shape_segment(
                text, analysis, flattened, style, seg.style_index,
                seg.byte_range, seg.char_range, seg.script, seg.bidi_level,
                collection, builder, &mut grew, true, None,
            );
        }
        let shrunk = self.seg_scratch.on_shape_text_end(char_count);
        if grew || shrunk || self.retained_bytes() != self.last_reported_bytes {
            self.sync_retained_bytes();
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn shape_segment(
        &mut self,
        text: &str,
        analysis: &Analysis,
        flattened: &FlattenedSpans<'_, '_>,
        style: &SpanInput<'_>,
        style_index: u32,
        byte_range: Range<usize>,
        char_range: Range<usize>,
        script: Script,
        bidi_level: BidiLevel,
        collection: &FontCollection,
        builder: &mut ShapedParagraphBuilder,
        grew: &mut bool,
        allow_segmented_ascii: bool,
        win_policy: Option<window::WindowPolicy<'_>>,
    ) -> bool {
        let face_allowed = |blob: &FontBlob, idx: u32| -> Option<bool> {
            let Some(pol) = win_policy else { return Some(false); };
            let window_safe = match pol.verified_faces {
                Some(vf) => vf.iter().find(|f| f.blob_id == blob.id() && f.face_index == idx)?.window_safe,
                None => super::incremental::face_is_window_safe(blob.data(), idx),
            };
            if !window_safe && !pol.require_ascii_table {
                return None;
            }
            Some(pol.require_ascii_table)
        };
        let seg_text = &text[byte_range.clone()];
        let ascii_mask = (self.ascii_fast_path
            && bidi_level.is_ltr()
            && script == Script::from_bytes(*b"Latn")
            && byte_range.len() == char_range.len())
            .then(|| scan_plain_ascii(seg_text.as_bytes()))
            .flatten();

        if let Some(used_mask) = ascii_mask {
            let uniform_font = !flattened.has_multiple_styles
                || flattened.char_style_indices[char_range.clone()]
                    .iter()
                    .all(|&si| flattened.styles[si as usize].same_font_query_as(style));
            if uniform_font && let Some(matched) = self.select_ascii_face(collection, style, used_mask) {
                let Some(req_ascii) = face_allowed(matched.face.blob(), matched.face.index()) else { return false; };
                return self.shape_single_run(
                    text, analysis, flattened, style, style_index,
                    byte_range, char_range, script, bidi_level, matched, Some(used_mask), builder, grew, allow_segmented_ascii, req_ascii,
                );
            }
        }
        if win_policy.is_some_and(|p| p.require_ascii_table) { return false; }

        let infos = analysis.char_info();
        let mut char_offsets = std::mem::take(&mut self.char_offsets_scratch);
        char_offsets.clear();
        char_offsets.reserve(char_range.len() + 1);
        for (rel_b, _) in seg_text.char_indices() { char_offsets.push(byte_range.start + rel_b); }
        char_offsets.push(byte_range.end);

        let (mut run_c_start, mut cur_face, mut cur_req_ascii, mut c) = (0_usize, None::<SelectedFace>, false, 0_usize);
        while c < char_range.len() {
            let mut g_end = c + 1;
            while g_end < char_range.len() && !infos[char_range.start + g_end].is_grapheme_start() { g_end += 1; }
            let c_si = flattened.char_style_index(char_range.start + c);
            let c_style = &flattened.styles[c_si as usize];
            self.cluster_scratch.populate(
                text, infos, (char_range.start + c)..(char_range.start + g_end), char_offsets[c]..char_offsets[g_end],
            );
            let Some(next_face) = select_face_for_cluster_cached(
                collection, c_si, &c_style.families, c_style.attributes(), script, c_style.locale,
                &self.cluster_scratch, &mut self.family_scratch, &mut self.face_buckets,
            ) else { c = g_end; continue; };
            let Some(next_req) = face_allowed(next_face.face.blob(), next_face.face.index()) else {
                self.char_offsets_scratch = char_offsets;
                return false;
            };
            match &cur_face {
                Some(prev) if prev.same_instance(&next_face) && prev.is_emoji == next_face.is_emoji => {}
                Some(_) => {
                    let face = cur_face.take().unwrap();
                    let (rb, rc) = (char_offsets[run_c_start]..char_offsets[c], (char_range.start + run_c_start)..(char_range.start + c));
                    let rs = flattened.char_style_index(rc.start);
                    if !self.shape_single_run(
                        text, analysis, flattened, &flattened.styles[rs as usize], rs,
                        rb, rc, script, bidi_level, face, None, builder, grew, allow_segmented_ascii, cur_req_ascii,
                    ) {
                        self.char_offsets_scratch = char_offsets;
                        return false;
                    }
                    run_c_start = c;
                    cur_face = Some(next_face);
                    cur_req_ascii = next_req;
                }
                None => { run_c_start = c; cur_face = Some(next_face); cur_req_ascii = next_req; }
            }
            c = g_end;
        }
        let mut ok = true;
        if let Some(face) = cur_face {
            let (rb, rc) = (char_offsets[run_c_start]..char_offsets[char_range.len()], (char_range.start + run_c_start)..char_range.end);
            let rs = flattened.char_style_index(rc.start);
            ok = self.shape_single_run(
                text, analysis, flattened, &flattened.styles[rs as usize], rs,
                rb, rc, script, bidi_level, face, None, builder, grew, allow_segmented_ascii, cur_req_ascii,
            );
        }
        self.char_offsets_scratch = char_offsets;
        ok
    }

    fn select_ascii_face(&self, collection: &FontCollection, style: &SpanInput<'_>, used_mask: u128) -> Option<SelectedFace> {
        let matched = collection.first_matching_face(&style.families, style.attributes())?;
        let hint_hit = self.ascii_font_hint.is_some_and(|h| {
            matched.face.blob().id() == h.blob_id && matched.face.index() == h.index
        });
        if hint_hit || face_covers_ascii(&matched.face, used_mask) {
            return Some(SelectedFace { family: Some(matched.family), face: matched.face, synthesis: matched.synthesis, is_emoji: false });
        }
        None
    }

    #[allow(clippy::too_many_arguments)]
    fn shape_single_run(
        &mut self,
        text: &str,
        analysis: &Analysis,
        flattened: &FlattenedSpans<'_, '_>,
        style: &SpanInput<'_>,
        run_style_idx: u32,
        byte_range: Range<usize>,
        char_range: Range<usize>,
        script: Script,
        bidi_level: BidiLevel,
        selected: SelectedFace,
        known_ascii_mask: Option<u128>,
        builder: &mut ShapedParagraphBuilder,
        grew: &mut bool,
        allow_segmented_ascii: bool,
        require_ascii_table: bool,
    ) -> bool {
        let direction = if bidi_level.is_rtl() { harfrust::Direction::RightToLeft } else { harfrust::Direction::LeftToRight };
        let hb_script = script_to_harfrust(script);
        let hb_lang = style.locale.and_then(|l| harfrust::Language::from_str(l.as_str()).ok());
        build_harfrust_features(style, &mut self.features_scratch);

        let (blob, face_index, synthesis, is_emoji) = (selected.face.blob().clone(), selected.face.index(), selected.synthesis, selected.is_emoji);
        let inst_key = InstanceKeyRef {
            blob_id: blob.id(),
            index: face_index,
            synth: synthesis.variation_settings(),
            vars: style.variations,
        };
        let plan_key = PlanKeyRef {
            instance: inst_key,
            dir: u8::from(bidi_level.is_rtl()),
            script: script.to_bytes(),
            lang: style.locale.as_ref().map(Language::as_str),
            features: &self.features_scratch,
        };

        let run_text = &text[byte_range.clone()];
        let run_ascii_mask = if self.ascii_fast_path && direction == harfrust::Direction::LeftToRight && hb_script == harfrust::script::LATIN {
            known_ascii_mask.or_else(|| (byte_range.len() == char_range.len()).then(|| scan_plain_ascii(run_text.as_bytes())).flatten())
        } else {
            None
        };
        let whole_text = byte_range.start == 0 && byte_range.end == text.len();
        let face_id = builder.intern_face(selected.into_shaped_face());

        let mut build_ascii = false;
        let mut seg_plan = None;
        if let Some(used_mask) = run_ascii_mask {
            let large = run_text.len() >= ASCII_WARMUP_BYTES;
            match self.ascii_cache.get_mut(plan_key) {
                Some(AsciiTableState::Ready(table)) => {
                    if table.can_shape(run_text.as_bytes(), used_mask, analysis.is_plain_ascii, whole_text || require_ascii_table) {
                        let (metrics, upem) = resolve_metrics_in(
                            &mut self.metrics_cache, &blob, face_index, style.font_size, table.normalized_coords(), grew,
                        );
                        self.last_ascii_table = Some((Arc::clone(table), style.font_size / upem));
                        let metrics_index = builder.intern_metrics(metrics);
                        emit_ascii_run(
                            builder, text, byte_range, char_range, analysis.char_info(),
                            flattened.char_style_indices, style, run_style_idx, face_id,
                            metrics_index, upem, bidi_level, table, used_mask,
                        );
                        self.ascii_hits += 1;
                        return true;
                    }
                    if allow_segmented_ascii {
                        seg_plan = table.plan_segments(run_text.as_bytes(), used_mask, analysis.is_plain_ascii, whole_text);
                    }
                }
                Some(AsciiTableState::Cold(runs)) => {
                    *runs = runs.saturating_add(1);
                    if *runs >= ASCII_WARMUP_RUNS || large { build_ascii = true; }
                }
                Some(AsciiTableState::Ineligible) => {}
                None => {
                    self.ascii_cache.insert(plan_key, AsciiTableState::Cold(1));
                    *grew = true;
                    if large { build_ascii = true; }
                }
            }
        }

        if require_ascii_table && !build_ascii { return false; }
        #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"))]
        if crate::fonts::platform_face::is_blob(blob.id()) {
            let (metrics, _) = resolve_metrics_in(&mut self.metrics_cache, &blob, face_index, style.font_size, &[], grew);
            let metrics_index = builder.intern_metrics(metrics);
            if require_ascii_table { return false; }
            emit_platform_run(
                builder, text, byte_range, char_range, analysis.char_info(),
                flattened.char_style_indices, style, run_style_idx, face_id, metrics_index, bidi_level,
            );
            return true;
        }
        let Ok(font_ref) = harfrust::FontRef::from_index(blob.data(), face_index) else { return !require_ascii_table };
        let (shaper_data, d_new) = self.data_cache.get_or_insert_with(
            DataKey { blob_id: blob.id(), index: face_index },
            || harfrust::ShaperData::new(&font_ref),
        );
        *grew |= d_new;
        let (instance, i_new) = self.instance_cache.get_or_insert_with(inst_key, || {
            harfrust::ShaperInstance::from_variations(&font_ref, variations_iter(&synthesis, style.variations))
        });
        *grew |= i_new;
        let harf_shaper = shaper_data.shaper(&font_ref).instance(Some(instance)).build();
        let (plan, p_new) = self.plan_cache.get_or_insert_with(plan_key, || {
            harfrust::ShapePlan::new(&harf_shaper, direction, Some(hb_script), hb_lang.as_ref(), &self.features_scratch)
        });
        *grew |= p_new;

        let mut buffer = self.buffer.take().unwrap_or_default();
        if build_ascii {
            let (built, returned) = AsciiShapeTable::build(
                blob.data(), face_index, &harf_shaper, plan, hb_lang.as_ref(), &self.features_scratch, buffer,
            );
            buffer = returned;
            self.ascii_cache.insert(
                plan_key,
                built.map_or(AsciiTableState::Ineligible, |t| AsciiTableState::Ready(Arc::from(t))),
            );
            *grew = true;
            if let Some(used_mask) = run_ascii_mask {
                if let Some(AsciiTableState::Ready(t)) = self.ascii_cache.get_mut(plan_key) {
                    if t.can_shape(run_text.as_bytes(), used_mask, analysis.is_plain_ascii, whole_text || require_ascii_table) {
                        let (metrics, upem) = resolve_metrics_in(
                            &mut self.metrics_cache, &blob, face_index, style.font_size, t.normalized_coords(), grew,
                        );
                        self.last_ascii_table = Some((Arc::clone(t), style.font_size / upem));
                        let metrics_index = builder.intern_metrics(metrics);
                        emit_ascii_run(
                            builder, text, byte_range, char_range, analysis.char_info(),
                            flattened.char_style_indices, style, run_style_idx, face_id,
                            metrics_index, upem, bidi_level, t, used_mask,
                        );
                        self.ascii_hits += 1;
                        self.buffer = Some(buffer);
                        return true;
                    }
                    if allow_segmented_ascii {
                        seg_plan = t.plan_segments(run_text.as_bytes(), used_mask, analysis.is_plain_ascii, whole_text);
                    }
                }
            }
        }

        if let Some(splan) = seg_plan
            && let Some(AsciiTableState::Ready(table)) = self.ascii_cache.get_mut(plan_key)
        {
            let seg_ctx = segmented::SegmentedShapeCtx {
                text,
                text_is_plain_ascii: analysis.is_plain_ascii,
                byte_range: byte_range.clone(),
                font_size: style.font_size,
                direction,
                hb_script,
                language: hb_lang.as_ref(),
                features: &self.features_scratch,
                harf_shaper: &harf_shaper,
                shaper_plan: plan,
                table,
            };
            let (result, returned_buf) = self.seg_scratch.try_shape(
                &seg_ctx,
                plan_key,
                &splan,
                buffer,
                &mut self.peak_buffer_chars,
                grew,
            );
            buffer = returned_buf;
            if !matches!(result, segmented::SegmentedShapeResult::Fallback) {
                let (metrics, upem) = resolve_metrics_in(
                    &mut self.metrics_cache, &blob, face_index, style.font_size, table.normalized_coords(), grew,
                );
                self.last_ascii_table = Some((Arc::clone(table), style.font_size / upem));
                let metrics_index = builder.intern_metrics(metrics);
                let (sg, gi, gp) = match &result {
                    segmented::SegmentedShapeResult::Retained => self.seg_scratch.output(),
                    segmented::SegmentedShapeResult::Transient { span_glyphs, glyph_infos, glyph_positions } => {
                        (span_glyphs.as_slice(), glyph_infos.as_slice(), glyph_positions.as_slice())
                    }
                    segmented::SegmentedShapeResult::Fallback => unreachable!(),
                };
                emit_segmented_ascii_run(
                    builder, text, byte_range, char_range, analysis.char_info(),
                    flattened.char_style_indices, style, run_style_idx, face_id,
                    metrics_index, upem, bidi_level, table, run_ascii_mask.unwrap_or(0),
                    sg, gi, gp,
                );
                self.ascii_hits += 1;
                self.buffer = Some(buffer);
                return true;
            }
        }
        if require_ascii_table {
            self.buffer = Some(buffer);
            return false;
        }

        // Standard HarfRust shaping pass.
        buffer.clear();
        buffer.set_cluster_level(harfrust::BufferClusterLevel::MonotoneCharacters);
        let run_chars = char_range.len();
        buffer.reserve(run_chars);
        if run_chars > self.peak_buffer_chars {
            self.peak_buffer_chars = run_chars;
            *grew = true;
        }
        for (char_idx, ch) in run_text.chars().enumerate() { buffer.add(ch, char_idx as u32); }
        // Must run after `buffer.add(...)` because `UnicodeBuffer::add` resets post-context.
        buffer.set_pre_context(&text[..byte_range.start]);
        buffer.set_post_context(&text[byte_range.end..]);
        buffer.set_direction(direction);
        buffer.set_script(hb_script);
        if let Some(lang) = hb_lang { buffer.set_language(lang); }
        self.harf_bytes_submitted = self.harf_bytes_submitted.saturating_add(run_text.len());
        let gbuf = harf_shaper.shape(
            buffer,
            harfrust::ShapeOptions::new()
                .plan(Some(plan))
                .features(&self.features_scratch)
                .point_size(Some(style.font_size)),
        );
        let coords = harf_shaper.coords();
        let (metrics, upem) = resolve_metrics_in(&mut self.metrics_cache, &blob, face_index, style.font_size, coords, grew);
        if run_ascii_mask.is_some()
            && let Some(AsciiTableState::Ready(table)) = self.ascii_cache.get_mut(plan_key)
        {
            self.last_ascii_table = Some((Arc::clone(table), style.font_size / upem));
        }
        let metrics_index = builder.intern_metrics(metrics);
        emit_harfrust_run(
            builder, text, byte_range, char_range, analysis.char_info(),
            flattened.char_style_indices, style, run_style_idx, face_id, metrics_index,
            upem, bidi_level, is_emoji, gbuf.glyph_infos(), gbuf.glyph_positions(),
            coords, &mut self.char_bytes_scratch,
        );
        self.buffer = Some(gbuf.clear());
        true
    }

}

fn resolve_metrics_in(
    cache: &mut SmallLru<MetricsKey, (FontMetrics, f32)>,
    blob: &FontBlob,
    index: u32,
    font_size: f32,
    coords: &[harfrust::NormalizedCoord],
    grew: &mut bool,
) -> (FontMetrics, f32) {
    let key = MetricsKeyRef { blob_id: blob.id(), index, size_bits: font_size.to_bits(), coords };
    let (val, inserted) = cache.get_or_insert_with(key, || {
            let Ok(fr) = skrifa::FontRef::from_index(blob.data(), index) else { return (FontMetrics::fallback(font_size), 1000.0); };
            let sk_coords: Vec<skrifa::instance::NormalizedCoord> = coords.iter().map(|c| skrifa::instance::NormalizedCoord::from_bits(c.to_bits())).collect();
            let m = skrifa::metrics::Metrics::new(&fr, skrifa::prelude::Size::new(font_size), skrifa::instance::LocationRef::new(&sk_coords));
            (FontMetrics::from_skrifa_metrics(&m, font_size), f32::from(m.units_per_em).max(1.0))
        });
    *grew |= inserted;
    *val
}

struct ItemizedSegment {
    byte_range: Range<usize>,
    char_range: Range<usize>,
    style_index: u32,
    script: Script,
    bidi_level: BidiLevel,
}

fn itemize_segments_in(
    text: &str,
    byte_range: Range<usize>,
    analysis: &Analysis,
    flattened: &FlattenedSpans<'_, '_>,
    inline_boxes: &[InlineBox],
) -> Vec<ItemizedSegment> {
    let infos = analysis.char_info();
    let char_count = infos.len();
    if char_count == 0 { return Vec::new(); }
    let has_splitting_box = inline_boxes.iter().any(|b| !b.is_transparent_overlay());
    if analysis.is_plain_ascii && analysis.bidi_levels().is_empty() && analysis.paragraph_level().is_ltr()
        && !flattened.has_multiple_styles && !has_splitting_box
    {
        let style_index = flattened.runs.first().map_or(0, |r| r.style_index);
        return vec![ItemizedSegment {
            byte_range, char_range: 0..char_count, style_index,
            script: Script::from_bytes(*b"Latn"), bidi_level: BidiLevel::new(0),
        }];
    }
    let slice = &text[byte_range.clone()];
    let mut out = Vec::new();
    let mut box_idx = 0_usize;
    let mut chars = slice.char_indices().enumerate().peekable();
    let (mut seg_start_c, mut seg_start_b) = (0_usize, byte_range.start);
    while seg_start_c < char_count {
        let start_si = flattened.char_style_index(seg_start_c);
        let start_style = &flattened.styles[start_si as usize];
        let start_lvl = analysis.level_at(seg_start_c);
        let mut resolved_script = infos[seg_start_c].script;
        let start_ch = chars.next().map(|(_, (_, ch))| ch);
        let mut cjk_common_seen = start_ch.is_some_and(|ch| is_cjk_common_char(ch, resolved_script));
        while box_idx < inline_boxes.len()
            && (inline_boxes[box_idx].is_transparent_overlay() || inline_boxes[box_idx].index <= seg_start_b)
        {
            box_idx += 1;
        }
        let (end_c, end_b) = loop {
            let Some(&(ci, (rel_bi, ch))) = chars.peek() else { break (char_count, byte_range.end) };
            let bi = byte_range.start + rel_bi;
            while box_idx < inline_boxes.len() && inline_boxes[box_idx].is_transparent_overlay() {
                box_idx += 1;
            }
            if box_idx < inline_boxes.len() && inline_boxes[box_idx].index == bi { break (ci, bi); }
            let si = flattened.char_style_index(ci);
            if si != start_si && !flattened.styles[si as usize].same_shaping_as(start_style) { break (ci, bi); }
            if analysis.level_at(ci) != start_lvl { break (ci, bi); }
            let sc = infos[ci].script;
            if is_cjk_common_char(ch, sc) {
                if !is_neutral_script(resolved_script) && !is_cjk_script(resolved_script) {
                    break (ci, bi);
                }
                cjk_common_seen = true;
            } else if !is_neutral_script(sc) {
                if cjk_common_seen && !is_cjk_script(sc) {
                    break (ci, bi);
                }
                if is_neutral_script(resolved_script) {
                    resolved_script = sc;
                } else if sc != resolved_script {
                    break (ci, bi);
                }
            }
            chars.next();
        };
        let iso = if is_neutral_script(resolved_script) {
            if cjk_common_seen { Script::from_bytes(*b"Hani") } else { Script::from_bytes(*b"Latn") }
        } else {
            script_to_iso15924(resolved_script)
        };
        out.push(ItemizedSegment { byte_range: seg_start_b..end_b, char_range: seg_start_c..end_c, style_index: start_si, script: iso, bidi_level: start_lvl });
        seg_start_c = end_c;
        seg_start_b = end_b;
    }
    out
}

fn build_harfrust_features(style: &SpanInput<'_>, out: &mut Vec<harfrust::Feature>) {
    out.clear();
    if style.letter_spacing.abs() > 1e-6 {
        for tag in [b"liga", b"clig", b"dlig", b"hlig"] {
            out.push(harfrust::Feature::new(harfrust::Tag::new(tag), 0, ..));
        }
    }
    for f in style.features {
        out.push(harfrust::Feature::new(harfrust::Tag::new(&f.tag), u32::from(f.value), ..));
    }
}

fn variations_iter<'a>(synth: &'a Synthesis, vars: &'a [Variation]) -> impl Iterator<Item = harfrust::Variation> + 'a {
    synth.variation_settings().iter().map(|&(tag, val)| harfrust::Variation { tag: harfrust::Tag::new(&tag), value: val })
        .chain(vars.iter().map(|v| harfrust::Variation { tag: harfrust::Tag::new(&v.tag), value: v.value }))
}
#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"))]
#[allow(clippy::too_many_arguments)]
fn emit_platform_run(
    builder: &mut ShapedParagraphBuilder,
    text: &str,
    byte_range: Range<usize>,
    char_range: Range<usize>,
    infos: &[super::analyze::CharInfo],
    char_style_indices: &[u32],
    style: &SpanInput<'_>,
    run_style_idx: u32,
    face_id: u32,
    metrics_index: u32,
    bidi_level: BidiLevel,
) {
    let run_text = &text[byte_range.clone()];
    if run_text.is_empty() { return; }
    let mut graphemes: Vec<u32> = Vec::new();
    let mut g_char_starts: Vec<usize> = Vec::new();
    let mut units: Vec<u32> = Vec::new();
    for (ci_rel, (bi_rel, _)) in run_text.char_indices().enumerate() {
        let info = infos[char_range.start + ci_rel];
        if ci_rel == 0 || info.is_grapheme_start() {
            graphemes.push(bi_rel as u32);
            g_char_starts.push(ci_rel);
        }
        if ci_rel == 0 || info.is_soft_wrap_before() {
            units.push(bi_rel as u32);
        }
    }
    let glyphs = crate::fonts::platform_face::shape_engine_run(
        run_text, style.font_size, style.weight.value(),
        style.font_style != crate::fonts::locale::FontStyle::Normal, bidi_level.is_rtl(),
        style.locale.as_ref().map(|l| l.as_str()), &units, &graphemes,
    );
    let (cluster_start, glyph_start) = (builder.clusters.len() as u32, builder.glyphs.len() as u32);
    let (mut run_advance, mut run_multi_span) = (0.0_f32, false);
    for (gi, &g_rel) in graphemes.iter().enumerate() {
        let b_start = byte_range.start + g_rel as usize;
        let b_end = graphemes.get(gi + 1).map_or(byte_range.end, |&n| byte_range.start + n as usize);
        let info = infos[char_range.start + g_char_starts[gi]];
        let c_style = if char_style_indices.is_empty() { 0 } else { char_style_indices[char_range.start + g_char_starts[gi]] };
        if c_style != run_style_idx { run_multi_span = true; builder.has_multi_span_cluster = true; }
        let (gid, adv, _x_off) = glyphs.get(gi).copied().unwrap_or((1, 0.0, 0.0));
        let is_nl = info.whitespace == super::unicode::Whitespace::Newline;
        let first_ch = text[b_start..].chars().next().unwrap_or('\0');
        cluster_map::record_cluster_l1(builder, builder.clusters.len() as u32, info, first_ch);
        let spacing_extra = if is_nl { 0.0 } else {
            let mut extra = 0.0_f32;
            if style.letter_spacing != 0.0 && !super::unicode::is_zero_width_format_control(first_ch) { extra += style.letter_spacing; }
            if style.word_spacing != 0.0 && info.whitespace.is_space_or_nbsp() { extra += style.word_spacing; }
            extra
        };
        let final_adv = if is_nl { 0.0 } else { adv + spacing_extra };
        run_advance += final_adv;
        builder.clusters.push(super::shaped::ShapedCluster::new(
            b_start as u32, (b_end - b_start).min(u16::MAX as usize) as u16, final_adv, gid,
            if is_nl { 0 } else { 1 }, !is_nl, info.whitespace, info.is_soft_wrap_before(),
            info.is_word_boundary(), false, true,
        ));
        builder.cluster_style_indices.push(c_style);
    }
    let flags = if run_multi_span { super::shaped::RUN_FLAG_HAS_MULTI_SPAN } else { 0 };
    builder.run_style_indices.push(run_style_idx);
    builder.runs.push(super::shaped::ShapedRun {
        byte_start: byte_range.start as u32, byte_end: byte_range.end as u32,
        cluster_start, cluster_end: builder.clusters.len() as u32,
        glyph_start, glyph_end: builder.glyphs.len() as u32,
        face_id, span_id: style.span_id, font_size: style.font_size, advance: run_advance,
        mono_shift_px: style.mono_shift_px, metrics_index, coords_start: 0, coords_len: 0,
        bidi_level, synth_bold: style.synth_bold, flags,
    });
}