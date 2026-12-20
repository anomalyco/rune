//! Grapheme-cluster font fallback selector (`rune-unicode` NFC/NFD + UTS #51 presentation)
//! over `&[FamilyId]` ([`FontCollection`]) and `rune-font` → [`ShapedCluster`] emitter.

#![forbid(unsafe_code)]

use std::cmp::Ordering;
use std::ops::Range;

use rune_font::{F2Dot14, GlyphInfo, GlyphPosition, is_default_ignorable};
use rune_unicode::{Decomposed, compose_canonical, decompose_canonical_one};

use crate::fonts::collection::{Charmap, FaceInfo, FamilyId};
use crate::fonts::locale::Synthesis;

use super::super::analyze::CharInfo;
use super::super::ascii_table::AsciiShapeTable;
use super::super::shaped::{Glyph, L1_ENTRY_INDEX_MASK, L1_ENTRY_X9_BIT, RUN_FLAG_HAS_MULTI_SPAN, RUN_FLAG_IS_EMOJI, ShapedCluster, ShapedFace, ShapedParagraphBuilder, ShapedRun};
use super::super::spans::SpanInput;
use super::super::unicode::{
    EmojiDFA, EmojiPresentationStyle, Whitespace, contributes_to_shaping,
    is_zero_width_format_control,
};
use super::super::BidiLevel;

/// Resolved face selected for one grapheme cluster or ASCII run.
#[derive(Clone, Debug)]
pub struct SelectedFace {
    pub family: Option<FamilyId>,
    pub face: FaceInfo,
    pub synthesis: Synthesis,
    pub is_emoji: bool,
}

impl SelectedFace {
    #[inline]
    pub fn same_instance(&self, other: &Self) -> bool {
        self.face.blob().id() == other.face.blob().id()
            && self.face.index() == other.face.index()
            && self.synthesis == other.synthesis
    }

    pub fn into_shaped_face(self) -> ShapedFace {
        ShapedFace {
            blob: self.face.blob().clone(),
            index: self.face.index(),
            synthesis: self.synthesis,
            family: self.family,
        }
    }
}

/// Fraction `covered / total` of shaping-relevant characters in a cluster covered by a font.
/// Direct/NFC matches (`direct = true`) rank strictly above NFD-decomposed matches so an explicit
/// fallback family with a direct cmap glyph beats an earlier font that only covers decomposed pieces.
#[derive(Clone, Copy, Debug, Eq)]
pub struct Coverage {
    pub covered: u8,
    pub total: u8,
    pub direct: bool,
}

impl Coverage {
    pub const NONE: Self = Self { covered: 0, total: u8::MAX, direct: false };
    pub const COMPLETE: Self = Self { covered: u8::MAX, total: u8::MAX, direct: true };

    #[inline]
    pub const fn is_complete(self) -> bool {
        self.direct && self.covered >= self.total
    }

    #[inline]
    pub const fn covers_all(self) -> bool {
        self.covered >= self.total
    }
}

impl PartialEq for Coverage {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl PartialOrd for Coverage {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Coverage {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self.is_complete(), other.is_complete()) {
            (true, true) => Ordering::Equal,
            (true, false) => Ordering::Greater,
            (false, true) => Ordering::Less,
            (false, false) => match (self.covers_all(), other.covers_all()) {
                (true, true) => Ordering::Equal,
                (true, false) => Ordering::Greater,
                (false, true) => Ordering::Less,
                (false, false) => (u16::from(self.covered) * u16::from(other.total))
                    .cmp(&(u16::from(other.covered) * u16::from(self.total))),
            },
        }
    }
}

/// Scratch cluster for grapheme-level font fallback selection.
#[derive(Default)]
pub struct GraphemeCluster {
    pub chars: Vec<(char, bool, bool)>, // (ch, is_control, contributes_to_shaping)
    pub force_normalize: bool,
    pub presentation: EmojiPresentationStyle,
}

