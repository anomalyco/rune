//! Windowed incremental shaping helpers and `AsciiShapeTable` full-run certification for
//! contextual faces (`#8115`).

#![forbid(unsafe_code)]

use std::num::NonZeroU64;
use std::ops::Range;

use rune_font::{Direction, FontRef, Language as FontLanguage, ShapePlan, ShaperData, ShaperInstance};
use rune_unicode::Script as UnicodeScript;

use crate::fonts::collection::FontCollection;
use crate::fonts::locale::{Language, Script, Synthesis};

use super::super::analyze::{Analysis, CharInfo};
use super::super::ascii_table::{MAX_CONTEXT_PAD, decode_punct_at, scan_plain_ascii};
use super::super::incremental::VerifiedFace;
use super::super::shaped::{ShapedParagraphBuilder, snap_sorted_offsets};
use super::super::spans::{FlattenedSpans, FlattenedStyles, SpanInput};
use super::super::unicode::{
    is_cjk_common_char, is_cjk_script, is_neutral_script, script_to_iso15924, script_to_opentype,
};
use super::super::{BidiLevel, InlineBox};
use super::cache::{DataKey, InstanceKeyRef, NormalizedCoords, PlanKeyRef};
use super::{AsciiTableState, Shaper, build_shaper_features};

/// Policy governing face admission and contextual-face `AsciiShapeTable` certification during
/// windowed Stage-1 shaping.
#[derive(Clone, Copy)]
pub(super) struct WindowPolicy<'a> {
    pub(super) verified_faces: Option<&'a [VerifiedFace]>,
    pub(super) require_ascii_table: bool,
}

/// Outcome of [`Shaper::ascii_table_certifies_texts`].
///
/// `Certified(Some(id))` records the non-recycled identity of the immutable `AsciiShapeTable`
/// that certified `new_text` when the edit bounds were verified and narrowed; full-length
/// fallbacks conservatively yield `Certified(None)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AsciiCert {
    Rejected,
    Certified(Option<NonZeroU64>),
}

