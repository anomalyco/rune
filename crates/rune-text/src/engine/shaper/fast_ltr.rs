//! Fail-closed fused LTR ASCII and extended-punctuation shaping fast path.
//!
//! Walks `FlattenedSpans::runs` directly, splits on `BidiLevel` transitions with an 8-byte SWAR
//! equality scan, scans each slice once for audited ASCII (`0x20..=0x7E`, `\r`, `\n`) and admitted
//! punctuation (`0..14`, including `U+202F`, `U+200B`, `U+2066`, `U+2069`), and resolves faces
//! through [`super::face_select::FirstFaceCache`] before mutating `builder`. Any RTL level,
//! non-grapheme-start boundary, non-audited byte, non-admitted UTF-8 scalar, uncached/owned face,
//! or cache eviction during scanning returns `false` with `builder` untouched so `Shaper::shape_into`
//! falls through to `itemize_segments_into` + `shape_segment`.

#![forbid(unsafe_code)]

use std::ops::Range;

use crate::fonts::collection::FontCollection;
use crate::fonts::locale::Script;

use super::super::analyze::Analysis;
use super::super::ascii_table::{
    ALL_AUDITED_MASK, PUNCT_BIT_BASE, PUNCT_VIRTUAL_MASK, decode_punct_at, scan_plain_ascii,
    scan_plain_ascii_or_punct, scan_punct_bits,
};
use super::super::shaped::ShapedParagraphBuilder;
use super::super::spans::{FlattenedSpans, SpanInput};
use super::super::{BidiLevel, InlineBox};
#[cfg(test)]
use super::cache;
use super::cache::{AsciiHotKeyRef, HotOutcome, HotProbe};
use super::cluster_map::emit_ascii_run_with_hint;
use super::face_select::{CachedFace, FirstFaceCache, masks_cover};
use super::{AsciiFontHint, AsciiTableState, Shaper};

const RESOLVED_SLOTS: usize = 32;

/// 128-bit mask of ASCII alphabetic bytes (`'A'..='Z'` and `'a'..='z'`).
pub(super) const ASCII_ALPHA_MASK: u128 =
    (((1_u128 << 26) - 1) << b'A') | (((1_u128 << 26) - 1) << b'a');

const _: () = {
    let mut b = 0_u8;
    while b < 128 {
        assert!(((ASCII_ALPHA_MASK >> b) & 1 != 0) == b.is_ascii_alphabetic());
        b += 1;
    }
};

const EMPTY_HINT_IDENTITY: (u64, u64) = (0, u64::MAX);

/// Reusable per-paragraph `style_index -> builder.font_metrics` index hint populated by
/// [`Shaper::try_shape_fast_ltr`] and consumed once by `finalize_span_metrics_cached`.
/// Validated against `FontCollection::cache_identity()` and builder dimensions, and cleared on
/// `begin_shape()`, `clear_caches()`, and after each read.
pub(in crate::engine) struct StyleMetricsHint {
    entries: Vec<u32>,
    identity: (u64, u64),
    styles_len: usize,
    metrics_len: usize,
    runs_len: usize,
    faces_len: usize,
    text_len: u32,
    first_blob_id: u64,
}

impl Default for StyleMetricsHint {
    #[inline]
    fn default() -> Self {
        Self {
            entries: Vec::new(),
            identity: EMPTY_HINT_IDENTITY,
            styles_len: 0,
            metrics_len: 0,
            runs_len: 0,
            faces_len: 0,
            text_len: 0,
            first_blob_id: 0,
        }
    }
}

impl StyleMetricsHint {
    const UNSET: u32 = u32::MAX;

    #[inline]
    fn clear_meta(&mut self) {
        self.identity = EMPTY_HINT_IDENTITY;
        self.styles_len = 0;
        self.metrics_len = 0;
        self.runs_len = 0;
        self.faces_len = 0;
        self.text_len = 0;
        self.first_blob_id = 0;
    }

    #[inline]
    pub(super) fn clear(&mut self) {
        self.entries.clear();
        self.clear_meta();
    }

    pub(super) fn clear_and_shrink(&mut self) {
        self.clear();
        self.entries.shrink_to(0);
    }

    #[inline]
    fn prepare(&mut self, styles_len: usize) {
        self.entries.clear();
        self.entries.resize(styles_len, Self::UNSET);
    }

    #[inline]
    fn record(&mut self, style_index: u32, metrics_index: u32) {
        if let Some(slot) = self.entries.get_mut(style_index as usize) {
            *slot = metrics_index;
        }
    }

    #[inline]
    fn commit(
        &mut self,
        identity: (u64, u64),
        styles_len: usize,
        builder: &ShapedParagraphBuilder,
    ) {
        self.identity = identity;
        self.styles_len = styles_len;
        self.metrics_len = builder.font_metrics.len();
        self.runs_len = builder.runs.len();
        self.faces_len = builder.faces.len();
        self.text_len = builder.text_len;
        self.first_blob_id = builder.faces.first().map_or(0, |f| f.blob.id());
    }

    #[inline]
    pub(in crate::engine) fn take(
        &mut self,
        identity: (u64, u64),
        styles_len: usize,
        builder: &ShapedParagraphBuilder,
    ) -> Option<Vec<u32>> {
        let valid = self.identity == identity
            && self.styles_len == styles_len
            && self.entries.len() == styles_len
            && self.metrics_len == builder.font_metrics.len()
            && self.runs_len == builder.runs.len()
            && self.faces_len == builder.faces.len()
            && self.text_len == builder.text_len
            && self.first_blob_id == builder.faces.first().map_or(0, |f| f.blob.id());
        self.clear_meta();
        if valid {
            Some(std::mem::take(&mut self.entries))
        } else {
            self.entries.clear();
            None
        }
    }