impl GraphemeCluster {
    pub fn populate(&mut self, text: &str, infos: &[CharInfo], char_range: Range<usize>, byte_range: Range<usize>) {
        self.chars.clear();
        self.force_normalize = false;
        let mut dfa = EmojiDFA::new();
        let mut leading_emoji_pres = false;
        for (i, (_, ch)) in text[byte_range].char_indices().enumerate() {
            let info = infos[char_range.start + i];
            if i == 0 {
                leading_emoji_pres = info.is_emoji_presentation();
            }
            dfa.step(info.emoji_cat);
            self.force_normalize |= info.force_normalize();
            self.chars.push((ch, info.is_control(), info.contributes_to_shaping()));
        }
        self.presentation = dfa.presentation_style(leading_emoji_pres);
    }

    #[inline]
    pub fn is_emoji(&self) -> bool {
        self.presentation.is_emoji()
    }

    /// Evaluates font coverage over original, composed (NFC), and decomposed (NFD) forms.
    pub fn coverage(&self, charmap: &Charmap<'_>) -> Coverage {
        let map = |ch: char| charmap.map(ch).is_some_and(|g| g != 0);
        if self.force_normalize && self.chars.len() == 2 {
            if let Some(comp) = compose_canonical(self.chars[0].0, self.chars[1].0) {
                if map(comp) {
                    return Coverage::COMPLETE;
                }
            }
        }
        let mut orig_cov = 0_u8;
        let mut orig_tot = 0_u8;
        for &(ch, is_ctrl, contrib) in &self.chars {
            // Exclude VS15 (U+FE0E) and VS16 (U+FE0F) from font cmap coverage voting.
            if !contrib || is_ctrl || matches!(ch, '\u{FE0E}' | '\u{FE0F}') { continue; }
            orig_tot = orig_tot.saturating_add(1);
            if map(ch) { orig_cov = orig_cov.saturating_add(1); }
        }
        let mut best = Coverage { covered: orig_cov, total: orig_tot, direct: true };
        if best.is_complete() {
            return best;
        }
        // Try pairwise NFC composition (2 -> 1)
        if !self.force_normalize && self.chars.len() == 2 {
            if let Some(comp) = compose_canonical(self.chars[0].0, self.chars[1].0) {
                let c = Coverage { covered: u8::from(map(comp)), total: 1, direct: true };
                if c > best { best = c; }
                if best.is_complete() { return best; }
            }
        }
        // Try pairwise NFD decomposition (1 -> 2) as lower-priority fallback than direct cmap hits.
        if self.chars.len() == 1 {
            if let Decomposed::Expansion(a, b) = decompose_canonical_one(self.chars[0].0) {
                let mut dc = 0_u8;
                let mut dt = 0_u8;
                for ch in [a, b] {
                    let props = rune_unicode::lookup(ch);
                    if contributes_to_shaping(props.general_category(), props.script()) {
                        dt += 1;
                        if map(ch) { dc += 1; }
                    }
                }
                let c = Coverage { covered: dc, total: dt, direct: false };
                if c > best { best = c; }
            }
        }
        best
    }
}

pub use super::face_select::{face_covers_ascii, select_face_for_cluster};
pub(super) use super::face_select::{FaceBucketCache, select_face_for_cluster_cached};