#[cfg(test)]
thread_local! {
    static OLD_CERTIFY_SCAN_BYTES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
fn record_old_certify_scan_bytes(len: usize) {
    OLD_CERTIFY_SCAN_BYTES.with(|c| c.set(c.get() + len));
}

#[cfg(test)]
pub(crate) fn take_old_certify_scan_bytes() -> usize {
    OLD_CERTIFY_SCAN_BYTES.with(|c| c.replace(0))
}

const MAX_WINDOW_BUILDER_VEC_CAP: usize = 4_096;

#[inline]
fn reset_window_vec<T>(v: &mut Vec<T>) {
    v.clear();
    if v.capacity() > MAX_WINDOW_BUILDER_VEC_CAP {
        v.shrink_to(MAX_WINDOW_BUILDER_VEC_CAP);
    }
}

#[inline]
fn vec_heap_bytes<T>(v: &Vec<T>) -> usize {
    v.capacity().saturating_mul(std::mem::size_of::<T>())
}

fn reset_window_builder(
    builder: &mut ShapedParagraphBuilder,
    text_len: u32,
    base_level: BidiLevel,
    quantize: bool,
) {
    let ShapedParagraphBuilder {
        text_len: dst_text_len,
        base_level: dst_base_level,
        quantize: dst_quantize,
        has_notdef,
        runs,
        run_style_indices,
        clusters,
        glyphs,
        faces,
        font_metrics,
        normalized_coords,
        span_metrics,
        span_flags,
        style_span_ids,
        cluster_style_indices,
        has_multi_span_cluster,
        expected_clusters,
        ligature_advances,
        large_cluster_byte_lens,
        large_cluster_glyph_lens,
        large_run_coords,
        para_base_levels,
        l1_resettable_clusters,
        isolate_events,
    } = builder;
    *dst_text_len = text_len;
    *dst_base_level = base_level;
    *dst_quantize = quantize;
    *has_notdef = false;
    *has_multi_span_cluster = false;
    *expected_clusters = 0;
    reset_window_vec(runs);
    reset_window_vec(run_style_indices);
    reset_window_vec(clusters);
    reset_window_vec(glyphs);
    reset_window_vec(faces);
    reset_window_vec(font_metrics);
    reset_window_vec(normalized_coords);
    reset_window_vec(span_metrics);
    reset_window_vec(span_flags);
    reset_window_vec(style_span_ids);
    reset_window_vec(cluster_style_indices);
    reset_window_vec(ligature_advances);
    reset_window_vec(large_cluster_byte_lens);
    reset_window_vec(large_cluster_glyph_lens);
    reset_window_vec(large_run_coords);
    reset_window_vec(para_base_levels);
    reset_window_vec(l1_resettable_clusters);
    reset_window_vec(isolate_events);
}

impl Shaper {
    /// Heap bytes retained by the pooled incremental [`ShapedParagraphBuilder`] (box + 18 `Vec`
    /// capacities, excluding shared `FontBlob` bytes).
    pub(crate) fn window_builder_retained_bytes(&self) -> usize {
        let Some(b) = self.window_builder.as_deref() else {
            return 0;
        };
        let ShapedParagraphBuilder {
            text_len: _,
            base_level: _,
            quantize: _,
            has_notdef: _,
            runs,
            run_style_indices,
            clusters,
            glyphs,
            faces,
            font_metrics,
            normalized_coords,
            span_metrics,
            span_flags,
            style_span_ids,
            cluster_style_indices,
            has_multi_span_cluster: _,
            expected_clusters: _,
            ligature_advances,
            large_cluster_byte_lens,
            large_cluster_glyph_lens,
            large_run_coords,
            para_base_levels,
            l1_resettable_clusters,
            isolate_events,
        } = b;
        std::mem::size_of::<ShapedParagraphBuilder>()
            + vec_heap_bytes(runs)
            + vec_heap_bytes(run_style_indices)
            + vec_heap_bytes(clusters)
            + vec_heap_bytes(glyphs)
            + vec_heap_bytes(faces)
            + vec_heap_bytes(font_metrics)
            + vec_heap_bytes(normalized_coords)
            + vec_heap_bytes(span_metrics)
            + vec_heap_bytes(span_flags)
            + vec_heap_bytes(style_span_ids)
            + vec_heap_bytes(cluster_style_indices)
            + vec_heap_bytes(ligature_advances)
            + vec_heap_bytes(large_cluster_byte_lens)
            + vec_heap_bytes(large_cluster_glyph_lens)
            + vec_heap_bytes(large_run_coords)
            + vec_heap_bytes(para_base_levels)
            + vec_heap_bytes(l1_resettable_clusters)
            + vec_heap_bytes(isolate_events)
    }

    /// Lazily initializes and reuses `self.window_builder` to shape `win_byte_range` of
    /// `full_text`, returning `None` if windowed shaping must abort to a full-run pass.
    ///
    /// Clears all 18 backing `Vec`s in place (shrinking any past `4,096` capacity) before reuse
    /// and on failure, always restores `self.window_builder`, and syncs retained bytes once after
    /// restoration so `total_retained_bytes()` never observes a transient dip.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn shape_window(
        &mut self,
        text_len: u32,
        base_level: BidiLevel,
        quantize: bool,
        full_text: &str,
        win_byte_range: Range<usize>,
        analysis: &Analysis,
        default_span: &SpanInput<'_>,
        collection: &FontCollection,
        verified_faces: Option<&[VerifiedFace]>,
        require_ascii_table: bool,
    ) -> Option<&ShapedParagraphBuilder> {
        let mut builder = match self.window_builder.take() {
            Some(mut b) => {
                reset_window_builder(&mut b, text_len, base_level, quantize);
                b
            }
            None => Box::new(ShapedParagraphBuilder::new(text_len, base_level, quantize)),
        };
        let (ok, grew) = self.shape_window_into(
            full_text,
            win_byte_range,
            analysis,
            default_span,
            collection,
            verified_faces,
            require_ascii_table,
            &mut builder,
        );
        if !ok {
            reset_window_builder(&mut builder, text_len, base_level, quantize);
        }
        self.window_builder = Some(builder);
        let _ = grew;
        self.sync_retained_bytes();
        if !ok {
            return None;
        }
        self.window_builder.as_deref()
    }

    /// Shapes only `win_byte_range` of `full_text` into `builder` using true pre/post context
    /// from `full_text` and exact `whole_text = (0..full_text.len())` without touching
    /// `SegmentedAsciiScratch`.
    ///
    /// Returns `(ok, grew)` — `ok == false` (aborting to full-run shaping) if an unseen face
    /// outside `verified_faces` is selected, or if a face is contextual (`!window_safe`) and
    /// cannot be shaped strictly via `AsciiShapeTable::can_shape` without falling through to
    /// `rune-font`. The caller restores `self.window_builder` and syncs retained bytes.
    #[allow(clippy::too_many_arguments)]
    fn shape_window_into(
        &mut self,
        full_text: &str,
        win_byte_range: Range<usize>,
        analysis: &Analysis,
        default_span: &SpanInput<'_>,
        collection: &FontCollection,
        verified_faces: Option<&[VerifiedFace]>,
        require_ascii_table: bool,
        builder: &mut ShapedParagraphBuilder,
    ) -> (bool, bool) {
        if win_byte_range.is_empty() {
            return (true, false);
        }
        self.face_buckets.begin_shape();
        let identity = collection.cache_identity();
        let flattened = FlattenedSpans {
            styles: FlattenedStyles::Single([default_span.clone()]),
            runs: &[],
            char_style_indices: &[],
            has_multiple_styles: false,
        };
        let mut segments = std::mem::take(&mut self.segments_scratch);
        let mut box_splits = std::mem::take(&mut self.box_splits_scratch);
        itemize_segments_into(
            full_text,
            win_byte_range,
            analysis,
            &flattened,
            &[],
            &mut box_splits,
            &mut segments,
        );
        let policy = WindowPolicy { verified_faces, require_ascii_table };
        let mut grew = false;
        let mut ok = true;
        for seg in &segments {
            let style = &flattened.styles[seg.style_index as usize];
            if !self.shape_segment(
                full_text,
                analysis,
                &flattened,
                style,
                seg,
                collection,
                identity,
                builder,
                &mut grew,
                false,
                Some(policy),
            ) {
                ok = false;
                break;
            }
        }
        self.segments_scratch = segments;
        self.box_splits_scratch = box_splits;
        (ok, grew)
    }

    /// Returns `true` iff `self.ascii_fast_path` is enabled and the cached (or newly built)
    /// `AsciiShapeTable` for `(blob_data, face_index, synthesis, style, Latn, LTR)` certifies that
    /// BOTH `old_text` and `new_text` are 100% clean plain ASCII (with `whole_text = true`) so no
    /// contextual `GSUB`/`GPOS` lookup can fire anywhere in either paragraph.
    ///
    /// When `edit = Some((start, old_end, new_end))` is in bounds and the retained prefix and
    /// suffix match `old_text` byte-for-byte, `new_text` is scanned and checked only across the
    /// [`MAX_CONTEXT_PAD`]-padded edit window (still with `whole_text = true`) because `old_text`
    /// is checked in full and `can_shape` predicates are strictly positive, contiguous, and
    /// anchor-free. Any bounds or prefix/suffix mismatch falls back to checking all of `new_text`.
    /// When `old_certified` matches the cached immutable table's non-recycled identity and the edit
    /// was narrowed (bounds and retained prefix/suffix verified), skips rescanning `old_text`
    /// (cross-checked in `debug_assertions`). Returns `AsciiCert::Certified(table.id())` only on
    /// narrowed checks; any full-length fallback returns `AsciiCert::Certified(None)`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn ascii_table_certifies_texts(
        &mut self,
        blob_id: u64,
        blob_data: &[u8],
        face_index: u32,
        synthesis: &Synthesis,
        style: &SpanInput<'_>,
        old_text: &str,
        new_text: &str,
        edit: Option<(usize, usize, usize)>,
        old_certified: Option<NonZeroU64>,
    ) -> AsciiCert {
        if crate::fonts::WEB_PLATFORM_TEXT || !self.ascii_fast_path {
            return AsciiCert::Rejected;
        }
        let old_bytes = old_text.as_bytes();
        let (new_check, narrowed) = new_check_slice(old_bytes, new_text.as_bytes(), edit);
        let Some(new_mask) = scan_plain_ascii(new_check) else {
            return AsciiCert::Rejected;
        };
        build_shaper_features(style, true, blob_data, face_index, &mut self.features_scratch);
        let script = Script::from_bytes(*b"Latn");
        let synth = synthesis.variation_settings();
        let font_ref = (!synth.is_empty() || !style.variations.is_empty())
            .then(|| FontRef::from_index(blob_data, face_index).ok())
            .flatten();
        let norm_coords = NormalizedCoords::resolve(font_ref.as_ref(), synth, style.variations);
        let inst_key = InstanceKeyRef { blob_id, index: face_index, coords: norm_coords.as_slice() };
        let plan_key = PlanKeyRef {
            instance: inst_key,
            dir: 0,
            script: script.to_bytes(),
            lang: style.locale.as_ref().map(Language::as_str),
            features: &self.features_scratch,
        };
        if let Some(state) = self.ascii_cache.get_mut(plan_key) {
            return match state {
                AsciiTableState::Ready(table, _) => {
                    let table_id = table.id();
                    if narrowed && old_certified.is_some() && table_id == old_certified {
                        debug_assert!(
                            scan_plain_ascii(old_bytes)
                                .is_some_and(|m| table.can_shape(old_bytes, m, true, true)),
                            "cached ASCII certification stamp disagreed with full old_text check",
                        );
                    } else {
                        #[cfg(test)]
                        record_old_certify_scan_bytes(old_bytes.len());
                        let Some(old_mask) = scan_plain_ascii(old_bytes) else {
                            return AsciiCert::Rejected;
                        };
                        if !table.can_shape(old_bytes, old_mask, true, true) {
                            return AsciiCert::Rejected;
                        }
                    }
                    if !table.can_shape(new_check, new_mask, true, true) {
                        return AsciiCert::Rejected;
                    }
                    AsciiCert::Certified(if narrowed { table_id } else { None })
                }
                AsciiTableState::Ineligible | AsciiTableState::Cold(_) => AsciiCert::Rejected,
            };
        }
        #[cfg(test)]
        record_old_certify_scan_bytes(old_bytes.len());
        let Some(old_mask) = scan_plain_ascii(old_bytes) else {
            return AsciiCert::Rejected;
        };
        let Some(font_ref) = font_ref.or_else(|| FontRef::from_index(blob_data, face_index).ok())
        else {
            return AsciiCert::Rejected;
        };
        let hb_script = script_to_opentype(script);
        let hb_lang = style.locale.and_then(|l| l.as_str().parse::<FontLanguage>().ok());
        let (shaper_data, _) = self.data_cache.get_or_insert_with(
            DataKey { blob_id, index: face_index },
            || ShaperData::new(&font_ref),
        );
        let (instance, _) = self.instance_cache.get_or_insert_with(inst_key, || {
            ShaperInstance::from_coords(&font_ref, inst_key.coords)
        });
        let harf_shaper = shaper_data.shaper(&font_ref).instance(Some(instance)).build();
        let Ok((plan, _)) = self.plan_cache.try_get_or_insert_with(super::run::ShapePlanKeyRef::from_plan(plan_key, instance), || {
            ShapePlan::for_shaper(
                &harf_shaper,
                Direction::LeftToRight,
                Some(hb_script),
                hb_lang.as_ref(),
                &self.features_scratch,
            )
        }) else {
            self.sync_retained_bytes();
            return AsciiCert::Rejected;
        };
        let buffer = self.buffer.take().unwrap_or_default();
        let (built, returned) = super::super::ascii_table::AsciiShapeTable::build_deferred(
            blob_data,
            face_index,
            &harf_shaper,
            plan,
            hb_lang.as_ref(),
            &self.features_scratch,
            false,
            Some((inst_key.blob_id, &mut self.face_audit_cache)),
            buffer,
        );
        self.buffer = Some(returned);
        let certified = match built.as_ref() {
            Some((t, _))
                if t.can_shape(old_bytes, old_mask, true, true)
                    && t.can_shape(new_check, new_mask, true, true) =>
            {
                AsciiCert::Certified(if narrowed { t.id() } else { None })
            }
            _ => AsciiCert::Rejected,
        };
        if self.ascii_cache.insert(
            plan_key,
            built.map_or(AsciiTableState::Ineligible, |(t, seed)| {
                AsciiTableState::Ready(std::sync::Arc::from(t), seed)
            }),
        ) {
            self.ascii_hot.clear();
        }
        self.sync_retained_bytes();
        certified
    }
}