    #[inline]
    pub(in crate::engine) fn restore(&mut self, mut buf: Vec<u32>) {
        buf.clear();
        self.entries = buf;
    }

    #[inline]
    pub(super) fn retained_bytes(&self) -> usize {
        self.entries.capacity() * std::mem::size_of::<u32>()
    }
}

#[inline]
fn same_first_face_slot(ff: &FirstFaceCache, a: u8, b: u8) -> bool {
    if a == b {
        return true;
    }
    let (ma, mb) = (ff.matched_at(a), ff.matched_at(b));
    ma.face.blob().id() == mb.face.blob().id()
        && ma.face.index() == mb.face.index()
        && ma.synthesis == mb.synthesis
}

#[inline]
fn first_face_slot_covers(
    ff: &FirstFaceCache,
    slot: u8,
    used_mask: u128,
    hint: Option<AsciiFontHint>,
) -> bool {
    let face = &ff.matched_at(slot).face;
    let punct_bits = scan_punct_bits(used_mask);
    let hint_hit = hint.is_some_and(|h| face.blob().id() == h.blob_id && face.index() == h.index);
    if hint_hit && punct_bits == 0 {
        return true;
    }
    ff.entry_cov(slot)
        .is_some_and(|cov| masks_cover(cov, used_mask, punct_bits, hint_hit))
}

/// Compact pending run buffered across Phase 1 of [`Shaper::try_shape_fast_ltr`].
#[derive(Clone, Copy)]
pub(super) struct FusedRun {
    byte_start: u32,
    byte_end: u32,
    char_start: u32,
    char_end: u32,
    style_index: u32,
    first_sr: u32,
    last_sr: u32,
    bidi_level: BidiLevel,
    single_style: bool,
    face_slot: u8,
    used_mask: u128,
}

#[derive(Clone, Copy)]
struct ResolvedStyle {
    ascii_slot: u8,
    metrics_slot: u8,
    face_id: u32,
    metrics_index: u32,
    upem: f32,
}

impl ResolvedStyle {
    const EMPTY: Self = Self {
        ascii_slot: 0,
        metrics_slot: 0,
        face_id: 0,
        metrics_index: 0,
        upem: 0.0,
    };
}

/// Returns the first index `i` in `levels` where `levels[i] != target`, scanning 8 entries per
/// iteration with safe, alignment- and endian-independent little-endian SWAR loads.
#[inline(always)]
pub(super) fn find_level_change(levels: &[BidiLevel], target: BidiLevel) -> Option<usize> {
    let want = target.to_u8();
    let splat = u64::from_le_bytes([want; 8]);
    let mut offset = 0_usize;
    for chunk in levels.chunks_exact(8) {
        let word = u64::from_le_bytes([
            chunk[0].to_u8(),
            chunk[1].to_u8(),
            chunk[2].to_u8(),
            chunk[3].to_u8(),
            chunk[4].to_u8(),
            chunk[5].to_u8(),
            chunk[6].to_u8(),
            chunk[7].to_u8(),
        ]);
        let diff = word ^ splat;
        if diff != 0 {
            return Some(offset + ((diff.trailing_zeros() as usize) >> 3));
        }
        offset += 8;
    }
    levels[offset..]
        .iter()
        .position(|&l| l != target)
        .map(|rel| offset + rel)
}

/// Scans exactly `rem_chars` UTF-8 scalars from `bytes` (audited ASCII or `decode_punct_at`
/// `0..14`), returning `(byte_len, used_mask)` or `None` on any other byte or scalar.
#[inline]
fn scan_n_chars_ascii_or_punct(bytes: &[u8], mut rem_chars: usize) -> Option<(usize, u128)> {
    let mut i = 0_usize;
    let mut all = 0_u128;
    while rem_chars > 0 {
        let max_ascii = rem_chars.min(bytes.len() - i);
        if max_ascii == 0 {
            return None;
        }
        if bytes[i] < 0x80 {
            let mut ascii = 0_u128;
            let mut k = 0_usize;
            while k + 4 <= max_ascii {
                let (b0, b1, b2, b3) = (
                    bytes[i + k],
                    bytes[i + k + 1],
                    bytes[i + k + 2],
                    bytes[i + k + 3],
                );
                if (b0 | b1 | b2 | b3) >= 0x80 {
                    break;
                }
                ascii |= (1_u128 << b0) | (1_u128 << b1) | (1_u128 << b2) | (1_u128 << b3);
                k += 4;
            }
            while k < max_ascii && bytes[i + k] < 0x80 {
                ascii |= 1_u128 << bytes[i + k];
                k += 1;
            }
            if (ascii & !ALL_AUDITED_MASK) != 0 {
                return None;
            }
            all |= ascii;
            i += k;
            rem_chars -= k;
        } else if let Some((slot, nlen)) = decode_punct_at(bytes, i) {
            all |= 1_u128 << (PUNCT_BIT_BASE + slot as u8);
            i += nlen;
            rem_chars -= 1;
        } else {
            return None;
        }
    }
    Some((i, all))
}