/// Emits a `rune-font`-shaped run into `builder`, splitting multi-grapheme ligatures in both LTR
/// and RTL (cluster `0` owns glyphs; clusters `0..g` share `1/g` advance; `1..g` carry
/// `LIGATURE_CONT`), preserving zero-glyph ignorable runs, applying `letter_spacing` (skipping
/// zero-width format controls) and `word_spacing`, and zeroing newlines.
#[allow(clippy::too_many_arguments)]
pub fn emit_shaped_run(
    builder: &mut ShapedParagraphBuilder,
    text: &str,
    byte_range: Range<usize>,
    char_range: Range<usize>,
    infos: &[CharInfo],
    char_style_indices: &[u32],
    style: &SpanInput<'_>,
    run_style_idx: u32,
    face_id: u32,
    metrics_index: u32,
    units_per_em: f32,
    bidi_level: BidiLevel,
    is_emoji: bool,
    glyph_infos: &[GlyphInfo],
    glyph_positions: &[GlyphPosition],
    normalized_coords: &[F2Dot14],
    char_byte_offsets: &mut Vec<u32>,
) {
    let run_text = &text[byte_range.clone()];
    char_byte_offsets.clear();
    for (rel_b, _) in run_text.char_indices() {
        char_byte_offsets.push((byte_range.start + rel_b) as u32);
    }
    char_byte_offsets.push(byte_range.end as u32);
    let char_len = char_range.len();
    if char_len == 0 { return; }

    let run_idx = builder.runs.len() as u32;
    let (coords_start, coords_len) = builder.push_coords(run_idx, normalized_coords);
    let scale = style.font_size / units_per_em;
    let cluster_start = builder.clusters.len() as u32;
    let glyph_start = builder.glyphs.len() as u32;

    let mut run_advance = 0.0_f32;
    let mut run_multi_span = false;
    emit_shaped_slice(
        builder,
        text,
        char_range.start,
        char_len,
        infos,
        char_style_indices,
        style,
        run_style_idx,
        scale,
        bidi_level.is_rtl(),
        glyph_infos,
        glyph_positions,
        CharBytes::Table(char_byte_offsets),
        &mut run_advance,
        &mut run_multi_span,
    );

    let mut flags = 0_u16;
    if run_multi_span { flags |= RUN_FLAG_HAS_MULTI_SPAN; }
    if is_emoji { flags |= RUN_FLAG_IS_EMOJI; }

    builder.run_style_indices.push(run_style_idx);
    builder.runs.push(ShapedRun {
        byte_start: byte_range.start as u32,
        byte_end: byte_range.end as u32,
        cluster_start,
        cluster_end: builder.clusters.len() as u32,
        glyph_start,
        glyph_end: builder.glyphs.len() as u32,
        face_id,
        span_id: style.span_id,
        font_size: style.font_size,
        advance: run_advance,
        mono_shift_px: style.mono_shift_px,
        metrics_index,
        coords_start,
        coords_len,
        bidi_level,
        synth_bold: style.synth_bold,
        flags,
    });
}

#[derive(Clone, Copy)]
enum CharBytes<'a> { Table(&'a [u32]), Ascii(usize) }