fn new_check_slice<'a>(
    old: &[u8],
    new: &'a [u8],
    edit: Option<(usize, usize, usize)>,
) -> (&'a [u8], bool) {
    let Some((start, old_end, new_end)) = edit else {
        return (new, false);
    };
    if start <= old_end
        && old_end <= old.len()
        && start <= new_end
        && new_end <= new.len()
        && old.len() - old_end == new.len() - new_end
        && old[..start] == new[..start]
        && old[old_end..] == new[new_end..]
    {
        (
            &new[start.saturating_sub(MAX_CONTEXT_PAD)..new_end.saturating_add(MAX_CONTEXT_PAD).min(new.len())],
            true,
        )
    } else {
        (new, false)
    }
}

#[cfg_attr(test, derive(Debug, PartialEq, Eq))]
pub(super) struct ItemizedSegment {
    pub(super) byte_range: Range<usize>,
    pub(super) char_range: Range<usize>,
    pub(super) style_index: u32,
    pub(super) script: Script,
    pub(super) bidi_level: BidiLevel,
    pub(super) single_style: bool,
    pub(super) uniform_font_query: bool,
    pub(super) all_ascii_or_ext_punct: bool,
}

#[inline(always)]
const fn is_audited_ascii(b: u8) -> bool { matches!(b, 0x20..=0x7E | b'\r' | b'\n') }

#[inline(always)]
fn grapheme_script(infos: &[CharInfo], levels: &[BidiLevel], para_lvl: BidiLevel, ci: usize, lvl: BidiLevel) -> UnicodeScript {
    let sc = infos[ci].script;
    if !is_neutral_script(sc) { return sc; }
    let mut k = ci + 1;
    while k < infos.len() && !infos[k].is_grapheme_start() && levels.get(k).copied().unwrap_or(para_lvl) == lvl {
        let ks = infos[k].script;
        if !is_neutral_script(ks) { return ks; }
        k += 1;
    }
    sc
}

#[inline(always)]
fn resolved_iso_script(resolved_script: UnicodeScript, cjk_common_seen: bool) -> Script {
    if is_neutral_script(resolved_script) {
        if cjk_common_seen { Script::from_bytes(*b"Hani") } else { Script::from_bytes(*b"Latn") }
    } else {
        script_to_iso15924(resolved_script)
    }
}

pub(super) fn itemize_segments_into(
    text: &str,
    byte_range: Range<usize>,
    analysis: &Analysis,
    flattened: &FlattenedSpans<'_, '_>,
    inline_boxes: &[InlineBox],
    box_splits: &mut Vec<usize>,
    out: &mut Vec<ItemizedSegment>,
) {
    out.clear();
    box_splits.clear();
    let infos = analysis.char_info();
    let char_count = infos.len();
    if char_count == 0 {
        return;
    }
    for b in inline_boxes {
        if !b.is_transparent_overlay() {
            let clamped = b.index.clamp(byte_range.start, byte_range.end);
            if clamped > byte_range.start && clamped < byte_range.end {
                box_splits.push(clamped);
            }
        }
    }
    if !box_splits.is_empty() {
        rune_core::sort::sort_usize(box_splits);
        box_splits.dedup();
        snap_sorted_offsets(
            &text[byte_range.clone()],
            byte_range.start,
            infos,
            box_splits.iter_mut(),
            |slot| **slot,
            |slot, snapped| {
                *slot = snapped;
                true
            },
        );
        box_splits.retain(|&b| b > byte_range.start && b < byte_range.end);
        box_splits.dedup();
    }
    let levels = analysis.bidi_levels();
    if analysis.is_plain_ascii_or_ui_punct
        && levels.is_empty()
        && analysis.paragraph_level().is_ltr()
        && !flattened.has_multiple_styles
        && box_splits.is_empty()
    {
        let style_index = flattened.runs.first().map_or(0, |r| r.style_index);
        out.push(ItemizedSegment {
            byte_range,
            char_range: 0..char_count,
            style_index,
            script: Script::from_bytes(*b"Latn"),
            bidi_level: BidiLevel::new(0),
            single_style: true,
            uniform_font_query: true,
            all_ascii_or_ext_punct: true,
        });
        return;
    }
    if byte_range.start == 0
        && byte_range.end == text.len()
        && box_splits.is_empty()
        && !flattened.runs.is_empty()
        && (levels.is_empty() || levels.len() >= char_count)
    {
        itemize_segments_by_runs(text, analysis, flattened, out);
        return;
    }
    itemize_segments_scalar(text, byte_range, analysis, flattened, box_splits, out);
}