impl Shaper {
    /// Attempts to itemize, select faces, and shape `text` in a single fused LTR ASCII/punct pass.
    /// Returns `false` with `builder` completely untouched on any unsupported case.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn try_shape_fast_ltr(
        &mut self,
        text: &str,
        analysis: &Analysis,
        flattened: &FlattenedSpans<'_, '_>,
        inline_boxes: &[InlineBox],
        collection: &FontCollection,
        identity: (u64, u64),
        builder: &mut ShapedParagraphBuilder,
    ) -> bool {
        let char_count = analysis.char_info().len();
        let levels = analysis.bidi_levels();
        if !self.ascii_fast_path
            || !inline_boxes.is_empty()
            || !analysis.paragraph_level().is_ltr()
            || flattened.runs.is_empty()
            || char_count == 0
            || text.len() > u32::MAX as usize
            || char_count > u32::MAX as usize
            || flattened.runs.len() > u32::MAX as usize
            || (!levels.is_empty() && levels.len() < char_count)
        {
            return false;
        }
        let mut runs = std::mem::take(&mut self.fused_runs_scratch);
        runs.clear();
        let ok =
            self.collect_fast_ltr_runs(text, analysis, flattened, collection, identity, &mut runs);
        if !ok || runs.is_empty() {
            self.fused_runs_scratch = runs;
            return false;
        }
        self.emit_fast_ltr_runs(text, analysis, flattened, identity, &runs, builder);
        self.fused_runs_scratch = runs;
        true
    }

    fn collect_fast_ltr_runs(
        &mut self,
        text: &str,
        analysis: &Analysis,
        flattened: &FlattenedSpans<'_, '_>,
        collection: &FontCollection,
        identity: (u64, u64),
        runs: &mut Vec<FusedRun>,
    ) -> bool {
        let bytes = text.as_bytes();
        let infos = analysis.char_info();
        let levels = analysis.bidi_levels();
        let para_lvl = analysis.paragraph_level();
        let has_levels = !levels.is_empty();
        let cache_faces = flattened.runs.len() > 1 || has_levels;
        let mut style_face = [u8::MAX; RESOLVED_SLOTS];
        self.face_buckets.first_face_mut().sync_identity(identity);
        let start_evictions = self.face_buckets.first_face().evictions();

        for (sr_idx, sr) in flattened.runs.iter().enumerate() {
            let (mut ci, run_c_end) = (sr.char_range.start, sr.char_range.end);
            let (mut bi, run_b_end) = (sr.byte_range.start, sr.byte_range.end);
            if ci >= run_c_end {
                continue;
            }
            let run_si = sr.style_index;
            if run_b_end > bytes.len()
                || run_c_end > infos.len()
                || bi >= run_b_end
                || (run_si as usize) >= flattened.styles.len()
            {
                return false;
            }
            let style = &flattened.styles[run_si as usize];
            while ci < run_c_end {
                if !infos[ci].is_grapheme_start() {
                    return false;
                }
                let (lvl, seg_end_c) = if !has_levels {
                    (para_lvl, run_c_end)
                } else {
                    let lvl = levels[ci];
                    if lvl.is_rtl() {
                        return false;
                    }
                    let end = find_level_change(&levels[ci..run_c_end], lvl)
                        .map_or(run_c_end, |rel| ci + rel);
                    (lvl, end)
                };
                let rem_chars = seg_end_c - ci;
                let (seg_end_b, sub_mask) = if run_b_end - bi == run_c_end - ci {
                    let eb = bi + rem_chars;
                    let Some(mask) = scan_plain_ascii(&bytes[bi..eb]) else {
                        return false;
                    };
                    (eb, mask)
                } else if seg_end_c == run_c_end {
                    let Some(mask) = scan_plain_ascii_or_punct(&bytes[bi..run_b_end]) else {
                        return false;
                    };
                    (run_b_end, mask)
                } else {
                    let Some((blen, mask)) =
                        scan_n_chars_ascii_or_punct(&bytes[bi..run_b_end], rem_chars)
                    else {
                        return false;
                    };
                    (bi + blen, mask)
                };
                let si_usize = run_si as usize;
                let cached_slot = if cache_faces && si_usize < RESOLVED_SLOTS {
                    style_face[si_usize]
                } else {
                    u8::MAX
                };
                let face_slot = if cached_slot != u8::MAX
                    && first_face_slot_covers(
                        self.face_buckets.first_face(),
                        cached_slot,
                        sub_mask,
                        self.ascii_font_hint,
                    ) {
                    cached_slot
                } else {
                    let Some(CachedFace::Slot(slot)) = self.face_buckets.select_ascii_face_cached(
                        collection,
                        identity,
                        &style.families,
                        style.attributes(),
                        sub_mask,
                        self.ascii_font_hint,
                        None,
                    ) else {
                        return false;
                    };
                    if self.face_buckets.first_face().evictions() != start_evictions {
                        return false;
                    }
                    if cache_faces && si_usize < RESOLVED_SLOTS {
                        style_face[si_usize] = slot;
                    }
                    slot
                };
                if let Some(prev) = runs.last_mut()
                    && prev.bidi_level == lvl
                    && (prev.style_index == run_si
                        || flattened.styles[prev.style_index as usize].same_shaping_as(style))
                    && same_first_face_slot(
                        self.face_buckets.first_face(),
                        prev.face_slot,
                        face_slot,
                    )
                {
                    debug_assert_eq!(prev.byte_end, bi as u32);
                    debug_assert_eq!(prev.char_end, ci as u32);
                    prev.byte_end = seg_end_b as u32;
                    prev.char_end = seg_end_c as u32;
                    prev.last_sr = sr_idx as u32;
                    prev.single_style &= prev.style_index == run_si;
                    prev.used_mask |= sub_mask;
                } else {
                    runs.push(FusedRun {
                        byte_start: bi as u32,
                        byte_end: seg_end_b as u32,
                        char_start: ci as u32,
                        char_end: seg_end_c as u32,
                        style_index: run_si,
                        first_sr: sr_idx as u32,
                        last_sr: sr_idx as u32,
                        bidi_level: lvl,
                        single_style: true,
                        face_slot,
                        used_mask: sub_mask,
                    });
                }
                ci = seg_end_c;
                bi = seg_end_b;
            }
        }
        runs.first()
            .is_some_and(|r| r.byte_start == 0 && r.char_start == 0)
            && runs.last().is_some_and(|r| {
                r.byte_end as usize == bytes.len() && r.char_end as usize == infos.len()
            })
    }

    fn emit_fast_ltr_runs(
        &mut self,
        text: &str,
        analysis: &Analysis,
        flattened: &FlattenedSpans<'_, '_>,
        identity: (u64, u64),
        runs: &[FusedRun],
        builder: &mut ShapedParagraphBuilder,
    ) {
        let mut grew = false;
        let styles_len = flattened.styles.len();
        self.face_buckets
            .first_face_mut()
            .style_metrics
            .prepare(styles_len);
        if let [only] = *runs {
            let whole_text = only.byte_start == 0 && (only.byte_end as usize) == text.len();
            let runs_before = builder.runs.len();
            let _ = self.emit_fast_ltr_run(
                text, analysis, flattened, only, whole_text, None, builder, &mut grew,
            );
            self.record_fused_style_metrics(flattened, only, runs_before, builder);
        } else {
            self.emit_multi_fast_ltr_runs(text, analysis, flattened, runs, builder, &mut grew);
        }
        self.face_buckets
            .first_face_mut()
            .style_metrics
            .commit(identity, styles_len, builder);
        let _ = grew;
    }

    fn emit_multi_fast_ltr_runs(
        &mut self,
        text: &str,
        analysis: &Analysis,
        flattened: &FlattenedSpans<'_, '_>,
        runs: &[FusedRun],
        builder: &mut ShapedParagraphBuilder,
        grew: &mut bool,
    ) {
        let mut resolved = [ResolvedStyle::EMPTY; RESOLVED_SLOTS];
        let mut resolved_mask = 0_u32;
        let mut hot_gen = self.ascii_hot.generation();
        for &r in runs {
            let si = r.style_index as usize;
            let cached =
                (si < RESOLVED_SLOTS && (resolved_mask & (1_u32 << si)) != 0).then(|| resolved[si]);
            let runs_before = builder.runs.len();
            let updated =
                self.emit_fast_ltr_run(text, analysis, flattened, r, false, cached, builder, grew);
            let cur_gen = self.ascii_hot.generation();
            if cur_gen != hot_gen {
                resolved_mask = 0;
                hot_gen = cur_gen;
            } else if cached.is_none()
                && let Some(rs) = updated
                && si < RESOLVED_SLOTS
            {
                resolved[si] = rs;
                resolved_mask |= 1_u32 << si;
            }
            self.record_fused_style_metrics(flattened, r, runs_before, builder);
        }
    }

    #[inline]
    fn record_fused_style_metrics(
        &mut self,
        flattened: &FlattenedSpans<'_, '_>,
        r: FusedRun,
        runs_before: usize,
        builder: &ShapedParagraphBuilder,
    ) {
        if builder.runs.len() != runs_before + 1 {
            return;
        }
        let mi = builder.runs[runs_before].metrics_index;
        let ff = self.face_buckets.first_face_mut();
        if r.single_style {
            ff.style_metrics.record(r.style_index, mi);
        } else {
            for sr in &flattened.runs[(r.first_sr as usize)..=(r.last_sr as usize)] {
                if !sr.char_range.is_empty() {
                    ff.style_metrics.record(sr.style_index, mi);
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_fast_ltr_run(
        &mut self,
        text: &str,
        analysis: &Analysis,
        flattened: &FlattenedSpans<'_, '_>,
        r: FusedRun,
        whole_text: bool,
        cached: Option<ResolvedStyle>,
        builder: &mut ShapedParagraphBuilder,
        grew: &mut bool,
    ) -> Option<ResolvedStyle> {
        let style = &flattened.styles[r.style_index as usize];
        let byte_range = (r.byte_start as usize)..(r.byte_end as usize);
        let char_range = (r.char_start as usize)..(r.char_end as usize);
        let hot_probe = if let Some(rs) = cached {
            match self.try_emit_resolved_ascii_run(
                rs,
                text,
                analysis,
                flattened,
                style,
                r,
                &byte_range,
                &char_range,
                whole_text,
                builder,
            ) {
                None => return Some(rs),
                Some(probe) => probe,
            }
        } else if !self.capture_last_ascii_table && style.locale.is_none() {
            let selected = CachedFace::Slot(r.face_slot);
            let (blob_id, face_index, synthesis) = {
                let sel = selected.as_ref(self.face_buckets.first_face());
                (sel.face.blob().id(), sel.face.index(), sel.synthesis)
            };
            let synth = synthesis.variation_settings();
            if let Some(hk) = AsciiHotKeyRef::try_new(
                blob_id,
                face_index,
                style.font_size.to_bits(),
                style.letter_spacing.abs() > 1e-6,
                synth,
                style.variations,
                style.features,
            ) {
                self.last_certified_ascii_table = None;
                match self.try_shape_ascii_hot(
                    &hk,
                    text,
                    analysis,
                    flattened,
                    style,
                    r.style_index,
                    &byte_range,
                    &char_range,
                    r.bidi_level,
                    &selected,
                    r.used_mask,
                    whole_text,
                    false,
                    r.single_style,
                    builder,
                ) {
                    HotOutcome::Hit(hit) => {
                        return Some(ResolvedStyle {
                            ascii_slot: hit.ascii_slot as u8,
                            metrics_slot: hit.metrics_slot as u8,
                            face_id: hit.face_id,
                            metrics_index: hit.metrics_index,
                            upem: hit.upem,
                        });
                    }
                    HotOutcome::RejectedByContext(slot) => HotProbe::Rejected(slot),
                    HotOutcome::Miss => HotProbe::Skip,
                }
            } else {
                HotProbe::Skip
            }
        } else {
            HotProbe::Skip
        };
        let _ = self.shape_single_run(
            text,
            analysis,
            flattened,
            style,
            r.style_index,
            byte_range,
            char_range,
            Script::from_bytes(*b"Latn"),
            r.bidi_level,
            CachedFace::Slot(r.face_slot),
            Some(r.used_mask),
            r.single_style,
            builder,
            grew,
            true,
            false,
            hot_probe,
        );
        None
    }

    #[allow(clippy::too_many_arguments)]
    #[inline]
    fn try_emit_resolved_ascii_run(
        &mut self,
        rs: ResolvedStyle,
        text: &str,
        analysis: &Analysis,
        flattened: &FlattenedSpans<'_, '_>,
        style: &SpanInput<'_>,
        r: FusedRun,
        byte_range: &Range<usize>,
        char_range: &Range<usize>,
        whole_text: bool,
        builder: &mut ShapedParagraphBuilder,
    ) -> Option<HotProbe> {
        let ascii_slot = usize::from(rs.ascii_slot);
        let Some((_, AsciiTableState::Ready(table, punct_seed), _)) =
            self.ascii_cache.entries.get(ascii_slot)
        else {
            return Some(HotProbe::Lookup);
        };
        if (r.used_mask & PUNCT_VIRTUAL_MASK) != 0 && punct_seed.is_some() {
            return Some(HotProbe::Skip);
        }
        #[cfg(test)]
        cache::test_counters::note_ctx_check();
        if !table.can_shape_or_punct_in_context(
            text.as_bytes(),
            byte_range.clone(),
            r.used_mask,
            analysis.is_plain_ascii,
            analysis.is_plain_ascii_or_ui_punct,
            whole_text,
        ) {
            #[cfg(test)]
            cache::test_counters::note_hot_reject();
            self.ascii_cache.touch(ascii_slot);
            return Some(HotProbe::Rejected(ascii_slot));
        }
        self.last_certified_ascii_table = if whole_text && analysis.is_plain_ascii {
            table.id()
        } else {
            None
        };
        emit_ascii_run_with_hint(
            builder,
            text,
            byte_range.clone(),
            char_range.clone(),
            analysis.char_info(),
            flattened.char_style_indices,
            style,
            r.style_index,
            rs.face_id,
            rs.metrics_index,
            rs.upem,
            r.bidi_level,
            table,
            r.used_mask,
            r.single_style,
        );
        self.ascii_cache.touch(ascii_slot);
        self.metrics_cache.touch(usize::from(rs.metrics_slot));
        self.ascii_hits += 1;
        None
    }
}

#[cfg(test)]
mod tests {
    use super::find_level_change;
    use crate::engine::ascii_table::{
        PUNCT_CHARS, UI_PUNCT_COUNT, decode_punct_at, decode_ui_punct_at,
    };
    use crate::engine::shaped::ShapedParagraphBuilder;
    use crate::engine::shaper::AsciiFontHint;
    use crate::engine::shaper::face_select::FIRST_FACE_CACHE_SLOTS;
    use crate::engine::spans::{
        SpanScratch, finalize_span_metrics, finalize_span_metrics_cached, flatten_spans,
    };
    use crate::engine::{
        Analysis, AnalysisMode, Analyzer, BaseDirection, BidiLevel, EngineScratch, FamilyStack,
        Feature, LineBreakConfig, LineHeight, ShapedParagraph, SpanInput, VerticalAlign,
    };
    use crate::fonts::blob::FontBlob;
    use crate::fonts::collection::{FamilyId, FontCollection};
    use crate::fonts::locale::{FontStyle, FontWeight, GenericFamily};

    const INTER_REG: &[u8] = include_bytes!("../../../../rune-text-fonts/assets/Inter-Regular.ttf");
    const INTER_SEMI: &[u8] =
        include_bytes!("../../../../rune-text-fonts/assets/Inter-SemiBold.ttf");
    const IBM_MONO: &[u8] =
        include_bytes!("../../../../rune-text-fonts/assets/IBMPlexMono-Regular.ttf");

    fn assert_shaped_bit_eq(
        exp: &ShapedParagraph,
        got: &ShapedParagraph,
        style_count: usize,
        label: &str,
    ) {
        assert_eq!(exp.runs.len(), got.runs.len(), "{label}: run count");
        for (i, (e, g)) in exp.runs.iter().zip(&got.runs).enumerate() {
            assert_eq!(
                (
                    e.byte_start,
                    e.byte_end,
                    e.cluster_start,
                    e.cluster_end,
                    e.span_id,
                    e.font_size.to_bits(),
                    e.advance.to_bits(),
                    e.bidi_level,
                    e.flags,
                ),
                (
                    g.byte_start,
                    g.byte_end,
                    g.cluster_start,
                    g.cluster_end,
                    g.span_id,
                    g.font_size.to_bits(),
                    g.advance.to_bits(),
                    g.bidi_level,
                    g.flags,
                ),
                "{label}: run {i}",
            );
            let (ef, gf) = (
                &exp.faces[e.face_id as usize],
                &got.faces[g.face_id as usize],
            );
            assert_eq!(
                (ef.blob.id(), ef.index, ef.synthesis),
                (gf.blob.id(), gf.index, gf.synthesis),
                "{label}: run {i} face",
            );
        }
        assert_eq!(exp.clusters.len(), got.clusters.len(), "{label}: clusters");
        for (i, (e, g)) in exp.clusters.iter().zip(&got.clusters).enumerate() {
            assert_eq!(
                (
                    e.byte_start,
                    e.byte_len,
                    e.glyph_data,
                    e.flags,
                    e.advance.to_bits()
                ),
                (
                    g.byte_start,
                    g.byte_len,
                    g.glyph_data,
                    g.flags,
                    g.advance.to_bits()
                ),
                "{label}: cluster {i}",
            );
        }
        assert_eq!(
            exp.run_style_indices, got.run_style_indices,
            "{label}: run_style_indices"
        );
        assert_eq!(
            exp.cluster_style_indices(),
            got.cluster_style_indices(),
            "{label}: cluster_style_indices",
        );
        assert_eq!(
            exp.l1_resettable_clusters(),
            got.l1_resettable_clusters(),
            "{label}: l1_resettable_clusters",
        );
        assert_eq!(
            exp.isolate_events, got.isolate_events,
            "{label}: isolate_events"
        );
        assert_eq!(
            exp.span_metrics.len(),
            got.span_metrics.len(),
            "{label}: span_metrics len"
        );
        for (i, (e, g)) in exp.span_metrics.iter().zip(&got.span_metrics).enumerate() {
            assert_eq!(
                (
                    e.ascent.to_bits(),
                    e.descent.to_bits(),
                    e.over.to_bits(),
                    e.under.to_bits(),
                    e.baseline_offset.to_bits(),
                    e.letter_spacing.to_bits(),
                    e.word_spacing.to_bits(),
                ),
                (
                    g.ascent.to_bits(),
                    g.descent.to_bits(),
                    g.over.to_bits(),
                    g.under.to_bits(),
                    g.baseline_offset.to_bits(),
                    g.letter_spacing.to_bits(),
                    g.word_spacing.to_bits(),
                ),
                "{label}: span_metrics {i}",
            );
        }
        assert_eq!(exp.span_flags, got.span_flags, "{label}: span_flags");
        for i in 0..style_count as u32 {
            assert_eq!(
                exp.caller_span_id(i),
                got.caller_span_id(i),
                "{label}: span_id {i}"
            );
        }
    }

    #[test]
    fn find_level_change_matches_scalar_across_alignments() {
        for base_u8 in [0_u8, 1, 2, 4, 125] {
            let target = BidiLevel::new(base_u8);
            let other = BidiLevel::new(base_u8.wrapping_add(2).min(125) ^ 1);
            let mut buf = [target; 40];
            for off in 0..8 {
                for len in 0..=32 {
                    assert_eq!(find_level_change(&buf[off..off + len], target), None);
                    for pos in 0..len {
                        buf[off + pos] = other;
                        assert_eq!(find_level_change(&buf[off..off + len], target), Some(pos));
                        buf[off + pos] = target;
                    }
                }
            }
        }
    }

    #[test]
    fn fast_ltr_matches_reference_0ulp_and_fails_closed() {
        assert_eq!(UI_PUNCT_COUNT, 10);
        for (slot, &ch) in PUNCT_CHARS.iter().enumerate() {
            let mut utf8 = [0_u8; 4];
            let s = ch.encode_utf8(&mut utf8).as_bytes();
            assert_eq!(decode_punct_at(s, 0), Some((slot, s.len())));
            assert_eq!(decode_ui_punct_at(s, 0).is_some(), slot < UI_PUNCT_COUNT);
        }

        let mut col = FontCollection::new();
        let reg = col.register_fonts(FontBlob::from_static(INTER_REG), None);
        let (inter, inter_face) = (reg[0].0, reg[0].1[0].clone());
        col.register_fonts(FontBlob::from_static(INTER_SEMI), None);
        col.register_fonts(FontBlob::from_static(IBM_MONO), None);
        let mono = col.family_id("IBM Plex Mono").expect("IBM Plex Mono");
        col.set_generic_families(GenericFamily::SansSerif, [inter]);
        col.set_generic_families(GenericFamily::Monospace, [mono]);

        let mut ref_eng = EngineScratch::new();
        ref_eng.shaper.ascii_fast_path = false;
        let mut fast = EngineScratch::new();

        let base = SpanInput::plain(FamilyStack::from_slice(&[inter]), 14.0);
        let mut bold = base.clone();
        bold.weight = FontWeight::new(600.0);
        let mut italic = base.clone();
        italic.font_style = FontStyle::Italic;
        let mut mono_span = SpanInput::plain(FamilyStack::from_slice(&[mono]), 12.5);
        mono_span.line_height = LineHeight::Absolute(20.0);
        let mut pad_ls = SpanInput::plain(FamilyStack::from_slice(&[inter]), 12.5);
        pad_ls.letter_spacing = 0.25;
        pad_ls.line_height = LineHeight::Absolute(20.0);
        let mut pad_iso = pad_ls.clone();
        pad_iso.letter_spacing = 0.0;
        let mut big = base.clone();
        big.font_size = 18.0;
        let tnum = [Feature::new(*b"tnum", 1)];
        let mut tnum_span = base.clone();
        tnum_span.features = &tnum;

        let shape = |e: &mut EngineScratch,
                     t: &str,
                     b: &SpanInput<'_>,
                     ov: &[SpanInput<'_>],
                     d: BaseDirection| {
            e.shape_paragraph(
                t,
                b,
                ov,
                &[],
                &[],
                d,
                AnalysisMode::default(),
                LineBreakConfig::default(),
                true,
                &col,
            )
        };
        let warm = "Amber lantern orchard quiet harbor, copper meadow signal drift under breeze.";
        for s in [&base, &bold, &mono_span, &pad_ls, &pad_iso] {
            let _ = shape(&mut fast, warm, s, &[], BaseDirection::Ltr);
            let _ = shape(
                &mut fast,
                "a\u{202F}\u{2066}b\u{2069}\u{200B}c",
                s,
                &[],
                BaseDirection::Ltr,
            );
        }

        // Inline-code paragraph with repeated prose (`style_index = 0`), repeated `CodePad` styles,
        // `U+202F`/`U+200B`/`U+2066`/`U+2069`, bold, italic, and identity `span_id`s.
        let para = concat!(
            "Plain ",
            "\u{2066}\u{202f}\u{202f}\u{2066}alpha\u{2069}\u{202f}\u{202f}\u{2069}",
            " with ",
            "bold",
            " and ",
            "\u{2066}\u{202f}\u{202f}\u{2066}beta_2\u{2069}\u{202f}\u{202f}\u{2069}",
            " \u{2014} ",
            "italic",
            "\u{200b} tail 12345."
        );
        let at = |needle: &str| {
            let s = para.find(needle).unwrap();
            s..s + needle.len()
        };
        let mut ov = Vec::new();
        for tok in ["alpha", "beta_2"] {
            let r = at(tok);
            let mut p0 = pad_iso.clone();
            p0.range = (r.start - 12)..(r.start - 9);
            let mut p1 = pad_ls.clone();
            p1.range = (r.start - 9)..(r.start - 3);
            let mut p2 = pad_iso.clone();
            p2.range = (r.start - 3)..r.start;
            let mut code = mono_span.clone();
            code.range = r.clone();
            let mut p3 = pad_iso.clone();
            p3.range = r.end..(r.end + 3);
            let mut p4 = pad_ls.clone();
            p4.range = (r.end + 3)..(r.end + 9);
            let mut p5 = pad_iso.clone();
            p5.range = (r.end + 9)..(r.end + 12);
            ov.extend([p0, p1, p2, code, p3, p4, p5]);
        }
        let mut b_sp = bold.clone();
        b_sp.range = at("bold");
        let mut i_sp = italic.clone();
        i_sp.range = at("italic");
        let mut t_sp = tnum_span.clone();
        t_sp.range = at("12345");
        ov.extend([b_sp, i_sp, t_sp]);
        ov.sort_by_key(|s| s.range.start);
        for (i, s) in ov.iter_mut().enumerate() {
            s.span_id = (i + 1) as u32;
        }
        let hits0 = fast.shaper.ascii_hits;
        let exp = shape(&mut ref_eng, para, &base, &ov, BaseDirection::Ltr);
        let got = shape(&mut fast, para, &base, &ov, BaseDirection::Ltr);
        assert_shaped_bit_eq(&exp, &got, 1 + ov.len(), "inline-code para");
        assert!(fast.shaper.ascii_hits > hits0);
        assert!(got.style_span_ids.is_empty());
        assert_eq!(got.style_span_ids.capacity(), 0);

        // Fail-closed cases: CJK, RTL, tabs, combining marks, CRLF across style change, and
        // `> FIRST_FACE_CACHE_SLOTS` distinct family prefixes (eviction guard).
        let crlf_ov = {
            let mut s = big.clone();
            s.range = 4..8;
            s.span_id = 1;
            vec![s]
        };
        for (label, text, ovs, dir) in [
            (
                "cjk",
                "123 \u{65e5}\u{672c}\u{8a9e} abc",
                vec![],
                BaseDirection::Ltr,
            ),
            (
                "rtl_mixed",
                "hello \u{05d0}\u{05d1} world",
                vec![],
                BaseDirection::Ltr,
            ),
            (
                "rtl_base",
                "\u{202f}   \u{202f}",
                vec![],
                BaseDirection::Rtl,
            ),
            ("tab", "a\tb\tc", vec![], BaseDirection::Ltr),
            ("combining", "a i\u{0301} b", vec![], BaseDirection::Ltr),
            ("crlf_split", "abc\r\ndef", crlf_ov, BaseDirection::Ltr),
        ] {
            let e = shape(&mut ref_eng, text, &base, &ovs, dir);
            let g = shape(&mut fast, text, &base, &ovs, dir);
            assert_shaped_bit_eq(&e, &g, 1 + ovs.len(), label);
        }

        let count = FIRST_FACE_CACHE_SLOTS + 2;
        let many_txt: String = (0..count)
            .map(|i| (b'a' + (i % 26) as u8) as char)
            .collect();
        let many_ov: Vec<SpanInput<'_>> = (0..count)
            .map(|i| {
                let mut s = SpanInput::plain(
                    FamilyStack::from_slice(&[FamilyId::new(9000 + i as u32), inter]),
                    14.0,
                );
                s.range = i..i + 1;
                s.span_id = (i + 1) as u32;
                s
            })
            .collect();
        let e = shape(&mut ref_eng, &many_txt, &base, &many_ov, BaseDirection::Ltr);
        let g = shape(&mut fast, &many_txt, &base, &many_ov, BaseDirection::Ltr);
        assert_shaped_bit_eq(&e, &g, 1 + many_ov.len(), "first_face eviction");

        // `ascii_font_hint` pure ASCII followed by punct populates `cov` on demand.
        fast.shaper.ascii_font_hint = Some(AsciiFontHint {
            blob_id: inter_face.blob().id(),
            index: inter_face.index(),
        });
        fast.shaper.clear_caches();
        assert_eq!(fast.shaper.retained_bytes(), 0);
        let hint_txt = "hello \u{2066}\u{202f}x\u{202f}\u{2069} world";
        let e = shape(&mut ref_eng, hint_txt, &base, &[], BaseDirection::Ltr);
        let g = shape(&mut fast, hint_txt, &base, &[], BaseDirection::Ltr);
        assert_shaped_bit_eq(&e, &g, 1, "ascii_font_hint ascii+punct");
        fast.shaper.clear_caches();
        assert_eq!(fast.shaper.retained_bytes(), 0);
    }

    #[test]
    fn fast_ltr_style_metrics_hint_invalidates_on_collection_mutation() {
        let mut col = FontCollection::new();
        let inter = col.register_fonts(FontBlob::from_static(INTER_REG), None)[0].0;
        let mono = col.register_fonts(FontBlob::from_static(IBM_MONO), None)[0].0;
        let mut base = SpanInput::plain(FamilyStack::from_slice(&[inter]), 14.0);
        base.span_id = 0;
        let mut bold_mid = SpanInput::plain(FamilyStack::from_slice(&[inter]), 12.0);
        bold_mid.weight = FontWeight::new(600.0);
        bold_mid.vertical_align = VerticalAlign::MIDDLE;
        bold_mid.line_height = LineHeight::Absolute(22.0);
        bold_mid.range = 0..2;
        bold_mid.span_id = 1;
        let mut bold_ls = bold_mid.clone();
        bold_ls.letter_spacing = 0.5;
        bold_ls.range = 2..4;
        bold_ls.span_id = 2;
        let mut code = SpanInput::plain(FamilyStack::from_slice(&[mono]), 12.0);
        code.range = 4..6;
        code.span_id = 3;
        let ov = [bold_mid, bold_ls, code];
        let text = "aabbcc";

        let mut analyzer = Analyzer::new();
        let mut analysis = Analysis::default();
        analyzer.analyze(
            text,
            BaseDirection::Ltr,
            AnalysisMode::default(),
            LineBreakConfig::default(),
            &[],
            &mut analysis,
        );
        let mut scratch = SpanScratch::default();
        let flat = flatten_spans(text, &base, &ov, &mut scratch);

        let mut eng = EngineScratch::new();
        let mut b1 = ShapedParagraphBuilder::new(text.len() as u32, BidiLevel::new(0), true);
        eng.shaper
            .shape_into(text, &analysis, &flat, &[], &col, &mut b1);
        let mut b_ref1 = ShapedParagraphBuilder::new(text.len() as u32, BidiLevel::new(0), true);
        finalize_span_metrics(&flat, &col, &mut b_ref1, true);
        finalize_span_metrics_cached(
            &flat,
            &col,
            &mut b1,
            true,
            Some(eng.shaper.first_face_cache_mut()),
        );
        assert_eq!(b1.span_metrics, b_ref1.span_metrics);
        assert_eq!(b1.span_flags, b_ref1.span_flags);
        assert!(b1.style_span_ids.is_empty());
        assert_eq!(b1.style_span_ids.capacity(), 0);

        // Mutate `col` between `shape_into` and `finalize_span_metrics_cached`: hint must invalidate.
        let mut b2 = ShapedParagraphBuilder::new(text.len() as u32, BidiLevel::new(0), true);
        eng.shaper
            .shape_into(text, &analysis, &flat, &[], &col, &mut b2);
        let misses_before = eng.shaper.face_buckets.first_face_misses();
        let mut mutated = col.clone();
        mutated.register_fonts(FontBlob::from_static(INTER_SEMI), None);
        assert_ne!(col.cache_identity(), mutated.cache_identity());
        let mut b_ref2 = ShapedParagraphBuilder::new(text.len() as u32, BidiLevel::new(0), true);
        finalize_span_metrics(&flat, &mutated, &mut b_ref2, true);
        finalize_span_metrics_cached(
            &flat,
            &mutated,
            &mut b2,
            true,
            Some(eng.shaper.first_face_cache_mut()),
        );
        assert!(eng.shaper.face_buckets.first_face_misses() > misses_before);
        assert_eq!(b2.span_metrics, b_ref2.span_metrics);
        assert_eq!(b2.span_flags, b_ref2.span_flags);
        eng.shaper.clear_caches();
        assert_eq!(eng.shaper.retained_bytes(), 0);
    }
}