/// Zero-allocation logical group walker emitting one `rune-font`-shaped slice directly into
/// `builder` (shared by [`emit_shaped_run`] and [`emit_segmented_ascii_run`]).
#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn emit_shaped_slice(
    builder: &mut ShapedParagraphBuilder,
    text: &str,
    char_start_abs: usize,
    char_len: usize,
    infos: &[CharInfo],
    char_style_indices: &[u32],
    style: &SpanInput<'_>,
    run_style_idx: u32,
    scale: f32,
    is_rtl: bool,
    glyph_infos: &[GlyphInfo],
    glyph_positions: &[GlyphPosition],
    char_bytes: CharBytes<'_>,
    run_advance: &mut f32,
    run_multi_span: &mut bool,
) {
    let char_byte = |c: usize| match char_bytes { CharBytes::Table(t) => t[c], CharBytes::Ascii(b) => (b + c) as u32 };
    let total_glyphs = glyph_infos.len();
    let next_grapheme = |s: usize, end: usize| -> usize {
        let mut ge = s + 1;
        while ge < end && !infos[char_start_abs + ge].is_grapheme_start() { ge += 1; }
        ge
    };
    let is_ignorable_span = |s: usize, e: usize| -> bool {
        let (b0, b1) = (char_byte(s) as usize, char_byte(e) as usize);
        b0 < b1 && text[b0..b1].chars().all(|c| is_default_ignorable(c) || is_zero_width_format_control(c))
    };
    let mut emit_raw_group = |c_start: usize, c_end: usize, lg_start: usize, lg_end: usize, raw_adv: f32| {
        let mut grapheme_count = 1_usize;
        for c in (c_start + 1)..c_end {
            if infos[char_start_abs + c].is_grapheme_start() {
                grapheme_count += 1;
            }
        }

        let first_info = infos[char_start_abs + c_start];
        let is_newline = first_info.whitespace == Whitespace::Newline;
        let first_byte = char_byte(c_start) as usize;
        let first_ch = text[first_byte..].chars().next().unwrap_or('\0');
        let spacing_extra = if is_newline {
            0.0
        } else {
            let mut extra = 0.0_f32;
            if style.letter_spacing != 0.0
                && !is_zero_width_format_control(first_ch)
                && !(lg_start == lg_end && is_default_ignorable(first_ch))
            {
                extra += style.letter_spacing;
            }
            if style.word_spacing != 0.0 && first_info.whitespace.is_space_or_nbsp() {
                extra += style.word_spacing;
            }
            extra
        };
        let atom_adv = if is_newline { 0.0 } else { raw_adv + spacing_extra };
        *run_advance += atom_adv;

        // Materialize glyphs in visual paint order; apply spacing_extra to the visually-last
        // non-inline glyph so rendered advances match measured breaker widths bit-for-bit.
        let tg_len = lg_end - lg_start;
        let mut inline_glyph: Option<u32> = None;
        let out_g_start = builder.glyphs.len();
        let mut out_g_len = 0_usize;
        if !is_newline && tg_len > 0 {
            let (vis_start, vis_end) = if is_rtl {
                (total_glyphs - lg_end, total_glyphs - lg_start)
            } else {
                (lg_start, lg_end)
            };
            let g0_x = (glyph_positions[vis_start].x_offset as f32) * scale;
            let g0_y = -(glyph_positions[vis_start].y_offset as f32) * scale;
            if tg_len == 1 && g0_x == 0.0 && g0_y == 0.0 {
                builder.has_notdef |= glyph_infos[vis_start].glyph_id == 0;
                inline_glyph = Some(glyph_infos[vis_start].glyph_id);
            } else {
                for vi in vis_start..vis_end {
                    let gi = &glyph_infos[vi];
                    let gp = &glyph_positions[vi];
                    builder.has_notdef |= gi.glyph_id == 0;
                    builder.glyphs.push(Glyph {
                        id: gi.glyph_id,
                        x: (gp.x_offset as f32) * scale,
                        y: -(gp.y_offset as f32) * scale,
                        advance: (gp.x_advance as f32) * scale,
                    });
                }
                out_g_len = tg_len;
                if spacing_extra != 0.0 {
                    builder.glyphs[out_g_start + out_g_len - 1].advance += spacing_extra;
                }
            }
        }

        let mut visible_graphemes = 0_usize;
        if grapheme_count > 1 {
            let mut gs = c_start;
            while gs < c_end {
                let ge = next_grapheme(gs, c_end);
                visible_graphemes += usize::from(!is_ignorable_span(gs, ge));
                gs = ge;
            }
        }
        let has_interior_ignorable =
            grapheme_count > 1 && visible_graphemes > 0 && visible_graphemes < grapheme_count;
        let denom = if has_interior_ignorable { visible_graphemes } else { grapheme_count };
        let per_grapheme = if grapheme_count > 1 { atom_adv / (denom as f32) } else { atom_adv };
        if grapheme_count > 1 {
            builder.ligature_advances.push((builder.clusters.len() as u32, atom_adv));
        }

        let mut gs_c = c_start;
        for gi in 0..grapheme_count {
            let ge_c = next_grapheme(gs_c, c_end);
            let b_start = char_byte(gs_c);
            let full_b_len = char_byte(ge_c) - b_start;
            let cluster_idx = builder.clusters.len() as u32;
            let b_len = if full_b_len < u32::from(u16::MAX) {
                full_b_len as u16
            } else {
                builder.large_cluster_byte_lens.push((cluster_idx, full_b_len));
                u16::MAX
            };
            let info = infos[char_start_abs + gs_c];
            let c_style = if char_style_indices.is_empty() { 0 } else { char_style_indices[char_start_abs + gs_c] };
            if c_style != run_style_idx {
                *run_multi_span = true;
                builder.has_multi_span_cluster = true;
            }
            let c_ch = text[b_start as usize..].chars().next().unwrap_or('\0');
            record_cluster_l1(builder, cluster_idx, info, c_ch);
            let (glyph_data, glyph_len, is_inline) = if gi == 0 && !is_newline {
                if let Some(ig_id) = inline_glyph {
                    (ig_id, 1, true)
                } else if out_g_len < usize::from(u8::MAX) {
                    (out_g_start as u32, out_g_len as u8, false)
                } else {
                    builder.large_cluster_glyph_lens.push((cluster_idx, out_g_len as u32));
                    (out_g_start as u32, u8::MAX, false)
                }
            } else {
                (out_g_start as u32, 0, false)
            };
            let cluster_adv = if has_interior_ignorable && is_ignorable_span(gs_c, ge_c) { 0.0 } else { per_grapheme };
            builder.clusters.push(ShapedCluster::new(
                b_start,
                b_len,
                cluster_adv,
                glyph_data,
                glyph_len,
                is_inline,
                info.whitespace,
                info.is_soft_wrap_before(),
                info.is_word_boundary(),
                gi > 0,
                true,
            ));
            if !char_style_indices.is_empty() {
                builder.cluster_style_indices.push(c_style);
            }
            gs_c = ge_c;
        }
    };

    // Split trailing deleted default-ignorable / zero-width control graphemes (omitted by
    // `rune-font` when unmapped) into standalone zero-glyph, zero-advance, non-ligature clusters
    // so they neither divide the preceding glyph's advance nor record spurious `LIGATURE_CONT`.
    let mut emit_group = |cs: usize, ce: usize, ls: usize, le: usize, adv: f32| {
        if ce - cs <= 1 {
            emit_raw_group(cs, ce, ls, le, adv);
            return;
        }
        let mut core_end = ce;
        while core_end > cs {
            let mut gs = core_end - 1;
            while gs > cs && !infos[char_start_abs + gs].is_grapheme_start() { gs -= 1; }
            if !is_ignorable_span(gs, core_end) { break; }
            if gs == cs {
                if ls == le { core_end = gs; }
                break;
            }
            core_end = gs;
        }
        if core_end > cs { emit_raw_group(cs, core_end, ls, le, adv); }
        let mut s = core_end;
        while s < ce {
            let ge = next_grapheme(s, ce);
            emit_raw_group(s, ge, le, le, 0.0);
            s = ge;
        }
    };

    if total_glyphs == 0 { emit_group(0, char_len, 0, 0, 0.0); return; }

    let mut cur_id = if is_rtl { glyph_infos[total_glyphs - 1].cluster } else { glyph_infos[0].cluster };
    let mut cur_char_start = 0_usize;
    // Emit every complete leading all-ignorable grapheme strictly before the grapheme containing
    // `first_id` (even when `first_id` falls mid-grapheme, e.g. a dropped leading `\u{200C}`).
    let first_id = (cur_id as usize).min(char_len);
    let mut lead_end = 0_usize;
    while lead_end < first_id {
        let ge = next_grapheme(lead_end, char_len);
        if ge > first_id || !is_ignorable_span(lead_end, ge) { break; }
        lead_end = ge;
    }
    if lead_end > 0 {
        emit_group(0, lead_end, 0, 0, 0.0);
        cur_char_start = lead_end;
    }

    let mut pending: Option<(usize, usize, usize, usize, f32)> = None;
    let mut push_raw = |rc_start: usize, rc_end: usize, rg_start: usize, rg_end: usize, rc_adv: f32| {
        if rc_start >= rc_end {
            return;
        }
        let starts_grapheme = rc_start == 0 || infos[char_start_abs + rc_start].is_grapheme_start();
        if !starts_grapheme && let Some(p) = &mut pending && p.3 == rg_start {
            p.1 = rc_end;
            p.3 = rg_end;
            p.4 += rc_adv;
        } else {
            if let Some((cs, ce, ls, le, adv)) = pending.take() {
                emit_group(cs, ce, ls, le, adv);
            }
            pending = Some((rc_start, rc_end, rg_start, rg_end, rc_adv));
        }
    };
    let mut cur_g_start = 0_usize;
    let mut cur_adv = 0.0_f32;
    for idx in 0..total_glyphs {
        let gi_idx = if is_rtl { total_glyphs - 1 - idx } else { idx };
        let gi = &glyph_infos[gi_idx];
        let gp = &glyph_positions[gi_idx];
        if gi.cluster != cur_id {
            let char_end = (gi.cluster as usize).min(char_len);
            push_raw(cur_char_start, char_end, cur_g_start, idx, cur_adv);
            cur_id = gi.cluster;
            cur_char_start = char_end;
            cur_g_start = idx;
            cur_adv = 0.0;
        }
        cur_adv += (gp.x_advance as f32) * scale;
    }
    push_raw(cur_char_start, char_len, cur_g_start, total_glyphs, cur_adv);
    if let Some((cs, ce, ls, le, adv)) = pending {
        emit_group(cs, ce, ls, le, adv);
    }
}