fn itemize_segments_by_runs(
    text: &str,
    analysis: &Analysis,
    flattened: &FlattenedSpans<'_, '_>,
    out: &mut Vec<ItemizedSegment>,
) {
    let infos = analysis.char_info();
    let levels = analysis.bidi_levels();
    let para_lvl = analysis.paragraph_level();
    let bytes = text.as_bytes();
    let has_levels = !levels.is_empty();
    let need_audit = !analysis.is_plain_ascii && !analysis.is_plain_ascii_or_ui_punct;
    let (mut has_seg, mut seg_start_c, mut seg_start_b) = (false, 0_usize, 0_usize);
    let (mut start_si, mut start_lvl) = (0_u32, para_lvl);
    let (mut resolved_script, mut cjk_common_seen) = (UnicodeScript::Common, false);
    let (mut single_style, mut uniform_font, mut all_ascii_punct) = (true, true, true);
    macro_rules! flush {
        (@push $eb:expr, $ec:expr) => {
            out.push(ItemizedSegment {
                byte_range: seg_start_b..$eb, char_range: seg_start_c..$ec,
                style_index: start_si, bidi_level: start_lvl,
                script: resolved_iso_script(resolved_script, cjk_common_seen),
                single_style, uniform_font_query: uniform_font, all_ascii_or_ext_punct: all_ascii_punct,
            })
        };
        ($eb:expr, $ec:expr) => {{ flush!(@push $eb, $ec); has_seg = false; }};
    }
    macro_rules! absorb_ascii {
        ($slice:expr) => {{
            let (sl, need_alpha) = ($slice, is_neutral_script(resolved_script));
            if need_audit && all_ascii_punct {
                if let Some(mask) = scan_plain_ascii(sl) {
                    if need_alpha && (mask & super::fast_ltr::ASCII_ALPHA_MASK) != 0 { resolved_script = UnicodeScript::Latin; }
                } else {
                    all_ascii_punct = false;
                    if need_alpha && sl.iter().any(u8::is_ascii_alphabetic) { resolved_script = UnicodeScript::Latin; }
                }
            } else if need_alpha && sl.iter().any(u8::is_ascii_alphabetic) {
                resolved_script = UnicodeScript::Latin;
            }
        }};
    }

    for run in flattened.runs {
        let (run_c_end, run_b_end) = (run.char_range.end, run.byte_range.end);
        let (mut ci, mut bi) = (run.char_range.start, run.byte_range.start);
        if ci >= run_c_end { continue; }
        let run_si = run.style_index;
        let is_ascii = run_b_end - bi == run_c_end - ci;
        let (mut same_style, mut same_font, mut check_style) = if !has_seg || run_si == start_si {
            (true, true, false)
        } else {
            let (rs, ss) = (&flattened.styles[run_si as usize], &flattened.styles[start_si as usize]);
            (false, rs.same_font_query_as(ss), !rs.same_shaping_as(ss))
        };

        while ci < run_c_end {
            let lvl = if has_levels { levels[ci] } else { para_lvl };
            if !has_seg {
                let (b, raw_sc) = (bytes[bi], infos[ci].script);
                let (ch_len, cjk, ok_ap) = if b < 0x80 {
                    (1, false, !need_audit || is_audited_ascii(b))
                } else if let Some((_, plen)) = decode_punct_at(bytes, bi) {
                    debug_assert!(is_neutral_script(raw_sc));
                    (plen, false, true)
                } else {
                    let ch = text[bi..].chars().next().expect("valid UTF-8 char");
                    (ch.len_utf8(), is_cjk_common_char(ch, raw_sc), false)
                };
                let sc = if cjk { raw_sc } else { grapheme_script(infos, levels, para_lvl, ci, lvl) };
                has_seg = true;
                (seg_start_c, seg_start_b, start_si, start_lvl) = (ci, bi, run_si, lvl);
                (resolved_script, cjk_common_seen) = (sc, cjk);
                (same_style, same_font, check_style) = (true, true, false);
                (single_style, uniform_font, all_ascii_punct) = (true, true, ok_ap);
                (ci, bi) = (ci + 1, bi + ch_len);
                continue;
            }
            let can_latin = !cjk_common_seen
                && (is_neutral_script(resolved_script) || resolved_script == UnicodeScript::Latin);
            if is_ascii && !check_style && can_latin && infos[ci].is_grapheme_start() {
                let mut seg_end_c = if !has_levels { run_c_end } else {
                    match super::fast_ltr::find_level_change(&levels[ci..run_c_end], start_lvl) {
                        Some(0) => { flush!(bi, ci); continue; }
                        Some(rel) => ci + rel,
                        None => run_c_end,
                    }
                };
                if seg_end_c < infos.len() && !infos[seg_end_c].is_grapheme_start() { seg_end_c -= 1; }
                if seg_end_c > ci {
                    (single_style, uniform_font) = (single_style & same_style, uniform_font & same_font);
                    absorb_ascii!(&bytes[bi..bi + (seg_end_c - ci)]);
                    (bi, ci) = (bi + (seg_end_c - ci), seg_end_c);
                    continue;
                }
            }
            if lvl != start_lvl { flush!(bi, ci); continue; }
            let b = bytes[bi];
            if !infos[ci].is_grapheme_start() {
                (single_style, uniform_font) = (single_style & same_style, uniform_font & same_font);
                if b < 0x80 { all_ascii_punct &= !need_audit || is_audited_ascii(b); bi += 1; } else {
                    all_ascii_punct = false;
                    bi += text[bi..].chars().next().expect("valid UTF-8 char").len_utf8();
                }
                ci += 1;
                continue;
            }
            if check_style { flush!(bi, ci); continue; }
            let has_cont = ci + 1 < infos.len() && !infos[ci + 1].is_grapheme_start();
            if b < 0x80 && !has_cont {
                if can_latin {
                    let max_c = if !has_levels { run_c_end } else {
                        super::fast_ltr::find_level_change(&levels[ci..run_c_end], start_lvl).map_or(run_c_end, |r| ci + r)
                    };
                    let max_k = (max_c - ci).min(run_b_end - bi);
                    let mut k = 1;
                    while k < max_k && bytes[bi + k] < 0x80 { k += 1; }
                    if ci + k < infos.len() && !infos[ci + k].is_grapheme_start() { k -= 1; }
                    (single_style, uniform_font) = (single_style & same_style, uniform_font & same_font);
                    absorb_ascii!(&bytes[bi..bi + k]);
                    (ci, bi) = (ci + k, bi + k);
                    continue;
                }
                if b.is_ascii_alphabetic() { flush!(bi, ci); continue; }
                (single_style, uniform_font) = (single_style & same_style, uniform_font & same_font);
                all_ascii_punct &= !need_audit || is_audited_ascii(b);
                (ci, bi) = (ci + 1, bi + 1);
            } else if let Some((_, plen)) = (!has_cont).then(|| decode_punct_at(bytes, bi)).flatten() {
                debug_assert!(is_neutral_script(infos[ci].script));
                (single_style, uniform_font) = (single_style & same_style, uniform_font & same_font);
                (ci, bi) = (ci + 1, bi + plen);
            } else {
                let (ch, raw_sc) = (text[bi..].chars().next().expect("valid UTF-8 char"), infos[ci].script);
                let cjk = is_cjk_common_char(ch, raw_sc);
                let sc = if cjk { raw_sc } else { grapheme_script(infos, levels, para_lvl, ci, start_lvl) };
                let must_split = if cjk {
                    if !is_neutral_script(resolved_script) && !is_cjk_script(resolved_script) { true } else { cjk_common_seen = true; false }
                } else if !is_neutral_script(sc) {
                    if cjk_common_seen && !is_cjk_script(sc) { true }
                    else if is_neutral_script(resolved_script) { resolved_script = sc; false }
                    else { sc != resolved_script }
                } else { false };
                if must_split { flush!(bi, ci); continue; }
                (single_style, uniform_font, all_ascii_punct) = (single_style & same_style, uniform_font & same_font, all_ascii_punct && b < 0x80 && (!need_audit || is_audited_ascii(b)));
                (ci, bi) = (ci + 1, bi + ch.len_utf8());
            }
        }
    }
    if has_seg { flush!(@push text.len(), infos.len()); }
}

