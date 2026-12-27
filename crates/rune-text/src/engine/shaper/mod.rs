//! `(StyleRun × Script × BidiLevel)` itemizer, `Shaper` LRU caches (`ShaperData`,
//! `ShaperInstance`, `ShapePlan`, `RunMetrics`, `AsciiTableCache`), explicit `ascii_font_hint`,
//! and `SHAPER_GAUGE` reporting (zero thread-locals).

#![forbid(unsafe_code)]

use std::num::NonZeroU64;
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use rune_font::{
    Direction, Feature as FontFeature, FontRef, ShapePlan, ShaperData, ShaperInstance, Tag,
    UnicodeBuffer, tags,
};

use crate::fonts::collection::{FamilyId, FontCollection};
use crate::fonts::locale::{Language, Script};

use super::analyze::Analysis;
use super::ascii_table::{AsciiShapeTable, FaceAuditCache, PUNCT_VIRTUAL_MASK, PunctSeed, scan_run_ascii};
use super::shaped::ShapedParagraphBuilder;
use super::spans::{FlattenedSpans, SpanInput};
use super::unicode::script_to_opentype;
use super::{BidiLevel, FontMetrics, InlineBox};

mod cache;
#[cfg(test)]
mod cache_tests;
pub mod cluster_map;
mod emit_punct;
mod face_select;
#[cfg(test)]
mod face_select_tests;
mod fast_ltr;
mod run;
mod segmented;
#[cfg(test)]
mod segmented_tests;
mod window;

pub(crate) use cache::note_ascii_exact_masks_init;
pub(super) use face_select::FirstFaceCache;
pub(super) use fast_ltr::StyleMetricsHint;
pub(crate) use window::AsciiCert;

use cache::{
    AsciiHotCache, AsciiHotKeyRef, DataKey, HotOutcome, HotProbe, InstanceKey, InstanceKeyRef, MetricsKey,
    NormalizedCoords, PlanKey, PlanKeyRef, SmallLru, intern_selected_face, resolve_metrics_in,
};
use cluster_map::{
    FaceBucketCache, GraphemeCluster, SelectedFace, emit_ascii_run_with_hint,
    select_face_for_cluster_cached,
};
use emit_punct::{CharFlags, RunStyles};
use face_select::CachedFace;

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

enum AsciiTableState { Cold(u8), Ready(Arc<AsciiShapeTable>, Option<Box<PunctSeed>>), Ineligible }