/// Records UAX #9 Rule L1 classification and isolate depth events for one emitted cluster
/// outside the `Whitespace` fast path (shared by `rune-font` and browser platform-font emitters).
#[inline]
pub(super) fn record_cluster_l1(
    builder: &mut ShapedParagraphBuilder,
    cluster_idx: u32,
    info: CharInfo,
    first_ch: char,
) {
    if matches!(info.whitespace, Whitespace::OtherSpaceSeparator | Whitespace::None) {
        if info.is_l1_resettable() {
            builder.l1_resettable_clusters.push(cluster_idx & L1_ENTRY_INDEX_MASK);
        } else if info.is_l1_x9_transparent() {
            builder.l1_resettable_clusters.push((cluster_idx & L1_ENTRY_INDEX_MASK) | L1_ENTRY_X9_BIT);
        }
    }
    match first_ch {
        '\u{2066}' | '\u{2067}' | '\u{2068}' => builder.isolate_events.push((cluster_idx, 1)),
        '\u{2069}' => builder.isolate_events.push((cluster_idx, -1)),
        _ => {}
    }
}

/// Fast single-pass emitter for `rune-font`-verified plain-ASCII LTR runs via [`AsciiShapeTable`].
#[allow(clippy::too_many_arguments)]
pub fn emit_ascii_run(
    builder: &mut ShapedParagraphBuilder,
    text: &str,
    byte_range: Range<usize>,
    char_range: Range<usize>,
    infos: &[CharInfo],
    char_style_indices: &[u32],
    style: &SpanInput<'_>,
    run_style_idx: u32,
    face_id: u32,
    metrics_index: u32,
    units_per_em: f32,
    bidi_level: BidiLevel,
    table: &AsciiShapeTable,
    used_mask: u128,
) {
    let bytes = &text.as_bytes()[byte_range.clone()];
    if bytes.is_empty() { return; }
    let run_idx = builder.runs.len() as u32;
    let (coords_start, coords_len) = builder.push_coords(run_idx, table.normalized_coords());
    let scale = style.font_size / units_per_em;
    builder.has_notdef |= table.has_notdef_for(used_mask);
    let has_kern = table.has_kerning_for_or_punct(used_mask);
    let cluster_start = builder.clusters.len() as u32;
    let glyph_start = builder.glyphs.len() as u32;
    let mut run_advance = 0.0_f32;
    let mut run_multi_span = false;
    let char_len = char_range.len();

    builder.clusters.reserve(char_len);
    if !char_style_indices.is_empty() {
        builder.cluster_style_indices.reserve(char_len);
    }
    if bytes.len() == char_len {
        emit_clean_ascii_slice(
            builder, bytes, 0, bytes.len(), byte_range.start, char_range.start, infos,
            char_style_indices, style, run_style_idx, scale, table, used_mask, has_kern,
            &mut run_advance, &mut run_multi_span,
        );
    } else {
        super::emit_punct::emit_clean_ascii_punct_slice(
            builder, bytes, char_len, byte_range.start, char_range.start, infos, char_style_indices,
            style, run_style_idx, scale, table, used_mask, has_kern, &mut run_advance,
            &mut run_multi_span,
        );
    }

    let flags = if run_multi_span { RUN_FLAG_HAS_MULTI_SPAN } else { 0 };
    builder.run_style_indices.push(run_style_idx);
    builder.runs.push(ShapedRun {
        byte_start: byte_range.start as u32,
        byte_end: byte_range.end as u32,
        cluster_start,
        cluster_end: builder.clusters.len() as u32,
        glyph_start,
        glyph_end: builder.glyphs.len() as u32,
        face_id,
        span_id: style.span_id,
        font_size: style.font_size,
        advance: run_advance,
        mono_shift_px: style.mono_shift_px,
        metrics_index,
        coords_start,
        coords_len,
        bidi_level,
        synth_bold: style.synth_bold,
        flags,
    });
}

