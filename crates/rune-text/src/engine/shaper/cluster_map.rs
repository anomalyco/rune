//! Grapheme-cluster font fallback selector (`icu_normalizer` NFC/NFD + UTS #51 presentation)
//! over `&[FamilyId]` ([`FontCollection`]) and `harfrust` → [`ShapedCluster`] emitter.

#![forbid(unsafe_code)]

use std::cmp::Ordering;
use std::ops::Range;

use icu_normalizer::properties::{
    CanonicalCompositionBorrowed, CanonicalDecompositionBorrowed, Decomposed,
};

use crate::fonts::collection::{Charmap, FaceInfo, FamilyId, FontCollection};
use crate::fonts::locale::{
    Attributes, FallbackKey, GenericFamily, Language, Script, Synthesis,
};

use super::super::analyze::CharInfo;
use super::super::ascii_table::{ASCII_START, AsciiShapeTable};
use super::super::shaped::{Glyph, L1_ENTRY_INDEX_MASK, L1_ENTRY_X9_BIT, RUN_FLAG_HAS_MULTI_SPAN, RUN_FLAG_IS_EMOJI, ShapedCluster, ShapedFace, ShapedParagraphBuilder, ShapedRun};
use super::super::spans::SpanInput;
use super::super::unicode::{
    EmojiDFA, EmojiPresentationStyle, UnicodeData, Whitespace, contributes_to_shaping,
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
            if let Some(comp) = CanonicalCompositionBorrowed::new().compose(self.chars[0].0, self.chars[1].0) {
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
            if let Some(comp) = CanonicalCompositionBorrowed::new().compose(self.chars[0].0, self.chars[1].0) {
                let c = Coverage { covered: u8::from(map(comp)), total: 1, direct: true };
                if c > best { best = c; }
                if best.is_complete() { return best; }
            }
        }
        // Try pairwise NFD decomposition (1 -> 2) as lower-priority fallback than direct cmap hits.
        if self.chars.len() == 1 {
            if let Decomposed::Expansion(a, b) = CanonicalDecompositionBorrowed::new().decompose(self.chars[0].0) {
                let data = UnicodeData::new();
                let mut dc = 0_u8;
                let mut dt = 0_u8;
                for ch in [a, b] {
                    if contributes_to_shaping(data.general_category(ch), data.script(ch)) {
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

/// Selects the best face from `collection` for `cluster` across `families`, script fallbacks,
/// emoji generic fallback (when `cluster.is_emoji()`), and last-resort generic families.
pub fn select_face_for_cluster(
    collection: &FontCollection,
    families: &[FamilyId],
    attrs: Attributes,
    script: Script,
    language: Option<Language>,
    cluster: &GraphemeCluster,
    family_buf: &mut Vec<FamilyId>,
) -> Option<SelectedFace> {
    family_buf.clear();
    family_buf.extend_from_slice(families);
    if cluster.is_emoji() {
        for id in collection.generic_families(GenericFamily::Emoji) {
            if !family_buf.contains(&id) { family_buf.push(id); }
        }
    }
    let fb_key = FallbackKey::new(script, language.as_ref());
    for id in collection.fallback_families(fb_key) {
        if !family_buf.contains(&id) { family_buf.push(id); }
    }
    if !fb_key.is_default() {
        for id in collection.fallback_families(FallbackKey::new(script, None)) {
            if !family_buf.contains(&id) { family_buf.push(id); }
        }
    }

    let mut best: Option<(SelectedFace, Coverage)> = None;
    let try_families = |ids: &[FamilyId], best: &mut Option<(SelectedFace, Coverage)>| -> bool {
        for &fid in ids {
            for face in collection.matching_faces(fid, attrs) {
                let Some(cm) = face.charmap_index().charmap(face.blob().data()) else { continue };
                let cov = cluster.coverage(&cm);
                let better = match best {
                    None => true,
                    Some((_, bc)) => cov > *bc,
                };
                if better {
                    let synth = face.synthesis(attrs.width, attrs.style, attrs.weight);
                    *best = Some((
                        SelectedFace { family: Some(fid), face, synthesis: synth, is_emoji: cluster.is_emoji() },
                        cov,
                    ));
                    if cov.is_complete() { return true; }
                }
            }
        }
        false
    };

    if try_families(family_buf, &mut best) {
        return best.map(|(f, _)| f);
    }
    if best.is_none() {
        for generic in [GenericFamily::SansSerif, GenericFamily::Serif, GenericFamily::Monospace] {
            let gids = collection.generic_families(generic);
            if try_families(&gids, &mut best) { break; }
            if best.is_some() { break; }
        }
    }
    if best.is_none() {
        let all = collection.family_ids();
        let _ = try_families(&all, &mut best);
    }
    best.map(|(f, _)| f)
}

/// Checks if a single face covers every printable ASCII byte in `used_mask`.
pub fn face_covers_ascii(face: &FaceInfo, used_mask: u128) -> bool {
    let Some(cm) = face.charmap_index().charmap(face.blob().data()) else { return false };
    for b in ASCII_START..=0x7E_u8 {
        if (used_mask & (1_u128 << b)) != 0 && cm.map(u32::from(b)).is_none_or(|g| g == 0) {
            return false;
        }
    }
    true
}

/// Emits a `harfrust`-shaped run into `builder`, splitting multi-grapheme ligatures in both LTR
/// and RTL (cluster `0` owns glyphs; clusters `0..g` share `1/g` advance; `1..g` carry
/// `LIGATURE_CONT`), preserving zero-glyph ignorable runs, applying `letter_spacing` (skipping
/// zero-width format controls) and `word_spacing`, and zeroing newlines.
#[allow(clippy::too_many_arguments)]
pub fn emit_harfrust_run(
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
    glyph_infos: &[harfrust::GlyphInfo],
    glyph_positions: &[harfrust::GlyphPosition],
    normalized_coords: &[harfrust::NormalizedCoord],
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

    // Collect HarfRust clusters in logical order into a temporary glyph scratch, then merge
    // adjacent HarfRust clusters that lie inside the same UAX #29 grapheme (e.g. CRLF or
    // base + combining mark) before emitting final inline/out-of-line glyphs.
    let is_rtl = bidi_level.is_rtl();
    let total_glyphs = glyph_infos.len();
    let mut temp_glyphs: Vec<Glyph> = Vec::with_capacity(total_glyphs);
    let mut raw_clusters: Vec<(usize, usize, usize, usize, f32)> = Vec::new();

    if total_glyphs == 0 {
        raw_clusters.push((0, char_len, 0, 0, 0.0));
    } else {
        let mut cur_id = if is_rtl { glyph_infos[total_glyphs - 1].cluster } else { glyph_infos[0].cluster };
        let mut cur_char_start = 0_usize;
        let mut cur_g_start = 0_usize;
        let mut cur_adv = 0.0_f32;
        for idx in 0..total_glyphs {
            let gi_idx = if is_rtl { total_glyphs - 1 - idx } else { idx };
            let gi = &glyph_infos[gi_idx];
            let gp = &glyph_positions[gi_idx];
            if gi.cluster != cur_id {
                let char_end = (gi.cluster as usize).min(char_len);
                let g_len = temp_glyphs.len() - cur_g_start;
                raw_clusters.push((cur_char_start, char_end, cur_g_start, g_len, cur_adv));
                cur_id = gi.cluster;
                cur_char_start = char_end;
                cur_g_start = temp_glyphs.len();
                cur_adv = 0.0;
            }
            let glyph = Glyph {
                id: gi.glyph_id,
                x: (gp.x_offset as f32) * scale,
                y: -(gp.y_offset as f32) * scale,
                advance: (gp.x_advance as f32) * scale,
            };
            cur_adv += glyph.advance;
            temp_glyphs.push(glyph);
        }
        let g_len = temp_glyphs.len() - cur_g_start;
        raw_clusters.push((cur_char_start, char_len, cur_g_start, g_len, cur_adv));
    }

    // Merge HarfRust clusters within the same UAX #29 grapheme (guarantees CRLF = 1 cluster
    // and base + combining marks never split under emergency wrapping).
    let mut merged: Vec<(usize, usize, usize, usize, f32)> = Vec::with_capacity(raw_clusters.len());
    for (c_start, c_end, g_start, g_len, adv) in raw_clusters {
        if c_start >= c_end { continue; }
        let starts_grapheme = c_start == 0 || infos[char_range.start + c_start].is_grapheme_start();
        if !starts_grapheme && let Some(prev) = merged.last_mut() {
            prev.1 = c_end;
            prev.3 += g_len;
            prev.4 += adv;
        } else {
            merged.push((c_start, c_end, g_start, g_len, adv));
        }
    }

    let mut run_advance = 0.0_f32;
    let mut run_multi_span = false;

    for (c_start, c_end, tg_start, tg_len, raw_adv) in merged {
        let mut g_bounds: Vec<usize> = Vec::new();
        g_bounds.push(c_start);
        for c in (c_start + 1)..c_end {
            if infos[char_range.start + c].is_grapheme_start() {
                g_bounds.push(c);
            }
        }
        g_bounds.push(c_end);
        let grapheme_count = g_bounds.len() - 1;

        let first_info = infos[char_range.start + c_start];
        let is_newline = first_info.whitespace == Whitespace::Newline;
        let first_byte = char_byte_offsets[c_start] as usize;
        let first_ch = text[first_byte..].chars().next().unwrap_or('\0');
        let spacing_extra = if is_newline {
            0.0
        } else {
            let mut extra = 0.0_f32;
            if style.letter_spacing != 0.0 && !is_zero_width_format_control(first_ch) {
                extra += style.letter_spacing;
            }
            if style.word_spacing != 0.0 && first_info.whitespace.is_space_or_nbsp() {
                extra += style.word_spacing;
            }
            extra
        };
        let atom_adv = if is_newline { 0.0 } else { raw_adv + spacing_extra };
        run_advance += atom_adv;

        // Materialize glyphs in visual paint order; apply spacing_extra to the visually-last
        // non-inline glyph so rendered advances match measured breaker widths bit-for-bit.
        let mut inline_glyph: Option<Glyph> = None;
        let out_g_start = builder.glyphs.len();
        let mut out_g_len = 0_usize;
        if !is_newline && tg_len > 0 {
            if tg_len == 1 && temp_glyphs[tg_start].x == 0.0 && temp_glyphs[tg_start].y == 0.0 {
                inline_glyph = Some(temp_glyphs[tg_start]);
            } else {
                if is_rtl {
                    for g in temp_glyphs[tg_start..tg_start + tg_len].iter().rev() {
                        builder.glyphs.push(*g);
                    }
                } else {
                    builder.glyphs.extend_from_slice(&temp_glyphs[tg_start..tg_start + tg_len]);
                }
                out_g_len = tg_len;
                if spacing_extra != 0.0 {
                    builder.glyphs[out_g_start + out_g_len - 1].advance += spacing_extra;
                }
            }
        }

        let per_grapheme = if grapheme_count > 1 { atom_adv / (grapheme_count as f32) } else { atom_adv };
        if grapheme_count > 1 {
            builder.ligature_advances.push((builder.clusters.len() as u32, atom_adv));
        }

        for gi in 0..grapheme_count {
            let gs_c = g_bounds[gi];
            let ge_c = g_bounds[gi + 1];
            let b_start = char_byte_offsets[gs_c];
            let full_b_len = char_byte_offsets[ge_c] - b_start;
            let cluster_idx = builder.clusters.len() as u32;
            let b_len = if full_b_len < u32::from(u16::MAX) {
                full_b_len as u16
            } else {
                builder.large_cluster_byte_lens.push((cluster_idx, full_b_len));
                u16::MAX
            };
            let info = infos[char_range.start + gs_c];
            let c_style = char_style_indices[char_range.start + gs_c];
            if c_style != run_style_idx {
                run_multi_span = true;
                builder.has_multi_span_cluster = true;
            }
            let c_ch = text[b_start as usize..].chars().next().unwrap_or('\0');
            record_cluster_l1(builder, cluster_idx, info, c_ch);
            let (glyph_data, glyph_len, is_inline) = if gi == 0 && !is_newline {
                if let Some(ig) = inline_glyph {
                    (ig.id, 1, true)
                } else if out_g_len < usize::from(u8::MAX) {
                    (out_g_start as u32, out_g_len as u8, false)
                } else {
                    builder.large_cluster_glyph_lens.push((cluster_idx, out_g_len as u32));
                    (out_g_start as u32, u8::MAX, false)
                }
            } else {
                (out_g_start as u32, 0, false)
            };
            builder.clusters.push(ShapedCluster::new(
                b_start,
                b_len,
                per_grapheme,
                glyph_data,
                glyph_len,
                is_inline,
                info.whitespace,
                info.is_soft_wrap_before(),
                info.is_word_boundary(),
                gi > 0,
                true,
            ));
            builder.cluster_style_indices.push(c_style);
        }
    }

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

/// Records UAX #9 Rule L1 classification and isolate depth events for one emitted cluster
/// outside the `Whitespace` fast path (shared by HarfRust and browser platform-font emitters).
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

/// Fast single-pass emitter for HarfRust-verified plain-ASCII LTR runs via [`AsciiShapeTable`].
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
    let has_kern = table.has_kerning_for(used_mask);
    let cluster_start = builder.clusters.len() as u32;
    let glyph_start = builder.glyphs.len() as u32;
    let mut run_advance = 0.0_f32;
    let mut run_multi_span = false;

    builder.clusters.reserve(bytes.len());
    builder.cluster_style_indices.reserve(bytes.len());

    let mut i = 0_usize;
    while i < bytes.len() {
        let b = bytes[i];
        let info = infos[char_range.start + i];
        let c_style = char_style_indices[char_range.start + i];
        if c_style != run_style_idx {
            run_multi_span = true;
            builder.has_multi_span_cluster = true;
        }
        if b == b'\r' && bytes.get(i + 1) == Some(&b'\n') {
            builder.clusters.push(ShapedCluster::new(
                (byte_range.start + i) as u32, 2, 0.0, glyph_start, 0, false,
                Whitespace::Newline, info.is_soft_wrap_before(), info.is_word_boundary(), false, true,
            ));
            builder.cluster_style_indices.push(c_style);
            i += 2;
            continue;
        }
        if b == b'\r' || b == b'\n' {
            builder.clusters.push(ShapedCluster::new(
                (byte_range.start + i) as u32, 1, 0.0, glyph_start, 0, false,
                Whitespace::Newline, info.is_soft_wrap_before(), info.is_word_boundary(), false, true,
            ));
            builder.cluster_style_indices.push(c_style);
            i += 1;
            continue;
        }
        let gid = u32::from(table.glyph_id(b));
        let mut x_adv = table.base_x_advance(b);
        if has_kern && i + 1 < bytes.len() {
            x_adv += table.pair_delta(b, bytes[i + 1]);
        }
        let mut adv = (x_adv as f32) * scale;
        if style.letter_spacing != 0.0 {
            adv += style.letter_spacing;
        }
        if style.word_spacing != 0.0 && b == b' ' {
            adv += style.word_spacing;
        }
        run_advance += adv;
        builder.clusters.push(ShapedCluster::new(
            (byte_range.start + i) as u32, 1, adv, gid, 1, true,
            info.whitespace, info.is_soft_wrap_before(), info.is_word_boundary(), false, true,
        ));
        builder.cluster_style_indices.push(c_style);
        i += 1;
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