/// First-party `rune-font` shaper with LRU caches and verified-ASCII fast path.
pub struct Shaper {
    data_cache: SmallLru<DataKey, ShaperData>,
    instance_cache: SmallLru<InstanceKey, ShaperInstance>,
    plan_cache: SmallLru<run::ShapePlanKey, ShapePlan>,
    metrics_cache: SmallLru<MetricsKey, (FontMetrics, f32)>,
    ascii_cache: SmallLru<PlanKey, AsciiTableState>,
    ascii_hot: AsciiHotCache,
    pub(super) face_audit_cache: FaceAuditCache,
    buffer: Option<UnicodeBuffer>,
    seg_scratch: segmented::SegmentedAsciiScratch,
    features_scratch: Vec<FontFeature>,
    cluster_scratch: GraphemeCluster,
    family_scratch: Vec<FamilyId>,
    face_buckets: FaceBucketCache,
    char_bytes_scratch: Vec<u32>,
    char_offsets_scratch: Vec<usize>,
    segments_scratch: Vec<window::ItemizedSegment>,
    fused_runs_scratch: Vec<fast_ltr::FusedRun>,
    box_splits_scratch: Vec<usize>,
    pub(super) window_builder: Option<Box<ShapedParagraphBuilder>>,
    pub(crate) pre_trak_scratch: Vec<(Range<usize>, f32)>,
    /// `(shaped_epoch, collection_epoch)` that last required a fallback-`trak` retry.
    pub(crate) fallback_trak_retry_epoch: Option<(u64, u64)>,
    peak_buffer_chars: usize,
    harf_bytes_submitted: usize,
    pub ascii_fast_path: bool,
    pub per_glyph_letter_spacing: bool,
    pub ascii_font_hint: Option<AsciiFontHint>,
    pub ascii_hits: u64,
    last_ascii_table: Option<(Arc<AsciiShapeTable>, f32)>,
    capture_last_ascii_table: bool,
    last_certified_ascii_table: Option<NonZeroU64>,
    cached_lru_bytes: usize,
    exact_masks_epoch: usize,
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
            ascii_hot: AsciiHotCache::default(),
            face_audit_cache: FaceAuditCache::new(),
            buffer: Some(UnicodeBuffer::new()),
            seg_scratch: segmented::SegmentedAsciiScratch::new(),
            features_scratch: Vec::new(),
            cluster_scratch: GraphemeCluster::default(),
            family_scratch: Vec::new(),
            face_buckets: FaceBucketCache::default(),
            char_bytes_scratch: Vec::new(),
            char_offsets_scratch: Vec::new(),
            segments_scratch: Vec::new(),
            fused_runs_scratch: Vec::new(),
            box_splits_scratch: Vec::new(),
            window_builder: None,
            pre_trak_scratch: Vec::new(),
            fallback_trak_retry_epoch: None,
            peak_buffer_chars: 0,
            harf_bytes_submitted: 0,
            ascii_fast_path: true,
            per_glyph_letter_spacing: false,
            ascii_font_hint: None,
            ascii_hits: 0,
            last_ascii_table: None,
            capture_last_ascii_table: false,
            last_certified_ascii_table: None,
            cached_lru_bytes: 0,
            exact_masks_epoch: 0,
            last_reported_bytes: 0,
        }
    }

    #[inline]
    pub(super) fn first_face_cache_mut(&mut self) -> &mut FirstFaceCache {
        self.face_buckets.first_face_mut()
    }

    #[inline]
    pub(crate) fn clear_last_ascii_table(&mut self) {
        self.last_ascii_table = None;
        self.capture_last_ascii_table = true;
    }

    #[inline]
    pub(crate) fn take_last_ascii_table(&mut self) -> Option<(Arc<AsciiShapeTable>, f32)> {
        self.capture_last_ascii_table = false;
        self.last_ascii_table.take()
    }

    #[inline]
    pub(crate) fn last_features(&self) -> &[FontFeature] {
        &self.features_scratch
    }

    #[inline]
    pub(crate) fn clear_last_certified_ascii_table(&mut self) {
        self.last_certified_ascii_table = None;
    }

    #[inline]
    pub(crate) fn take_last_certified_ascii_table(&mut self) -> Option<NonZeroU64> {
        self.last_certified_ascii_table.take()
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

    #[cfg(test)]
    pub(crate) fn plan_cache_len(&self) -> usize {
        self.plan_cache.entries.len()
    }

    pub fn clear_caches(&mut self) {
        fn drop_vec<T>(v: &mut Vec<T>) { v.clear(); v.shrink_to(0); }
        self.data_cache.clear();
        self.instance_cache.clear();
        self.plan_cache.clear();
        self.metrics_cache.clear();
        self.ascii_cache.clear();
        self.ascii_hot.clear();
        self.face_audit_cache.clear();
        self.last_ascii_table = None;
        self.capture_last_ascii_table = false;
        self.last_certified_ascii_table = None;
        self.seg_scratch.clear_and_shrink();
        self.buffer = Some(UnicodeBuffer::new());
        self.peak_buffer_chars = 0;
        drop_vec(&mut self.features_scratch);
        drop_vec(&mut self.cluster_scratch.chars);
        drop_vec(&mut self.family_scratch);
        self.face_buckets.clear_and_shrink();
        drop_vec(&mut self.char_bytes_scratch);
        drop_vec(&mut self.char_offsets_scratch);
        drop_vec(&mut self.segments_scratch);
        drop_vec(&mut self.fused_runs_scratch);
        drop_vec(&mut self.box_splits_scratch);
        self.window_builder = None;
        drop_vec(&mut self.pre_trak_scratch);
        self.fallback_trak_retry_epoch = None;
        self.sync_retained_bytes();
    }

    pub fn retained_bytes(&self) -> usize {
        self.lru_retained_bytes() + self.scratch_retained_bytes()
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
        if !analysis.fast_flags.is_empty() {
            let mut owned = analysis.clone();
            owned.ensure_info(text);
            self.shape_into_ref(text, fast_ltr::AnalysisRef::Mut(&mut owned), fast_ltr::FlattenedRef::Shared(flattened), inline_boxes, collection, builder);
            return;
        }
        self.shape_into_ref(text, fast_ltr::AnalysisRef::Shared(analysis), fast_ltr::FlattenedRef::Shared(flattened), inline_boxes, collection, builder);
    }

    #[allow(clippy::too_many_arguments)]
    fn shape_segment(
        &mut self, text: &str, analysis: &Analysis, flattened: &FlattenedSpans<'_, '_>,
        style: &SpanInput<'_>, seg: &window::ItemizedSegment, collection: &FontCollection,
        identity: (u64, u64), builder: &mut ShapedParagraphBuilder, grew: &mut bool,
        allow_segmented_ascii: bool, win_policy: Option<window::WindowPolicy<'_>>,
    ) -> bool {
        let (style_index, script, bidi_level) = (seg.style_index, seg.script, seg.bidi_level);
        let (byte_range, char_range) = (seg.byte_range.clone(), seg.char_range.clone());
        let seg_text = &text[byte_range.clone()];
        let is_ascii_len = byte_range.len() == char_range.len();
        let allow_punct = win_policy.is_none();
        let ascii_ok = self.ascii_fast_path && bidi_level.is_ltr() && script == Script::from_bytes(*b"Latn");
        if ascii_ok && flattened.has_multiple_styles && !seg.uniform_font_query
            && seg.all_ascii_or_ext_punct && (allow_punct || is_ascii_len)
        {
            debug_assert!(scan_run_ascii(seg_text.as_bytes(), is_ascii_len, allow_punct).is_some());
            return self.shape_ascii_font_runs(text, analysis, flattened, byte_range, char_range, script, bidi_level, collection, identity, builder, grew, allow_segmented_ascii, win_policy);
        }
        let ascii_mask = ascii_ok.then(|| scan_run_ascii(seg_text.as_bytes(), is_ascii_len, allow_punct)).flatten();

        if let Some(used_mask) = ascii_mask {
            let mut last_ok = style_index;
            let uniform_font = seg.uniform_font_query
                || !flattened.has_multiple_styles
                || flattened.char_style_indices[char_range.clone()].iter().all(|&si| {
                    if si == last_ok || si == style_index { return true; }
                    let ok = flattened.styles[si as usize].same_font_query_as(style);
                    if ok { last_ok = si; }
                    ok
                });
            if uniform_font {
                if let Some(matched) = self.face_buckets.select_ascii_face_cached(collection, identity, &style.families, style.attributes(), used_mask, self.ascii_font_hint, None) {
                    let sel = matched.as_ref(self.face_buckets.first_face());
                    let Some(req_ascii) = face_select::face_allowed(win_policy, sel.face.blob(), sel.face.index()) else { return false; };
                    return self.shape_single_run(text, analysis, flattened, style, style_index, byte_range, char_range, script, bidi_level, matched, Some(used_mask), seg.single_style, builder, grew, allow_segmented_ascii, req_ascii, HotProbe::Lookup);
                }
            } else {
                return self.shape_ascii_font_runs(text, analysis, flattened, byte_range, char_range, script, bidi_level, collection, identity, builder, grew, allow_segmented_ascii, win_policy);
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
                collection, c_si, &c_style.families, c_style.families.explicit_len(), c_style.attributes(), script, c_style.locale,
                &self.cluster_scratch, &mut self.family_scratch, &mut self.face_buckets,
            ) else { c = g_end; continue; };
            let Some(next_req) = face_select::face_allowed(win_policy, next_face.face.blob(), next_face.face.index()) else {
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
                        rb, rc, script, bidi_level, CachedFace::Owned(face), None, false, builder, grew, allow_segmented_ascii, cur_req_ascii, HotProbe::Lookup,
                    ) {
                        self.char_offsets_scratch = char_offsets;
                        return false;
                    }
                    (run_c_start, cur_face, cur_req_ascii) = (c, Some(next_face), next_req);
                }
                None => { (run_c_start, cur_face, cur_req_ascii) = (c, Some(next_face), next_req); }
            }
            c = g_end;
        }
        let mut ok = true;
        if let Some(face) = cur_face {
            let (rb, rc) = (char_offsets[run_c_start]..char_offsets[char_range.len()], (char_range.start + run_c_start)..char_range.end);
            let rs = flattened.char_style_index(rc.start);
            ok = self.shape_single_run(
                text, analysis, flattened, &flattened.styles[rs as usize], rs,
                rb, rc, script, bidi_level, CachedFace::Owned(face), None, false, builder, grew, allow_segmented_ascii, cur_req_ascii, HotProbe::Lookup,
            );
        }
        self.char_offsets_scratch = char_offsets;
        ok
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
        selected: CachedFace,
        known_ascii_mask: Option<u128>,
        single_style: bool,
        builder: &mut ShapedParagraphBuilder,
        grew: &mut bool,
        allow_segmented_ascii: bool,
        require_ascii_table: bool,
        hot_probe: HotProbe,
    ) -> bool {
        self.last_certified_ascii_table = None;
        let direction = if bidi_level.is_rtl() { Direction::RightToLeft } else { Direction::LeftToRight };
        let is_latn = script == Script::from_bytes(*b"Latn");
        let (blob_id, face_index, synthesis, is_emoji) = {
            let sel = selected.as_ref(self.face_buckets.first_face());
            (sel.face.blob().id(), sel.face.index(), sel.synthesis, sel.is_emoji)
        };
        let synth = synthesis.variation_settings();
        let run_text = &text[byte_range.clone()];
        let ltr_fast = self.ascii_fast_path && direction == Direction::LeftToRight;
        let hb_non_latn = (ltr_fast && !is_latn).then(|| script_to_opentype(script));
        let run_ascii_mask = (ltr_fast && hb_non_latn.is_none_or(|hs| hs == tags::LATN))
            .then(|| known_ascii_mask.or_else(|| scan_run_ascii(run_text.as_bytes(), byte_range.len() == char_range.len(), !require_ascii_table))).flatten();
        let whole_text = byte_range.start == 0 && byte_range.end == text.len();
        let hot_key = (run_ascii_mask.is_some() && is_latn && style.locale.is_none())
            .then(|| AsciiHotKeyRef::try_new(blob_id, face_index, style.font_size.to_bits(), style.letter_spacing.abs() > 1e-6, synth, style.variations, style.features)).flatten();
        let rejected_slot = match hot_probe {
            HotProbe::Rejected(slot) => Some(slot),
            HotProbe::Skip => None,
            HotProbe::Lookup => if let (Some(hk), Some(used_mask)) = (&hot_key, run_ascii_mask) {
                match self.try_shape_ascii_hot(hk, text, analysis, RunStyles::from_slice(flattened.char_style_indices), style, run_style_idx, &byte_range, &char_range, bidi_level, &selected, used_mask, whole_text, require_ascii_table, single_style, builder) {
                    HotOutcome::Hit(_) => return true,
                    HotOutcome::RejectedByContext(slot) => Some(slot),
                    HotOutcome::Miss => None,
                }
            } else { None },
        };
        let hb_script = hb_non_latn.unwrap_or_else(|| script_to_opentype(script));
        let sel = selected.as_ref(self.face_buckets.first_face());
        let blob = sel.face.blob();
        build_shaper_features(style, !is_cursive_script(script), blob.data(), face_index, &mut self.features_scratch);
        let font_ref = (!crate::fonts::WEB_PLATFORM_TEXT && (!synth.is_empty() || !style.variations.is_empty()))
            .then(|| FontRef::from_index(blob.data(), face_index).ok())
            .flatten();
        let norm_coords = NormalizedCoords::resolve(font_ref.as_ref(), synth, style.variations);
        let inst_key = InstanceKeyRef { blob_id, index: face_index, coords: norm_coords.as_slice() };
        let plan_key = PlanKeyRef {
            instance: inst_key,
            dir: u8::from(bidi_level.is_rtl()),
            script: script.to_bytes(),
            lang: style.locale.as_ref().map(Language::as_str),
            features: &self.features_scratch,
        };
        let face_id = intern_selected_face(builder, sel);

        let mut build_ascii = false;
        let mut ensure_punct = false;
        let mut seg_plan = None;
        if let Some(used_mask) = run_ascii_mask {
            let large = run_text.len() >= ASCII_WARMUP_BYTES;
            let mut check_warm_face = false;
            let lookup = match rejected_slot {
                Some(slot) => self.ascii_cache.entries.get_mut(slot).map(|(_, st, _)| (slot, st, true)),
                None => self.ascii_cache.get_mut_with_slot(plan_key).map(|(slot, st)| (slot, st, false)),
            };
            match lookup {
                Some((ascii_slot, AsciiTableState::Ready(table, punct_seed), pre_rejected)) => {
                    if !pre_rejected && (used_mask & PUNCT_VIRTUAL_MASK) != 0 && punct_seed.is_some() {
                        ensure_punct = true;
                    } else if !pre_rejected && {
                        #[cfg(test)]
                        cache::test_counters::note_ctx_check();
                        table.can_shape_or_punct_in_context(text.as_bytes(), byte_range.clone(), used_mask, analysis.is_plain_ascii, analysis.is_plain_ascii_or_ui_punct, whole_text || require_ascii_table)
                    } {
                        let (metrics_slot, metrics, upem) = resolve_metrics_in(
                            &mut self.metrics_cache, &mut self.ascii_hot, blob, face_index, style.font_size, table.normalized_coords(), grew,
                        );
                        if let Some(hk) = &hot_key { self.ascii_hot.insert(hk, ascii_slot, metrics_slot); }
                        if self.capture_last_ascii_table { self.last_ascii_table = Some((Arc::clone(table), style.font_size / upem)); }
                        if whole_text && analysis.is_plain_ascii && !bidi_level.is_rtl() && is_latn && !require_ascii_table {
                            self.last_certified_ascii_table = table.id();
                        }
                        let metrics_index = builder.intern_metrics(metrics);
                        emit_ascii_run_with_hint(
                            builder, text, byte_range, char_range, CharFlags::Info(analysis.char_info()),
                            RunStyles::from_slice(flattened.char_style_indices), style, run_style_idx, face_id,
                            metrics_index, upem, bidi_level, table, used_mask, single_style,
                        );
                        self.ascii_hits += 1;
                        return true;
                    } else if !whole_text
                        && !require_ascii_table
                        && !analysis.is_plain_ascii
                        && (used_mask & PUNCT_VIRTUAL_MASK) == 0
                        && punct_seed.is_some()
                        && (used_mask & (table.edge_context_unsafe_mask | table.non_ascii_context_unsafe_mask)) != 0
                    {
                        ensure_punct = true;
                    } else if allow_segmented_ascii && byte_range.len() == char_range.len() {
                        seg_plan = table.plan_segments_in_context(text.as_bytes(), byte_range.clone(), used_mask, analysis.is_plain_ascii);
                    }
                }
                Some((_, AsciiTableState::Cold(runs), _)) => {
                    *runs = runs.saturating_add(1);
                    build_ascii = *runs >= ASCII_WARMUP_RUNS || large;
                    check_warm_face = !build_ascii;
                }
                Some((_, AsciiTableState::Ineligible, _)) => {}
                None => {
                    if self.ascii_cache.insert(plan_key, AsciiTableState::Cold(1)) { self.ascii_hot.clear(); }
                    *grew = true;
                    build_ascii = large;
                    check_warm_face = !large;
                }
            }
            if check_warm_face && self.has_ready_ascii_face(blob_id, face_index) {
                build_ascii = true;
            }
        }

        if require_ascii_table && !build_ascii { return false; }
        let ctx = run::RunContext {
            text, analysis, flattened, style, run_style_idx, byte_range, char_range, script,
            hb_script, direction, bidi_level, is_latn, is_emoji, face_id, face_index, whole_text,
            single_style, run_ascii_mask, hot_key, inst_key, selected: &selected,
            allow_segmented_ascii, require_ascii_table, build_ascii, ensure_punct,
        };
        self.shape_single_run_cold(&ctx, seg_plan, builder, grew)
    }

    #[inline]
    fn has_ready_ascii_face(&self, blob_id: u64, face_index: u32) -> bool {
        self.ascii_cache.entries.iter().any(|(k, st, _)| {
            matches!(st, AsciiTableState::Ready(..))
                && k.instance.blob_id == blob_id
                && k.instance.index == face_index
        })
    }
}