#[allow(clippy::too_many_arguments)]
fn emit_clean_ascii_slice(
    builder: &mut ShapedParagraphBuilder,
    bytes: &[u8],
    clean_start: usize,
    clean_end: usize,
    byte_base: usize,
    char_base: usize,
    infos: &[CharInfo],
    char_style_indices: &[u32],
    style: &SpanInput<'_>,
    run_style_idx: u32,
    scale: f32,
    table: &AsciiShapeTable,
    used_mask: u128,
    has_kern: bool,
    run_advance: &mut f32,
    run_multi_span: &mut bool,
) {
    let track_styles = !char_style_indices.is_empty();
    let has_cr = (used_mask & (1_u128 << b'\r')) != 0;
    let has_nl = has_cr || (used_mask & (1_u128 << b'\n')) != 0;
    let bulk_styles = track_styles && !has_cr;
    let (letter_spacing, word_spacing) = (style.letter_spacing, style.word_spacing);
    let (has_ls, has_ws) = (letter_spacing != 0.0, word_spacing != 0.0);
    let sub_infos = &infos[char_base + clean_start..char_base + clean_end];
    let sub_styles = if track_styles { &char_style_indices[char_base + clean_start..char_base + clean_end] } else { &[] };
    let mut adv_acc = *run_advance;
    let mut multi = *run_multi_span || (!track_styles && clean_start < clean_end && run_style_idx != 0);
    if bulk_styles && !multi { multi = sub_styles.iter().any(|&s| s != run_style_idx); }
    let glyph_len = builder.glyphs.len() as u32;
    let (clusters, cluster_styles) = (&mut builder.clusters, &mut builder.cluster_style_indices);
    let mut i = clean_start;
    while i < clean_end {
        let b = bytes[i];
        let info = sub_infos[i - clean_start];
        if track_styles && !bulk_styles {
            let c_style = sub_styles[i - clean_start];
            if !multi && c_style != run_style_idx { multi = true; }
            cluster_styles.push(c_style);
        }
        if has_nl && (b == b'\r' || b == b'\n') {
            let step = if b == b'\r' && i + 1 < clean_end && bytes[i + 1] == b'\n' { 2 } else { 1 };
            clusters.push(ShapedCluster::new(
                (byte_base + i) as u32, step as u16, 0.0, glyph_len, 0, false,
                Whitespace::Newline, info.is_soft_wrap_before(), info.is_word_boundary(), false, true,
            ));
            i += step;
            continue;
        }
        let gid = u32::from(table.glyph_id(b));
        let mut x_adv = table.base_x_advance(b);
        if has_kern && i + 1 < bytes.len() { x_adv += table.pair_delta(b, bytes[i + 1]); }
        let mut extra = 0.0_f32;
        if has_ls { extra += letter_spacing; }
        if has_ws && b == b' ' { extra += word_spacing; }
        let adv = (x_adv as f32) * scale + extra;
        adv_acc += adv;
        clusters.push(ShapedCluster::new(
            (byte_base + i) as u32, 1, adv, gid, 1, true,
            info.whitespace, info.is_soft_wrap_before(), info.is_word_boundary(), false, true,
        ));
        i += 1;
    }
    if bulk_styles { cluster_styles.extend_from_slice(sub_styles); }
    *run_advance = adv_acc;
    if multi { *run_multi_span = true; builder.has_multi_span_cluster = true; }
}