fn itemize_segments_scalar(
    text: &str,
    byte_range: Range<usize>,
    analysis: &Analysis,
    flattened: &FlattenedSpans<'_, '_>,
    box_splits: &[usize],
    out: &mut Vec<ItemizedSegment>,
) {
    let (infos, levels, para_lvl) = (analysis.char_info(), analysis.bidi_levels(), analysis.paragraph_level());
    let char_count = infos.len();
    let slice = &text[byte_range.clone()];
    let mut box_idx = 0_usize;
    let mut chars = slice.char_indices().enumerate().peekable();
    let (mut seg_start_c, mut seg_start_b) = (0_usize, byte_range.start);
    while seg_start_c < char_count {
        let start_si = flattened.char_style_index(seg_start_c);
        let start_style = &flattened.styles[start_si as usize];
        let start_lvl = analysis.level_at(seg_start_c);
        let raw_sc = infos[seg_start_c].script;
        let mut cjk_common_seen = chars.next().is_some_and(|(_, (_, ch))| is_cjk_common_char(ch, raw_sc));
        let mut resolved_script = if cjk_common_seen { raw_sc } else { grapheme_script(infos, levels, para_lvl, seg_start_c, start_lvl) };
        while box_idx < box_splits.len() && box_splits[box_idx] <= seg_start_b {
            box_idx += 1;
        }
        let (end_c, end_b) = loop {
            let Some(&(ci, (rel_bi, ch))) = chars.peek() else { break (char_count, byte_range.end) };
            let bi = byte_range.start + rel_bi;
            if analysis.level_at(ci) != start_lvl {
                break (ci, bi);
            }
            if !infos[ci].is_grapheme_start() {
                chars.next();
                continue;
            }
            if box_idx < box_splits.len() && box_splits[box_idx] == bi {
                break (ci, bi);
            }
            let si = flattened.char_style_index(ci);
            if si != start_si && !flattened.styles[si as usize].same_shaping_as(start_style) {
                break (ci, bi);
            }
            let (raw_sc, cjk) = (infos[ci].script, is_cjk_common_char(ch, infos[ci].script));
            let sc = if cjk { raw_sc } else { grapheme_script(infos, levels, para_lvl, ci, start_lvl) };
            if cjk {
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
        out.push(ItemizedSegment {
            byte_range: seg_start_b..end_b,
            char_range: seg_start_c..end_c,
            style_index: start_si,
            script: resolved_iso_script(resolved_script, cjk_common_seen),
            bidi_level: start_lvl,
            single_style: false,
            uniform_font_query: false,
            all_ascii_or_ext_punct: false,
        });
        seg_start_c = end_c;
        seg_start_b = end_b;
    }
}

#[cfg(test)]
mod tests {
    use rune_core::tok::TextStyle;

    use super::{
        AsciiCert, MAX_CONTEXT_PAD, Shaper, new_check_slice, take_old_certify_scan_bytes,
    };
    use crate::engine::{FamilyStack, SpanInput};
    use crate::fonts::locale::Synthesis;
    use crate::layout::shape::incremental::take_incremental_hits;
    use crate::paragraphs::ParagraphLayout;
    use crate::paragraphs::keying::hints::fx_hash_bytes;
    use crate::{FontConfig, TextSystem};

    const INTER: &[u8] = include_bytes!("../../../../rune-text-fonts/assets/Inter-Regular.ttf");

    fn note_hint(text: &str, model: u64, rev: u64) {
        ParagraphLayout::note_edit_hint(
            text.as_ptr().addr(),
            text.len(),
            model,
            rev,
            fx_hash_bytes(text.as_bytes()),
            None,
        );
    }

    #[test]
    fn new_check_slice_narrows_valid_edits_and_falls_back_on_mismatch() {
        let old = [b'a'; 80];
        let mut new = Vec::with_capacity(81);
        new.extend_from_slice(&old[..40]);
        new.push(b'Z');
        new.extend_from_slice(&old[40..]);

        let (narrowed, ok) = new_check_slice(&old, &new, Some((40, 40, 41)));
        assert!(ok);
        assert_eq!(narrowed.as_ptr(), new[40 - MAX_CONTEXT_PAD..].as_ptr());
        assert_eq!(narrowed.len(), 1 + 2 * MAX_CONTEXT_PAD);

        // None falls back to full slice.
        let (full, ok) = new_check_slice(&old, &new, None);
        assert!(!ok);
        assert_eq!(full.as_ptr(), new.as_ptr());
        assert_eq!(full.len(), new.len());

        // Clamping at start and end.
        let mut near_start = vec![b'b'; 40];
        near_start.insert(3, b'Q');
        let (ns, ok) = new_check_slice(&[b'b'; 40], &near_start, Some((3, 3, 4)));
        assert!(ok);
        assert_eq!(ns.as_ptr(), near_start.as_ptr());
        assert_eq!(ns.len(), 4 + MAX_CONTEXT_PAD);

        let mut near_end = vec![b'c'; 40];
        near_end.insert(38, b'R');
        let (ne, ok) = new_check_slice(&[b'c'; 40], &near_end, Some((38, 38, 39)));
        assert!(ok);
        assert_eq!(ne.as_ptr(), near_end[38 - MAX_CONTEXT_PAD..].as_ptr());
        assert_eq!(ne.len(), near_end.len() - (38 - MAX_CONTEXT_PAD));

        // Pure deletion.
        let mut deleted = old.to_vec();
        deleted.drain(40..42);
        let (del, ok) = new_check_slice(&old, &deleted, Some((40, 42, 40)));
        assert!(ok);
        assert_eq!(del.as_ptr(), deleted[40 - MAX_CONTEXT_PAD..].as_ptr());
        assert_eq!(del.len(), 2 * MAX_CONTEXT_PAD);

        // Invalid / out-of-range bounds fall back to full slice.
        for bad in [(45, 40, 46), (40, 99, 41), (45, 45, 44), (40, 40, 99), (40, 41, 41)] {
            let (got, ok) = new_check_slice(&old, &new, Some(bad));
            assert!(!ok, "bad edit {bad:?} must not report narrowed");
            assert_eq!(got.len(), new.len(), "bad edit {bad:?} must fall back");
        }

        // Hidden changes outside claimed edit span fall back to full slice.
        let mut bad_prefix = new.clone();
        bad_prefix[2] = b'!';
        let (got, ok) = new_check_slice(&old, &bad_prefix, Some((40, 40, 41)));
        assert!(!ok && got.len() == bad_prefix.len());

        let mut bad_suffix = new.clone();
        bad_suffix[79] = b'!';
        let (got, ok) = new_check_slice(&old, &bad_suffix, Some((40, 40, 41)));
        assert!(!ok && got.len() == bad_suffix.len());
    }

    #[test]
    fn ascii_table_certifies_texts_matches_full_check_for_inter_cold_and_warm() {
        let style = SpanInput::plain(FamilyStack::from_slice(&[]), 14.0);
        let synth = Synthesis::default();
        let pad = "amber lantern orchard quiet harbor ".repeat(2);
        let mut warm = Shaper::new();

        let check = |shaper: &mut Shaper,
                     old: &str,
                     new: &str,
                     edit: Option<(usize, usize, usize)>,
                     cert: Option<std::num::NonZeroU64>| {
            shaper.ascii_table_certifies_texts(1, INTER, 0, &synth, &style, old, new, edit, cert)
        };
        let is_ok = |c: AsciiCert| matches!(c, AsciiCert::Certified(_));

        // Clean plain-ASCII edit passes on both cold (build) and warm (cached) paths.
        let clean_old = format!("{pad}hello{pad}");
        let clean_new = format!("{pad}hallo{pad}");
        let e_pos = pad.len() + 1;
        assert!(is_ok(check(&mut Shaper::new(), &clean_old, &clean_new, Some((e_pos, e_pos + 1, e_pos + 1)), None)));
        let _ = take_old_certify_scan_bytes();
        let AsciiCert::Certified(Some(id)) = check(&mut warm, &clean_old, &clean_new, Some((e_pos, e_pos + 1, e_pos + 1)), None) else {
            panic!("expected narrowed warm certification to return table id");
        };
        assert_eq!(take_old_certify_scan_bytes(), clean_old.len());

        // Passing the matching id on the next narrowed edit skips `old_text` scanning.
        let clean_next = format!("{pad}hillo{pad}");
        assert_eq!(
            check(&mut warm, &clean_new, &clean_next, Some((e_pos, e_pos + 1, e_pos + 1)), Some(id)),
            AsciiCert::Certified(Some(id)),
        );
        assert_eq!(take_old_certify_scan_bytes(), 0);

        // Full-length fallback (None edit / invalid bounds / hidden mismatch) returns Certified(None).
        assert_eq!(check(&mut warm, &clean_old, &clean_new, None, Some(id)), AsciiCert::Certified(None));
        assert_eq!(take_old_certify_scan_bytes(), clean_old.len());
        assert_eq!(check(&mut warm, &clean_old, &clean_new, Some((999, 999, 1000)), Some(id)), AsciiCert::Certified(None));
        assert_eq!(take_old_certify_scan_bytes(), clean_old.len());

        // Real Inter contextual arrow `-->` formed by deleting `'x'` from `"--x>"` is rejected.
        let pre_arrow = format!("{pad}a --x> b{pad}");
        let post_arrow = format!("{pad}a --> b{pad}");
        let x_pos = pad.len() + 4;
        assert!(is_ok(check(&mut warm, &pre_arrow, &pre_arrow, Some((x_pos, x_pos, x_pos)), None)));
        assert!(!is_ok(check(&mut Shaper::new(), &pre_arrow, &post_arrow, Some((x_pos, x_pos + 1, x_pos)), None)));
        assert!(!is_ok(check(&mut warm, &pre_arrow, &post_arrow, Some((x_pos, x_pos + 1, x_pos)), Some(id))));

        // Non-ASCII insertion inside the edit window is rejected.
        let non_ascii = format!("{pad}h\u{00E9}llo{pad}");
        assert!(!is_ok(check(&mut warm, &clean_old, &non_ascii, Some((e_pos, e_pos + 1, e_pos + 2)), Some(id))));

        // Out-of-range bounds still reject a dirty `new_text` via full fallback.
        assert!(!is_ok(check(&mut warm, "hello", &post_arrow, Some((999, 999, 1001)), Some(id))));

        // Hidden change far outside the claimed edit span falls back and rejects even with stamp.
        let hidden_old = format!("a --x> b {pad}hello");
        let hidden_new = format!("a -->  b {pad}hallo");
        let he = hidden_old.len() - 4;
        assert_eq!(hidden_old.len(), hidden_new.len());
        let _ = take_old_certify_scan_bytes();
        assert!(!is_ok(check(&mut warm, &hidden_old, &hidden_new, Some((he, he + 1, he + 1)), Some(id))));
        assert_eq!(take_old_certify_scan_bytes(), hidden_old.len());

        // Unchanged failing `old_text` is still rejected even when `new_text` edits a clean tail.
        let dirty_old = format!("a --> b {pad}hello");
        let dirty_new = format!("a --> b {pad}hallo");
        let de = dirty_old.len() - 4;
        assert!(!is_ok(check(&mut warm, &dirty_old, &dirty_new, Some((de, de + 1, de + 1)), None)));
    }

    #[test]
    fn incremental_slot_seeds_and_invalidates_ascii_certification_stamp() {
        let mut ts = TextSystem::with_config(
            FontConfig::new()
                .fonts(&[INTER])
                .bundled_fonts(false)
                .families("Inter", "Inter")
                .system_fonts(false),
        );
        let style = TextStyle::new(14.0, 400.0);
        let base = "amber lantern orchard quiet harbor ".repeat(16); // 560 bytes >= MIN_INCR_TEXT_BYTES
        let m1 = 0x5EED_9454_0001;

        // Opening cold direct-ASCII layout seeds the slot so edit 1 skips scanning `old_text`.
        note_hint(&base, m1, 1);
        let _l0 = ts.layout_rich(&base, &[], style, 1.0, Some(300.0));
        let _ = take_old_certify_scan_bytes();
        let _ = take_incremental_hits();

        let e1 = format!("{base}a");
        note_hint(&e1, m1, 2);
        let _l1 = ts.layout_rich(&e1, &[], style, 1.0, Some(300.0));
        assert!(take_incremental_hits().0 >= 1, "edit 1 must hit incremental");
        assert_eq!(take_old_certify_scan_bytes(), 0, "seeded opening edit must skip old_text scan");

        // Consecutive certified edit also skips scanning `old_text`.
        let e2 = format!("{e1}b");
        note_hint(&e2, m1, 3);
        let _l2 = ts.layout_rich(&e2, &[], style, 1.0, Some(300.0));
        assert!(take_incremental_hits().0 >= 1, "edit 2 must hit incremental");
        assert_eq!(take_old_certify_scan_bytes(), 0, "consecutive edit must skip old_text scan");

        // Clearing shaper caches forces a full `old_text` re-scan and re-stamps with the new id.
        ts.engine_scratch.shaper.clear_caches();
        let e3 = format!("{e2}c");
        note_hint(&e3, m1, 4);
        let _l3 = ts.layout_rich(&e3, &[], style, 1.0, Some(300.0));
        assert!(take_incremental_hits().0 >= 1, "edit 3 must hit incremental after cache clear");
        assert_eq!(take_old_certify_scan_bytes(), e2.len(), "cache clear must force full old_text scan");

        let e4 = format!("{e3}d");
        note_hint(&e4, m1, 5);
        let _l4 = ts.layout_rich(&e4, &[], style, 1.0, Some(300.0));
        assert!(take_incremental_hits().0 >= 1);
        assert_eq!(take_old_certify_scan_bytes(), 0, "edit after rebuild must skip old_text scan");

        // Size change misses incremental slot reuse.
        let big = TextStyle::new(16.0, 400.0);
        let e5 = format!("{e4}e");
        note_hint(&e5, m1, 6);
        let _l5 = ts.layout_rich(&e5, &[], big, 1.0, Some(300.0));
        assert_eq!(take_incremental_hits().0, 0, "size change must miss incremental slot");

        // Segmented/ordinary shaping (`-->`) must NOT seed; inserting `-->` rejects and removing
        // it rechecks the full `old_text`.
        let m2 = 0x5EED_9454_0002;
        let dirty0 = format!("{base}a --> b");
        note_hint(&dirty0, m2, 1);
        let _a0 = ts.layout_rich(&dirty0, &[], style, 1.0, Some(300.0));
        assert!(ts.engine_scratch.shaper.take_last_certified_ascii_table().is_none());
        let _ = take_old_certify_scan_bytes();
        let _ = take_incremental_hits();

        let clean1 = format!("{base}a --x> b");
        note_hint(&clean1, m2, 2);
        let _a1 = ts.layout_rich(&clean1, &[], style, 1.0, Some(300.0));
        assert_eq!(take_incremental_hits().0, 0, "removing --> must reject incremental on dirty old");
        assert_eq!(take_old_certify_scan_bytes(), dirty0.len(), "unseeded dirty old must be scanned");

        let clean2 = format!("{clean1}!");
        note_hint(&clean2, m2, 3);
        let _a2 = ts.layout_rich(&clean2, &[], style, 1.0, Some(300.0));
        assert!(take_incremental_hits().0 >= 1);
        assert_eq!(take_old_certify_scan_bytes(), 0, "re-seeded clean text must skip old_text scan");

        let dirty2 = format!("{clean2} -->");
        note_hint(&dirty2, m2, 4);
        let _a3 = ts.layout_rich(&dirty2, &[], style, 1.0, Some(300.0));
        assert_eq!(take_incremental_hits().0, 0, "inserting --> must reject incremental");
        let _ = take_old_certify_scan_bytes();

        let clean3 = format!("{clean2} --x");
        note_hint(&clean3, m2, 5);
        let _a4 = ts.layout_rich(&clean3, &[], style, 1.0, Some(300.0));
        assert_eq!(take_incremental_hits().0, 0);
        assert_eq!(take_old_certify_scan_bytes(), dirty2.len(), "post-reject edit must recheck old_text");

        // Inserting `->` rejects certification; removing `->` rechecks full `old_text` and re-certifies.
        let clean4 = format!("{clean3} z");
        note_hint(&clean4, m2, 6);
        let _a5 = ts.layout_rich(&clean4, &[], style, 1.0, Some(300.0));
        assert!(take_incremental_hits().0 >= 1);
        assert_eq!(take_old_certify_scan_bytes(), 0);

        let dirty_arrow = format!("{clean4} ->");
        note_hint(&dirty_arrow, m2, 7);
        let _a6 = ts.layout_rich(&dirty_arrow, &[], style, 1.0, Some(300.0));
        assert_eq!(take_incremental_hits().0, 0, "inserting -> must reject incremental");
        let _ = take_old_certify_scan_bytes();

        let clean5 = format!("{clean4} ");
        note_hint(&clean5, m2, 8);
        let _a7 = ts.layout_rich(&clean5, &[], style, 1.0, Some(300.0));
        assert_eq!(take_incremental_hits().0, 0, "removing -> must reject incremental on dirty old");
        assert_eq!(take_old_certify_scan_bytes(), dirty_arrow.len(), "removing -> must recheck full old_text");

        let clean6 = format!("{clean5}ok");
        note_hint(&clean6, m2, 9);
        let _a8 = ts.layout_rich(&clean6, &[], style, 1.0, Some(300.0));
        assert!(take_incremental_hits().0 >= 1, "edit after removing -> must hit incremental again");
        assert_eq!(take_old_certify_scan_bytes(), 0, "re-certified text after removing -> must skip old_text scan");
    }

    #[test]
    fn itemize_segments_by_runs_matches_scalar_reference() {
        use super::{ItemizedSegment, itemize_segments_into, itemize_segments_scalar};
        use crate::engine::spans::{FlattenedSpans, FlattenedStyles, SpanScratch, flatten_spans};
        use crate::engine::{Analysis, AnalysisMode, Analyzer, BaseDirection, LineBreakConfig};
        use crate::fonts::locale::{FontStyle, FontWeight};

        let base = SpanInput::plain(FamilyStack::from_slice(&[]), 14.0);
        let mut bold = base.clone();
        bold.weight = FontWeight::new(600.0);
        let mut italic = base.clone();
        italic.font_style = FontStyle::Italic;
        let mut big = base.clone();
        big.font_size = 20.0;
        let ov = |tpl: &SpanInput<'static>, r: std::ops::Range<usize>| {
            let mut s = tpl.clone();
            s.range = r;
            s
        };

        let cases: &[(&str, BaseDirection, Vec<SpanInput<'static>>)] = &[
            ("Hello Привет Γειά שלום مرحبا 日本語 123", BaseDirection::Ltr, vec![]),
            ("Hello Привет Γειά שלום مرحبا 日本語 123", BaseDirection::Rtl, vec![]),
            ("Hello Привет Γειά שלום مرحبا 日本語 123", BaseDirection::Auto, vec![]),
            ("abc\r\ndef", BaseDirection::Ltr, vec![ov(&big, 4..8)]),
            ("abc\r\ndef", BaseDirection::Ltr, vec![ov(&big, 3..8), ov(&bold, 5..7)]),
            ("e\u{0301}\u{0302}a", BaseDirection::Ltr, vec![ov(&big, 1..6)]),
            ("e\u{0301}a", BaseDirection::Ltr, vec![ov(&big, 1..3), ov(&bold, 3..4)]),
            ("a、123b", BaseDirection::Ltr, vec![]),
            ("、123a", BaseDirection::Ltr, vec![ov(&bold, 3..7)]),
            ("あ、123a", BaseDirection::Ltr, vec![]),
            ("\u{0600}abc", BaseDirection::Ltr, vec![ov(&big, 2..5)]),
            ("\u{2066}1.0\u{2069} \u{2066}\u{202f}\u{202f}\u{2066}code\u{2069}\u{202f}\u{202f}\u{2069} tail", BaseDirection::Ltr, vec![ov(&big, 10..20), ov(&italic, 20..30)]),
            ("plain bold italic big", BaseDirection::Ltr, vec![ov(&bold, 6..10), ov(&italic, 11..17), ov(&big, 18..21)]),
            ("   123   ", BaseDirection::Rtl, vec![ov(&big, 3..6)]),
            ("\u{06DD}\u{0661}", BaseDirection::Rtl, vec![]),
            ("\u{06DD}\u{0661}", BaseDirection::Ltr, vec![]),
            ("\u{06DD}\u{0661}", BaseDirection::Rtl, vec![ov(&big, 2..4)]),
            ("\u{06DD}\u{0661}", BaseDirection::Ltr, vec![ov(&bold, 2..4)]),
            ("\u{06DD}\u{0661}\u{0660}", BaseDirection::Rtl, vec![]),
            ("\u{06DD}\u{0661}\u{0660}", BaseDirection::Ltr, vec![]),
            ("\u{0605}\u{0661}", BaseDirection::Rtl, vec![]),
            ("\u{0605}\u{0661}", BaseDirection::Ltr, vec![]),
            ("\u{08E2}\u{0661}", BaseDirection::Rtl, vec![]),
            ("\u{08E2}\u{0661}", BaseDirection::Ltr, vec![]),
            ("\u{0628} \u{06DD}\u{0661} \u{0628}", BaseDirection::Rtl, vec![]),
            ("\u{0628} \u{06DD}\u{0661} \u{0628}", BaseDirection::Ltr, vec![]),
            ("abc\u{06DD}\u{0661}", BaseDirection::Rtl, vec![]),
            ("abc\u{06DD}\u{0661}", BaseDirection::Ltr, vec![]),
            ("abc\u{06DD}\u{0661}\u{0660}", BaseDirection::Rtl, vec![]),
            ("abc\u{06DD}\u{0661}\u{0660}", BaseDirection::Ltr, vec![]),
            ("\u{25CC}\u{093F}", BaseDirection::Ltr, vec![]),
            ("\u{25CC}\u{093F}", BaseDirection::Rtl, vec![]),
            ("abc\u{25CC}\u{093F}", BaseDirection::Ltr, vec![]),
            ("abc\u{25CC}\u{093F}", BaseDirection::Rtl, vec![]),
            ("abc \u{093F}", BaseDirection::Ltr, vec![ov(&big, 4..7)]),
            ("abc \u{093F}", BaseDirection::Rtl, vec![ov(&big, 4..7)]),
            ("abc \u{093F}", BaseDirection::Ltr, vec![ov(&bold, 0..4)]),
            ("abc \u{093F}", BaseDirection::Rtl, vec![ov(&bold, 0..4)]),
            ("a\u{202F}\u{093F}", BaseDirection::Ltr, vec![]),
            ("a \u{0301}", BaseDirection::Ltr, vec![]),
            ("#\u{0661}", BaseDirection::Rtl, vec![]),
            ("#\u{0661}", BaseDirection::Ltr, vec![]),
        ];
        let mut analyzer = Analyzer::new();
        let mut analysis = Analysis::default();
        let mut scratch = SpanScratch::default();
        let (mut splits, mut got, mut exp) = (Vec::new(), Vec::<ItemizedSegment>::new(), Vec::new());

        let core = |v: &[ItemizedSegment]| {
            v.iter()
                .map(|s| {
                    (s.byte_range.clone(), s.char_range.clone(), s.style_index, s.script, s.bidi_level)
                })
                .collect::<Vec<_>>()
        };
        for (idx, (text, dir, overrides)) in cases.iter().enumerate() {
            analyzer.analyze(text, *dir, AnalysisMode::default(), LineBreakConfig::default(), &[], &mut analysis);
            let flat = flatten_spans(text, &base, overrides, &mut scratch);
            itemize_segments_into(text, 0..text.len(), &analysis, &flat, &[], &mut splits, &mut got);
            exp.clear();
            itemize_segments_scalar(text, 0..text.len(), &analysis, &flat, &[], &mut exp);
            assert_eq!(core(&got), core(&exp), "case {idx}: {text:?} ({dir:?})");
            for seg in &got {
                let st0 = &flat.styles[seg.style_index as usize];
                if seg.single_style {
                    assert!(seg.char_range.clone().all(|c| flat.char_style_index(c) == seg.style_index), "case {idx}: single_style");
                    assert!(seg.uniform_font_query, "case {idx}: single_style implies uniform_font");
                }
                if seg.uniform_font_query {
                    assert!(seg.char_range.clone().all(|c| flat.styles[flat.char_style_index(c) as usize].same_font_query_as(st0)), "case {idx}: uniform_font");
                }
                if seg.all_ascii_or_ext_punct {
                    assert!(crate::engine::ascii_table::scan_plain_ascii_or_punct(&text.as_bytes()[seg.byte_range.clone()]).is_some(), "case {idx}: all_ascii_or_ext_punct");
                }
            }
        }
        // Single-style, same-font multi-style (link), mixed-font, and tab/control tag checks.
        let mut link = base.clone();
        link.span_id = 42;
        for (text, ovs, single_seg, exp_flags) in [
            ("plain\u{202F}x", vec![], true, (true, true, true)),
            ("plain\u{2066}x\u{2069}", vec![], false, (true, true, true)),
            ("a link b", vec![ov(&link, 2..6)], true, (false, true, true)),
            ("a bold b", vec![ov(&bold, 2..6)], true, (false, false, true)),
            ("a\tb", vec![], true, (true, true, false)),
            ("a\u{202F}\u{200B}b", vec![ov(&bold, 1..7)], true, (false, false, true)),
        ] {
            analyzer.analyze(text, BaseDirection::Ltr, AnalysisMode::default(), LineBreakConfig::default(), &[], &mut analysis);
            let flat = flatten_spans(text, &base, &ovs, &mut scratch);
            itemize_segments_into(text, 0..text.len(), &analysis, &flat, &[], &mut splits, &mut got);
            if single_seg {
                assert_eq!(got.len(), 1, "expected 1 seg for {text:?}");
            } else {
                assert!(!got.is_empty());
            }
            for seg in &got {
                assert_eq!((seg.single_style, seg.uniform_font_query, seg.all_ascii_or_ext_punct), exp_flags, "flags for {text:?}");
            }
        }

        // Empty `flattened.runs` (as used by `shape_window_into` on full-text windows) still falls back safely.
        let win_text = "abc \u{2066}def\u{2069}";
        analyzer.analyze(win_text, BaseDirection::Ltr, AnalysisMode::default(), LineBreakConfig::default(), &[], &mut analysis);
        let empty_runs = FlattenedSpans {
            styles: FlattenedStyles::Single([base]),
            runs: &[],
            char_style_indices: &[],
            has_multiple_styles: false,
        };
        itemize_segments_into(win_text, 0..win_text.len(), &analysis, &empty_runs, &[], &mut splits, &mut got);
        exp.clear();
        itemize_segments_scalar(win_text, 0..win_text.len(), &analysis, &empty_runs, &[], &mut exp);
        assert_eq!(got, exp);
        assert!(!got.is_empty());

        // Cross-StyleRun `\r\n` keeps `all_ascii_or_ext_punct == true`.
        let crlf_base = SpanInput::plain(FamilyStack::from_slice(&[]), 14.0);
        let crlf_ov = vec![ov(&bold, 4..8)];
        analyzer.analyze("abc\r\ndef", BaseDirection::Ltr, AnalysisMode::default(), LineBreakConfig::default(), &[], &mut analysis);
        let crlf_flat = flatten_spans("abc\r\ndef", &crlf_base, &crlf_ov, &mut scratch);
        itemize_segments_into("abc\r\ndef", 0..8, &analysis, &crlf_flat, &[], &mut splits, &mut got);
        assert!(got.iter().all(|s| s.all_ascii_or_ext_punct));

        // Neutral-start grapheme clusters resolve their script from same-level continuations.
        let (arab, deva, latn) = (
            crate::fonts::locale::Script::from_bytes(*b"Arab"),
            crate::fonts::locale::Script::from_bytes(*b"Deva"),
            crate::fonts::locale::Script::from_bytes(*b"Latn"),
        );
        let check_scripts = |analyzer: &mut Analyzer,
                             analysis: &mut Analysis,
                             scratch: &mut SpanScratch,
                             splits: &mut Vec<usize>,
                             got: &mut Vec<ItemizedSegment>,
                             text: &str,
                             dir: BaseDirection,
                             ovs: &[SpanInput<'static>],
                             expected: &[(&str, crate::fonts::locale::Script)]| {
            analyzer.analyze(text, dir, AnalysisMode::default(), LineBreakConfig::default(), &[], analysis);
            let flat = flatten_spans(text, &crlf_base, ovs, scratch);
            itemize_segments_into(text, 0..text.len(), analysis, &flat, &[], splits, got);
            let actual: Vec<(&str, crate::fonts::locale::Script)> =
                got.iter().map(|s| (&text[s.byte_range.clone()], s.script)).collect();
            assert_eq!(actual, expected, "{text:?} ({dir:?})");
        };
        for dir in [BaseDirection::Rtl, BaseDirection::Ltr] {
            for s in ["\u{06DD}\u{0661}", "\u{06DD}\u{0661}\u{0660}", "\u{0605}\u{0661}", "\u{08E2}\u{0661}"] {
                check_scripts(&mut analyzer, &mut analysis, &mut scratch, &mut splits, &mut got, s, dir, &[], &[(s, arab)]);
            }
            check_scripts(&mut analyzer, &mut analysis, &mut scratch, &mut splits, &mut got, "\u{06DD}\u{0661}", dir, &[ov(&big, 2..4)], &[("\u{06DD}\u{0661}", arab)]);
            check_scripts(&mut analyzer, &mut analysis, &mut scratch, &mut splits, &mut got, "\u{0628} \u{06DD}\u{0661} \u{0628}", dir, &[], &[("\u{0628} ", arab), ("\u{06DD}\u{0661}", arab), (" \u{0628}", arab)]);
            check_scripts(&mut analyzer, &mut analysis, &mut scratch, &mut splits, &mut got, "abc\u{06DD}\u{0661}", dir, &[], &[("abc", latn), ("\u{06DD}\u{0661}", arab)]);
            check_scripts(&mut analyzer, &mut analysis, &mut scratch, &mut splits, &mut got, "abc\u{06DD}\u{0661}\u{0660}", dir, &[], &[("abc", latn), ("\u{06DD}\u{0661}\u{0660}", arab)]);
            check_scripts(&mut analyzer, &mut analysis, &mut scratch, &mut splits, &mut got, "abc\u{25CC}\u{093F}", dir, &[], &[("abc", latn), ("\u{25CC}\u{093F}", deva)]);
            check_scripts(&mut analyzer, &mut analysis, &mut scratch, &mut splits, &mut got, "abc \u{093F}", dir, &[ov(&big, 4..7)], &[("abc", latn), (" \u{093F}", deva)]);
            check_scripts(&mut analyzer, &mut analysis, &mut scratch, &mut splits, &mut got, "#\u{0661}", dir, &[], &[("#", latn), ("\u{0661}", arab)]);
        }
        check_scripts(&mut analyzer, &mut analysis, &mut scratch, &mut splits, &mut got, "\u{25CC}\u{093F}", BaseDirection::Ltr, &[], &[("\u{25CC}\u{093F}", deva)]);
        check_scripts(&mut analyzer, &mut analysis, &mut scratch, &mut splits, &mut got, "\u{25CC}\u{093F}", BaseDirection::Rtl, &[], &[("\u{25CC}", latn), ("\u{093F}", deva)]);
        check_scripts(&mut analyzer, &mut analysis, &mut scratch, &mut splits, &mut got, "a \u{0301}", BaseDirection::Ltr, &[], &[("a \u{0301}", latn)]);
    }

    #[test]
    fn contributes_to_shaping_includes_prepend_cf_and_excludes_invisible_bidi_controls() {
        use crate::engine::unicode::contributes_to_shaping;
        for ch in ['\u{06DD}', '\u{0605}', '\u{08E2}', '\u{0600}', '\u{070F}', '\u{180E}'] {
            let p = rune_unicode::lookup(ch);
            assert!(contributes_to_shaping(p.general_category(), p.script(), p.grapheme_cluster_break()), "U+{:04X}", ch as u32);
        }
        for ch in ['\u{200B}', '\u{061C}', '\u{2066}', '\u{2069}', '\u{200E}', '\u{200F}'] {
            let p = rune_unicode::lookup(ch);
            assert!(!contributes_to_shaping(p.general_category(), p.script(), p.grapheme_cluster_break()), "U+{:04X}", ch as u32);
        }
    }
}