#[inline]
fn capture_ascii_hit(
    last_table: &mut Option<(Arc<AsciiShapeTable>, f32)>,
    features_scratch: &mut Vec<FontFeature>,
    table: &Arc<AsciiShapeTable>,
    px_scale: f32,
    features: &[([u8; 4], u32)],
) {
    *last_table = Some((Arc::clone(table), px_scale));
    features_scratch.clear();
    features_scratch.extend(features.iter().map(|&(t, v)| FontFeature::new(Tag::new(t), v)));
}


#[inline]
fn face_has_stat_trak(blob_data: &[u8], face_index: u32) -> bool {
    if crate::fonts::WEB_PLATFORM_TEXT { return false; }
    FontRef::from_index(blob_data, face_index).is_ok_and(|f| {
        f.table_record(tags::STAT).is_some() && f.table_record(Tag::new(*b"trak")).is_some()
    })
}

/// Whether `script` is a joined/cursive script where letter spacing must not pull connected
/// glyphs apart (CSS Text 3 and Skia `SkParagraph`).
#[inline]
pub(super) fn is_cursive_script(script: Script) -> bool {
    matches!(
        &script.to_bytes(),
        b"Arab" | b"Rohg" | b"Mand" | b"Mong" | b"Nkoo" | b"Phag" | b"Syrc"
    )
}