/// Emits a mixed clean+dirty plain-ASCII LTR run, stitching `AsciiShapeTable` clean slices with
/// `rune-font`-shaped dirty spans left-to-right for 0-ULP parity.
#[allow(clippy::too_many_arguments)]
pub fn emit_segmented_ascii_run(
    builder: &mut ShapedParagraphBuilder,
    text: &str,
    byte_range: Range<usize>,
    char_range: Range<usize>,
    infos: &[CharInfo],
    char_style_indices: &[u32],
    style: &SpanInput<'_>,
    run_style_idx: u32,
    face_id: u32,
    metrics_index: u32,
    units_per_em: f32,
    bidi_level: BidiLevel,
    table: &AsciiShapeTable,
    used_mask: u128,
    span_glyphs: &[(u32, u32, u32)],
    glyph_infos: &[GlyphInfo],
    glyph_positions: &[GlyphPosition],
) {
    let bytes = &text.as_bytes()[byte_range.clone()];
    if bytes.is_empty() { return; }
    let run_idx = builder.runs.len() as u32;
    let (coords_start, coords_len) = builder.push_coords(run_idx, table.normalized_coords());
    let scale = style.font_size / units_per_em;
    builder.has_notdef |= table.has_notdef_for(used_mask);
    let has_kern = table.has_kerning_for(used_mask);
    let cluster_start = builder.clusters.len() as u32;
    let glyph_start = builder.glyphs.len() as u32;
    let mut run_advance = 0.0_f32;
    let mut run_multi_span = false;

    builder.clusters.reserve(bytes.len());
    if !char_style_indices.is_empty() {
        builder.cluster_style_indices.reserve(bytes.len());
    }

    let mut cursor = 0_usize;
    let mut glyph_cursor = 0_usize;
    for &(d_start_u32, d_end_u32, g_end_u32) in span_glyphs {
        let (d_start, d_end, g_end) = (d_start_u32 as usize, d_end_u32 as usize, g_end_u32 as usize);
        if cursor < d_start {
            emit_clean_ascii_slice(
                builder, bytes, cursor, d_start, byte_range.start, char_range.start, infos,
                char_style_indices, style, run_style_idx, scale, table, used_mask, has_kern,
                &mut run_advance, &mut run_multi_span,
            );
        }
        emit_shaped_slice(
            builder,
            text,
            char_range.start + d_start,
            d_end - d_start,
            infos,
            char_style_indices,
            style,
            run_style_idx,
            scale,
            false,
            &glyph_infos[glyph_cursor..g_end],
            &glyph_positions[glyph_cursor..g_end],
            CharBytes::Ascii(byte_range.start + d_start),
            &mut run_advance,
            &mut run_multi_span,
        );
        cursor = d_end;
        glyph_cursor = g_end;
    }
    if cursor < bytes.len() {
        emit_clean_ascii_slice(
            builder, bytes, cursor, bytes.len(), byte_range.start, char_range.start, infos,
            char_style_indices, style, run_style_idx, scale, table, used_mask, has_kern,
            &mut run_advance, &mut run_multi_span,
        );
    }

    let flags = if run_multi_span { RUN_FLAG_HAS_MULTI_SPAN } else { 0 };
    builder.run_style_indices.push(run_style_idx);
    builder.runs.push(ShapedRun {
        byte_start: byte_range.start as u32,
        byte_end: byte_range.end as u32,
        cluster_start,
        cluster_end: builder.clusters.len() as u32,
        glyph_start,
        glyph_end: builder.glyphs.len() as u32,
        face_id,
        span_id: style.span_id,
        font_size: style.font_size,
        advance: run_advance,
        mono_shift_px: style.mono_shift_px,
        metrics_index,
        coords_start,
        coords_len,
        bidi_level,
        synth_bold: style.synth_bold,
        flags,
    });
}