fn build_shaper_features(
    style: &SpanInput<'_>,
    apply_letter_spacing: bool,
    blob_data: &[u8],
    face_index: u32,
    out: &mut Vec<FontFeature>,
) {
    out.clear();
    if apply_letter_spacing && style.letter_spacing.abs() > 1e-6 {
        for tag in [*b"liga", *b"clig", *b"dlig", *b"hlig"] {
            out.push(FontFeature::new(Tag::new(tag), 0));
        }
    }
    let mut skip_trak: Option<bool> = None;
    for f in style.features {
        // `TextSystem` compensates AAT `trak` via `fonts::trak::Trak::spacing` only when a face
        // carries both `STAT` and `trak` (matching `Trak::of` and HarfRust 0.15.0 `shaper_font.rs`).
        // On those faces, skip `'trak'` (including entries kept by
        // `family_features::merge_family_features`) so `rune-font` does not disable it ahead of
        // `Trak::spacing` and double-cancel tracking; on `trak`-only faces, keep `'trak'` so
        // callers can still toggle `rune-font`'s standalone `trak` support.
        if f.tag == *b"trak"
            && *skip_trak.get_or_insert_with(|| face_has_stat_trak(blob_data, face_index))
        {
            continue;
        }
        out.push(FontFeature::new(Tag::new(f.tag), u32::from(f.value)));
    }
}

#[cfg(test)]
thread_local! {
    static PLAN_COMPILES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(super) fn note_plan_compile() {
    PLAN_COMPILES.with(|c| c.set(c.get().saturating_add(1)));
}

#[cfg(test)]
pub(crate) fn take_plan_compiles() -> usize {
    PLAN_COMPILES.with(|c| c.replace(0))
}
