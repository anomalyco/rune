//! Single-pass cluster emitter for `rune-font`-verified plain-ASCII + UI punctuation LTR runs.

#![forbid(unsafe_code)]

use super::super::analyze::{Analysis, CharInfo, FF_SOFT_WRAP, FF_WORD_BOUNDARY};
use super::super::ascii_table::{
    ASCII_COUNT, ASCII_START, AsciiShapeTable, PUNCT_BIT_BASE, PUNCT_CHARS, PUNCT_VIRTUAL_MASK,
    UI_PUNCT_COUNT, UiPunctTable, decode_punct_at, is_format_ignorable_punct, punct_tok,
};
use super::super::shaped::{
    L1_ENTRY_INDEX_MASK, L1_ENTRY_X9_BIT, ShapedCluster, ShapedParagraphBuilder,
};
use super::super::spans::{SpanInput, StyleRun};
use super::super::unicode::Whitespace;

/// Per-character boundary flags read by the ASCII/punct emitters (`CharInfo` or compact `u8`).
pub(super) trait FlagEntry: Copy {
    fn is_sw(self) -> bool;
    fn is_wb(self) -> bool;
}
impl FlagEntry for CharInfo {
    #[inline(always)] fn is_sw(self) -> bool { self.is_soft_wrap_before() }
    #[inline(always)] fn is_wb(self) -> bool { self.is_word_boundary() }
}
impl FlagEntry for u8 {
    #[inline(always)] fn is_sw(self) -> bool { (self & FF_SOFT_WRAP) != 0 }
    #[inline(always)] fn is_wb(self) -> bool { (self & FF_WORD_BOUNDARY) != 0 }
}

#[derive(Clone, Copy)]
pub(super) enum CharFlags<'a> { Info(&'a [CharInfo]), Compact(&'a [u8]) }

#[inline(always)]
pub(super) fn char_flags(analysis: &Analysis) -> CharFlags<'_> {
    if analysis.fast_flags.is_empty() { CharFlags::Info(&analysis.info) } else { CharFlags::Compact(&analysis.fast_flags) }
}

/// Source of per-character style indices for an emitted ASCII/punct run.
#[derive(Clone, Copy)]
pub(super) enum RunStyles<'a> {
    /// Legacy empty `char_style_indices` sentinel: every character belongs to style `0`.
    DefaultZero,
    /// Lazy multi-style single-style run: every character belongs to `run_style_idx`.
    Uniform,
    /// Full paragraph-indexed per-character style slice.
    Slice(&'a [u32]),
    /// Contiguous `StyleRun` slice covering the merged multi-style run (no `char_style_indices` fill).
    Runs(&'a [StyleRun]),
}
impl<'a> RunStyles<'a> {
    #[inline(always)]
    pub(super) const fn from_slice(s: &'a [u32]) -> Self {
        if s.is_empty() { Self::DefaultZero } else { Self::Slice(s) }
    }
}

const SLOT_NNBSP: usize = 10;
const SLOT_ZWSP: usize = 11;
const SLOT_LRI: usize = 12;
const SLOT_PDI: usize = 13;

#[inline(always)]
const fn punct_utf8_len(slot: usize) -> usize { if slot == 0 || slot == 2 { 2 } else { 3 } }

#[inline(always)]
const fn punct_whitespace(slot: usize) -> Whitespace {
    if slot == SLOT_NNBSP { Whitespace::OtherSpaceSeparator } else { Whitespace::None }
}

#[inline(always)]
fn record_punct_l1(builder: &mut ShapedParagraphBuilder, slot: usize) {
    if slot > SLOT_NNBSP {
        let idx = builder.clusters.len() as u32;
        let masked = idx & L1_ENTRY_INDEX_MASK;
        match slot {
            SLOT_ZWSP => builder.l1_resettable_clusters.push(masked | L1_ENTRY_X9_BIT),
            SLOT_LRI => { builder.l1_resettable_clusters.push(masked); builder.isolate_events.push((idx, 1)); }
            SLOT_PDI => { builder.l1_resettable_clusters.push(masked); builder.isolate_events.push((idx, -1)); }
            _ => {}
        }
    }
}

/// Base `ShapedCluster::flags` for a printable inline single-glyph ASCII grapheme start.
const ASCII_CLUSTER_BASE_FLAGS: u16 = (1 << 3) | (1 << 7) | (1 << 8);

const _: () = {
    assert!(PUNCT_CHARS.len() == 14 && UI_PUNCT_COUNT == SLOT_NNBSP);
    assert!(PUNCT_CHARS[SLOT_NNBSP] == '\u{202F}' && PUNCT_CHARS[SLOT_ZWSP] == '\u{200B}');
    assert!(PUNCT_CHARS[SLOT_LRI] == '\u{2066}' && PUNCT_CHARS[SLOT_PDI] == '\u{2069}');
    let mut i = 0;
    while i < PUNCT_CHARS.len() { assert!(PUNCT_CHARS[i].len_utf8() == punct_utf8_len(i)); i += 1; }
    assert!(ShapedCluster::new(0, 1, 0.0, 0, 1, true, Whitespace::None, false, false, false, true).flags == ASCII_CLUSTER_BASE_FLAGS);
    assert!(ShapedCluster::new(0, 1, 0.0, 0, 1, true, Whitespace::Space, false, false, false, true).flags == ASCII_CLUSTER_BASE_FLAGS | 1);
    assert!(ShapedCluster::new(0, 1, 0.0, 0, 1, true, Whitespace::None, true, false, false, true).flags == ASCII_CLUSTER_BASE_FLAGS | (1 << 4));
    assert!(ShapedCluster::new(0, 1, 0.0, 0, 1, true, Whitespace::None, false, true, false, true).flags == ASCII_CLUSTER_BASE_FLAGS | (1 << 5));
};

#[inline(always)]
fn ascii_cluster<F: FlagEntry>(byte_start: u32, advance: f32, gid: u16, b: u8, info: F) -> ShapedCluster {
    let flags = ASCII_CLUSTER_BASE_FLAGS
        | u16::from(b == b' ')
        | (u16::from(info.is_sw()) << 4)
        | (u16::from(info.is_wb()) << 5);
    ShapedCluster { byte_start, advance, glyph_data: u32::from(gid), flags, byte_len: 1 }
}

#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
fn pair_delta_ascii(
    table: &AsciiShapeTable,
    kern_dense: Option<&[i16; ASCII_COUNT * ASCII_COUNT]>,
    b1: u8,
    b2: u8,
) -> i32 {
    if let Some(dense) = kern_dense {
        let s1 = usize::from(b1.wrapping_sub(ASCII_START));
        let s2 = usize::from(b2.wrapping_sub(ASCII_START));
        if s1 < ASCII_COUNT && s2 < ASCII_COUNT {
            return i32::from(dense[s1 * ASCII_COUNT + s2]);
        }
        return 0;
    }
    table.pair_delta(b1, b2)
}

#[inline(always)]
fn pair_delta_punct(
    table: &AsciiShapeTable,
    kern_dense: Option<&[i16; ASCII_COUNT * ASCII_COUNT]>,
    punct: &UiPunctTable,
    t1: u8,
    t2: u8,
) -> i32 {
    if t1 >= ASCII_START && t2 >= ASCII_START {
        pair_delta_ascii(table, kern_dense, t1, t2)
    } else if t1 >= PUNCT_BIT_BASE && t2 >= PUNCT_BIT_BASE {
        punct.pair_delta(t1, t2)
    } else {
        0
    }
}

#[inline]
fn style_at(run_styles: RunStyles<'_>, char_idx: usize, run_style_idx: u32, cur: &mut usize) -> u32 {
    match run_styles {
        RunStyles::DefaultZero => 0,
        RunStyles::Uniform => run_style_idx,
        RunStyles::Slice(all) => all[char_idx],
        RunStyles::Runs(runs) => {
            while *cur + 1 < runs.len() && runs[*cur].char_range.end <= char_idx { *cur += 1; }
            runs[*cur].style_index
        }
    }
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn sync_bulk_cluster_styles(
    builder: &mut ShapedParagraphBuilder,
    run_styles: RunStyles<'_>,
    c_start: usize,
    c_end: usize,
    run_style_idx: u32,
    bulk_styles: bool,
    single_style: bool,
    multi: &mut bool,
) {
    if !bulk_styles { return; }
    match run_styles {
        RunStyles::DefaultZero => {}
        RunStyles::Uniform => {
            if *multi || builder.has_multi_span_cluster {
                if !builder.has_multi_span_cluster { builder.enable_cluster_styles(builder.clusters.len(), run_style_idx); }
                let new_len = builder.cluster_style_indices.len() + (c_end - c_start);
                builder.cluster_style_indices.resize(new_len, run_style_idx);
            }
        }
        RunStyles::Slice(all) => {
            let sub = &all[c_start..c_end];
            if single_style { debug_assert!(sub.iter().all(|&s| s == run_style_idx)); }
            else if !*multi { *multi = sub.iter().any(|&s| s != run_style_idx); }
            if *multi || builder.has_multi_span_cluster {
                if !builder.has_multi_span_cluster { builder.enable_cluster_styles(builder.clusters.len(), run_style_idx); }
                if single_style {
                    let new_len = builder.cluster_style_indices.len() + sub.len();
                    builder.cluster_style_indices.resize(new_len, run_style_idx);
                } else {
                    builder.cluster_style_indices.extend_from_slice(sub);
                }
            }
        }
        RunStyles::Runs(runs) => {
            if !*multi {
                *multi = runs.iter().any(|sr| sr.char_range.start < c_end && sr.char_range.end > c_start && sr.style_index != run_style_idx);
            }
            if *multi || builder.has_multi_span_cluster {
                if !builder.has_multi_span_cluster { builder.enable_cluster_styles(builder.clusters.len(), run_style_idx); }
                for sr in runs {
                    let (lo, hi) = (sr.char_range.start.max(c_start), sr.char_range.end.min(c_end));
                    if lo < hi {
                        let new_len = builder.cluster_style_indices.len() + (hi - lo);
                        builder.cluster_style_indices.resize(new_len, sr.style_index);
                    }
                }
            }
        }
    }
}

/// Emits a maximal printable ASCII (`0x20..=0x7E`) slice with zero extra spacing via `Vec::extend`
/// over a `TrustedLen` iterator, accumulating `run_advance` left-to-right for 0-ULP parity.
#[allow(clippy::too_many_arguments)]
#[inline]
pub(super) fn emit_printable_ascii_fast<F: FlagEntry>(
    clusters: &mut Vec<ShapedCluster>,
    sub_bytes: &[u8],
    sub_infos: &[F],
    byte_base: usize,
    scale: f32,
    table: &AsciiShapeTable,
    has_kern: bool,
    tail_byte: Option<u8>,
    run_advance: &mut f32,
) {
    let n = sub_bytes.len();
    if n == 0 {
        return;
    }
    let sub_infos = &sub_infos[..n];
    let (gids, advs, kern_dense) = table.ascii_arrays();
    let mut adv_acc = *run_advance;
    let base_u32 = byte_base as u32;
    if !has_kern {
        clusters.extend(
            sub_bytes
                .iter()
                .zip(sub_infos)
                .enumerate()
                .map(|(i, (&b, &info))| {
                    let s = usize::from(b.wrapping_sub(ASCII_START));
                    assert!(s < ASCII_COUNT);
                    let adv = (advs[s] as f32) * scale;
                    adv_acc += adv;
                    ascii_cluster(base_u32 + i as u32, adv, gids[s], b, info)
                }),
        );
    } else if let Some(dense) = kern_dense {
        let last = n - 1;
        let mut s = usize::from(sub_bytes[0].wrapping_sub(ASCII_START));
        assert!(s < ASCII_COUNT);
        if last > 0 {
            clusters.extend(
                sub_bytes[..last]
                    .iter()
                    .zip(&sub_bytes[1..])
                    .zip(&sub_infos[..last])
                    .enumerate()
                    .map(|(i, ((&b, &nb), &info))| {
                        let ns = usize::from(nb.wrapping_sub(ASCII_START));
                        assert!(ns < ASCII_COUNT);
                        let x_adv = advs[s] + i32::from(dense[s * ASCII_COUNT + ns]);
                        let gid = gids[s];
                        s = ns;
                        let adv = (x_adv as f32) * scale;
                        adv_acc += adv;
                        ascii_cluster(base_u32 + i as u32, adv, gid, b, info)
                    }),
            );
        }
        let b = sub_bytes[last];
        let mut x_adv = advs[s];
        if let Some(nb) = tail_byte {
            let ns = usize::from(nb.wrapping_sub(ASCII_START));
            if ns < ASCII_COUNT {
                x_adv += i32::from(dense[s * ASCII_COUNT + ns]);
            }
        }
        let adv = (x_adv as f32) * scale;
        adv_acc += adv;
        clusters.push(ascii_cluster(
            base_u32 + last as u32,
            adv,
            gids[s],
            b,
            sub_infos[last],
        ));
    } else {
        let last = n - 1;
        clusters.extend(
            sub_bytes
                .iter()
                .zip(sub_infos)
                .enumerate()
                .map(|(i, (&b, &info))| {
                    let s = usize::from(b.wrapping_sub(ASCII_START));
                    assert!(s < ASCII_COUNT);
                    let mut x_adv = advs[s];
                    if let Some(nb) = if i < last {
                        Some(sub_bytes[i + 1])
                    } else {
                        tail_byte
                    } {
                        x_adv += table.pair_delta(b, nb);
                    }
                    let adv = (x_adv as f32) * scale;
                    adv_acc += adv;
                    ascii_cluster(base_u32 + i as u32, adv, gids[s], b, info)
                }),
        );
    }
    *run_advance = adv_acc;
}

#[allow(clippy::too_many_arguments)]
pub(super) fn emit_clean_ascii_slice<F: FlagEntry>(
    builder: &mut ShapedParagraphBuilder,
    bytes: &[u8],
    clean_start: usize,
    clean_end: usize,
    byte_base: usize,
    char_base: usize,
    infos: &[F],
    run_styles: RunStyles<'_>,
    style: &SpanInput<'_>,
    run_style_idx: u32,
    single_style: bool,
    scale: f32,
    table: &AsciiShapeTable,
    used_mask: u128,
    has_kern: bool,
    run_advance: &mut f32,
    run_multi_span: &mut bool,
) {
    let track_styles = !matches!(run_styles, RunStyles::DefaultZero);
    let has_cr = (used_mask & (1_u128 << b'\r')) != 0;
    let has_nl = has_cr || (used_mask & (1_u128 << b'\n')) != 0;
    let bulk_styles = track_styles && !has_cr;
    let (letter_spacing, word_spacing) = (style.letter_spacing, style.word_spacing);
    let (has_ls, has_ws) = (letter_spacing != 0.0, word_spacing != 0.0);
    let (c_start, c_end) = (char_base + clean_start, char_base + clean_end);
    let sub_infos = &infos[c_start..c_end];
    let mut adv_acc = *run_advance;
    let mut multi =
        *run_multi_span || (!track_styles && clean_start < clean_end && run_style_idx != 0);
    sync_bulk_cluster_styles(builder, run_styles, c_start, c_end, run_style_idx, bulk_styles, single_style, &mut multi);
    if !has_nl && !has_ls && !has_ws && scale > 0.0 {
        emit_printable_ascii_fast(
            &mut builder.clusters,
            &bytes[clean_start..clean_end],
            sub_infos,
            byte_base + clean_start,
            scale,
            table,
            has_kern,
            bytes.get(clean_end).copied(),
            &mut adv_acc,
        );
        *run_advance = adv_acc;
        if multi {
            *run_multi_span = true;
            builder.has_multi_span_cluster = true;
        }
        return;
    }
    let (gids, advs, kern_dense) = table.ascii_arrays();
    let glyph_len = builder.glyphs.len() as u32;
    let (mut i, mut sr_cur) = (clean_start, 0_usize);
    while i < clean_end {
        let b = bytes[i];
        let info = sub_infos[i - clean_start];
        if track_styles && !bulk_styles {
            let cs = style_at(run_styles, char_base + i, run_style_idx, &mut sr_cur);
            builder.push_cluster_style(true, builder.clusters.len(), run_style_idx, cs, &mut multi);
        }
        if has_nl && (b == b'\r' || b == b'\n') {
            let step = if b == b'\r' && i + 1 < clean_end && bytes[i + 1] == b'\n' { 2 } else { 1 };
            builder.clusters.push(ShapedCluster::new(
                (byte_base + i) as u32, step as u16, 0.0, glyph_len, 0, false,
                Whitespace::Newline, info.is_sw(), info.is_wb(), false, true,
            ));
            i += step;
            continue;
        }
        let s = usize::from(b - ASCII_START);
        let mut x_adv = advs[s];
        if has_kern && i + 1 < bytes.len() { x_adv += pair_delta_ascii(table, kern_dense, b, bytes[i + 1]); }
        let mut extra = 0.0_f32;
        if has_ls { extra += letter_spacing; }
        if has_ws && b == b' ' { extra += word_spacing; }
        let adv = (x_adv as f32) * scale + extra;
        adv_acc += adv;
        let ws = if b == b' ' { Whitespace::Space } else { Whitespace::None };
        builder.clusters.push(ShapedCluster::new(
            (byte_base + i) as u32, 1, adv, u32::from(gids[s]), 1, true, ws, info.is_sw(), info.is_wb(), false, true,
        ));
        i += 1;
    }
    *run_advance = adv_acc;
    if multi {
        *run_multi_span = true;
        builder.has_multi_span_cluster = true;
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn emit_clean_ascii_punct_slice<F: FlagEntry>(
    builder: &mut ShapedParagraphBuilder,
    bytes: &[u8],
    char_len: usize,
    byte_base: usize,
    char_base: usize,
    infos: &[F],
    run_styles: RunStyles<'_>,
    style: &SpanInput<'_>,
    run_style_idx: u32,
    single_style: bool,
    scale: f32,
    table: &AsciiShapeTable,
    punct: &UiPunctTable,
    used_mask: u128,
    has_kern: bool,
    run_advance: &mut f32,
    run_multi_span: &mut bool,
) {
    let track_styles = !matches!(run_styles, RunStyles::DefaultZero);
    let has_cr = (used_mask & (1_u128 << b'\r')) != 0;
    let has_nl = has_cr || (used_mask & (1_u128 << b'\n')) != 0;
    let bulk_styles = track_styles && !has_cr;
    let (letter_spacing, word_spacing) = (style.letter_spacing, style.word_spacing);
    let (has_ls, has_ws) = (letter_spacing != 0.0, word_spacing != 0.0);
    let can_fast_ascii = !has_nl && !has_ls && !has_ws && scale > 0.0;
    let hidden_ign_mask = punct.hidden_ignorable_mask();
    let (gids, advs, kern_dense) = table.ascii_arrays();
    let infos = &infos[char_base..char_base + char_len];
    let mut adv_acc = *run_advance;
    let mut multi = *run_multi_span || (!track_styles && !bytes.is_empty() && run_style_idx != 0);
    sync_bulk_cluster_styles(builder, run_styles, char_base, char_base + char_len, run_style_idx, bulk_styles, single_style, &mut multi);
    let pbits = used_mask & PUNCT_VIRTUAL_MASK;
    let single_slot = pbits
        .is_power_of_two()
        .then(|| (pbits.trailing_zeros() as usize) - usize::from(PUNCT_BIT_BASE));
    if char_len <= 2 && bytes.len() <= 6 && !has_cr && let Some(slot) = single_slot {
        let len = punct_utf8_len(slot);
        if bytes.len() == char_len * len {
            let is_hidden = (hidden_ign_mask & (1_u16 << slot)) != 0;
            let (base_adv, gid, ws) = (punct.base_x_advance(slot), u32::from(punct.glyph_id(slot)), punct_whitespace(slot));
            let extra = if has_ls && !is_format_ignorable_punct(slot) { letter_spacing } else { 0.0_f32 };
            let pair_d = if char_len == 2 && has_kern && !is_hidden { let t = punct_tok(slot); punct.pair_delta(t, t) } else { 0 };
            for (k, &info) in infos.iter().enumerate() {
                debug_assert_eq!(decode_punct_at(bytes, k * len), Some((slot, len)));
                record_punct_l1(builder, slot);
                let adv = ((base_adv + if k + 1 < char_len { pair_d } else { 0 }) as f32) * scale + extra;
                adv_acc += adv;
                builder.clusters.push(ShapedCluster::new(
                    (byte_base + k * len) as u32, len as u16, adv, gid, 1, true, ws, info.is_sw(), info.is_wb(), false, true,
                ));
            }
            *run_advance = adv_acc;
            if multi { *run_multi_span = true; builder.has_multi_span_cluster = true; }
            return;
        }
    }
    let glyph_len = builder.glyphs.len() as u32;
    let (mut i, mut ci, mut sr_cur) = (0_usize, 0_usize, 0_usize);
    while i < bytes.len() {
        let b = bytes[i];
        if can_fast_ascii && b < 0x80 {
            let mut a_end = i + 1;
            while a_end + 4 <= bytes.len()
                && (bytes[a_end] | bytes[a_end + 1] | bytes[a_end + 2] | bytes[a_end + 3]) < 0x80
            {
                a_end += 4;
            }
            while a_end < bytes.len() && bytes[a_end] < 0x80 {
                a_end += 1;
            }
            // Stop 1 byte before `>= 0x80` when kerning so hidden-ignorable lookahead runs on it,
            // except when the only remaining byte sequence is a single trailing hidden-ignorable.
            let trailing_hidden = single_slot.is_some_and(|s| {
                (hidden_ign_mask & (1_u16 << s)) != 0 && a_end + punct_utf8_len(s) == bytes.len()
            });
            let (fast_end, tail_byte) = if a_end == bytes.len() || !has_kern || trailing_hidden {
                (a_end, None)
            } else {
                (a_end - 1, Some(bytes[a_end - 1]))
            };
            if fast_end > i {
                let count = fast_end - i;
                emit_printable_ascii_fast(
                    &mut builder.clusters,
                    &bytes[i..fast_end],
                    &infos[ci..ci + count],
                    byte_base + i,
                    scale,
                    table,
                    has_kern,
                    tail_byte,
                    &mut adv_acc,
                );
                i = fast_end;
                ci += count;
                continue;
            }
        }
        let info = infos[ci];
        if track_styles && !bulk_styles {
            let cs = style_at(run_styles, char_base + ci, run_style_idx, &mut sr_cur);
            builder.push_cluster_style(true, builder.clusters.len(), run_style_idx, cs, &mut multi);
        }
        if has_nl && (b == b'\r' || b == b'\n') {
            let step = if b == b'\r' && i + 1 < bytes.len() && bytes[i + 1] == b'\n' { 2 } else { 1 };
            builder.clusters.push(ShapedCluster::new(
                (byte_base + i) as u32, step as u16, 0.0, glyph_len, 0, false,
                Whitespace::Newline, info.is_sw(), info.is_wb(), false, true,
            ));
            i += step;
            ci += step;
            continue;
        }
        let (tok, len, gid, mut x_adv, ws, is_zw_fmt, is_hidden) = if b < 0x80 {
            let s = usize::from(b - ASCII_START);
            let ws = if b == b' ' { Whitespace::Space } else { Whitespace::None };
            (b, 1_usize, u32::from(gids[s]), advs[s], ws, false, false)
        } else {
            let (slot, len) = match single_slot {
                Some(s) => {
                    let l = punct_utf8_len(s);
                    debug_assert_eq!(decode_punct_at(bytes, i), Some((s, l)));
                    (s, l)
                }
                None => decode_punct_at(bytes, i).expect("verified UI punctuation"),
            };
            record_punct_l1(builder, slot);
            (
                punct_tok(slot), len, u32::from(punct.glyph_id(slot)), punct.base_x_advance(slot),
                punct_whitespace(slot), is_format_ignorable_punct(slot), (hidden_ign_mask & (1_u16 << slot)) != 0,
            )
        };
        let next_i = i + len;
        if has_kern && !is_hidden && next_i < bytes.len() {
            let nb = bytes[next_i];
            if nb < 0x80 {
                if b < 0x80 {
                    x_adv += pair_delta_ascii(table, kern_dense, b, nb);
                } else {
                    x_adv += pair_delta_punct(table, kern_dense, punct, tok, nb);
                }
            } else {
                let mut probe_i = next_i;
                let mut next_tok = 0_u8;
                while probe_i < bytes.len() {
                    let pb = bytes[probe_i];
                    if pb < 0x80 {
                        next_tok = pb;
                        break;
                    }
                    let (ns, nlen) = match single_slot {
                        Some(s) => {
                            let l = punct_utf8_len(s);
                            if probe_i + l > bytes.len() {
                                break;
                            }
                            debug_assert_eq!(decode_punct_at(bytes, probe_i), Some((s, l)));
                            (s, l)
                        }
                        None => {
                            let Some(pair) = decode_punct_at(bytes, probe_i) else {
                                break;
                            };
                            pair
                        }
                    };
                    if (hidden_ign_mask & (1_u16 << ns)) != 0 {
                        probe_i += nlen;
                        continue;
                    }
                    next_tok = punct_tok(ns);
                    break;
                }
                if next_tok != 0 {
                    x_adv += pair_delta_punct(table, kern_dense, punct, tok, next_tok);
                }
            }
        }
        let mut extra = 0.0_f32;
        if has_ls && !is_zw_fmt {
            extra += letter_spacing;
        }
        if has_ws && b == b' ' {
            extra += word_spacing;
        }
        let adv = (x_adv as f32) * scale + extra;
        adv_acc += adv;
        builder.clusters.push(ShapedCluster::new(
            (byte_base + i) as u32,
            len as u16,
            adv,
            gid,
            1,
            true,
            ws,
            info.is_sw(),
            info.is_wb(),
            false,
            true,
        ));
        i = next_i;
        ci += 1;
    }
    *run_advance = adv_acc;
    if multi {
        *run_multi_span = true;
        builder.has_multi_span_cluster = true;
    }
}

#[cfg(test)]
mod tests {
    use crate::engine::{
        Analysis, AnalysisMode, Analyzer, BaseDirection, EngineScratch, FamilyStack,
        LineBreakConfig, ShapedParagraph, SpanInput,
    };
    use crate::fonts::blob::FontBlob;
    use crate::fonts::collection::FontCollection;
    use crate::fonts::locale::{FontStyle, FontWeight, GenericFamily};

    use super::{PUNCT_CHARS, UI_PUNCT_COUNT};

    const INTER_REG: &[u8] = include_bytes!("../../../../rune-text-fonts/assets/Inter-Regular.ttf");
    const INTER_SEMI: &[u8] =
        include_bytes!("../../../../rune-text-fonts/assets/Inter-SemiBold.ttf");
    const IBM_MONO: &[u8] =
        include_bytes!("../../../../rune-text-fonts/assets/IBMPlexMono-Regular.ttf");

    fn assert_bit_eq(exp: &ShapedParagraph, got: &ShapedParagraph, label: &str) {
        assert_eq!(exp.runs.len(), got.runs.len(), "{label}: runs");
        for (i, (e, g)) in exp.runs.iter().zip(&got.runs).enumerate() {
            assert_eq!(
                (
                    e.byte_start,
                    e.byte_end,
                    e.cluster_start,
                    e.cluster_end,
                    e.span_id,
                    e.flags
                ),
                (
                    g.byte_start,
                    g.byte_end,
                    g.cluster_start,
                    g.cluster_end,
                    g.span_id,
                    g.flags
                ),
                "{label}: run {i}",
            );
            assert_eq!(
                e.advance.to_bits(),
                g.advance.to_bits(),
                "{label}: run {i} adv"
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
            "{label}: run styles"
        );
        assert_eq!(
            exp.cluster_style_indices(),
            got.cluster_style_indices(),
            "{label}: cstyles"
        );
        assert_eq!(
            exp.l1_resettable_clusters(),
            got.l1_resettable_clusters(),
            "{label}: l1"
        );
        assert_eq!(exp.isolate_events, got.isolate_events, "{label}: isolates");
    }

    #[test]
    fn ascii_punct_fast_emitter_hidden_ignorable_and_style_parity_0ulp() {
        let mut analyzer = Analyzer::new();
        let mut analysis = Analysis::default();
        assert_eq!(UI_PUNCT_COUNT, 10);
        for (slot, &ch) in PUNCT_CHARS.iter().enumerate() {
            let s = format!("a{ch}b");
            analyzer.analyze(
                &s,
                BaseDirection::Ltr,
                AnalysisMode::default(),
                LineBreakConfig::default(),
                &[],
                &mut analysis,
            );
            assert_eq!(
                analysis.is_plain_ascii_or_ui_punct,
                slot < UI_PUNCT_COUNT,
                "slot {slot}"
            );
        }

        let mut col = FontCollection::new();
        for bytes in [INTER_REG, INTER_SEMI, IBM_MONO] {
            col.register_fonts(FontBlob::from_static(bytes), None);
        }
        let inter = col.family_id("Inter").expect("Inter");
        let mono = col.family_id("IBM Plex Mono").expect("IBM Plex Mono");
        col.set_generic_families(GenericFamily::SansSerif, [inter]);
        col.set_generic_families(GenericFamily::Monospace, [mono]);

        let mut ref_eng = EngineScratch::new();
        ref_eng.shaper.ascii_fast_path = false;
        let mut fast = EngineScratch::new();
        let shape = |e: &mut EngineScratch, t: &str, base: &SpanInput<'_>, ov: &[SpanInput<'_>]| {
            e.shape_paragraph(
                t,
                base,
                ov,
                &[],
                &[],
                BaseDirection::Ltr,
                AnalysisMode::default(),
                LineBreakConfig::default(),
                true,
                &col,
            )
        };
        let warm = "Amber lantern orchard quiet harbor, copper meadow signal drift under breeze.";
        let base = SpanInput::plain(FamilyStack::from_slice(&[inter]), 14.0);
        let mono_span = SpanInput::plain(FamilyStack::from_slice(&[mono]), 13.0);
        let mut tracked = base.clone();
        tracked.letter_spacing = -0.04;
        let mut spaced = base.clone();
        spaced.word_spacing = 1.5;
        let mut big = base.clone();
        big.font_size = 18.0;
        big.span_id = 7;
        for s in [&base, &mono_span, &tracked, &spaced, &big] {
            let _ = shape(&mut fast, warm, s, &[]);
            let _ = shape(&mut fast, "a\u{202F}b", s, &[]);
        }

        let samples = [
            "AV VA To WAVE",
            "AV\u{200B}W",
            "AV\u{2066}W\u{2069}A",
            "AV\u{2066}\u{200B}\u{2069}V",
            "A\u{200B}",
            "\u{2066}AV",
            "\u{2069}, and bounded caches that drop unused allocations once settled.",
            "a \u{00B7} b \u{00D7} c \u{2022} d \u{2013} e \u{2014} f \u{2026} \u{2018}g\u{2019} \u{201C}h\u{201D} \u{202F}i",
            "line1\r\nAV\u{2066}W\u{2069}\nline3",
            "AV -> VA [01] To",
        ];
        for (sname, span) in [
            ("inter", &base),
            ("mono", &mono_span),
            ("ls", &tracked),
            ("ws", &spaced),
        ] {
            for t in samples {
                let exp = shape(&mut ref_eng, t, span, &[]);
                let got = shape(&mut fast, t, span, &[]);
                assert_bit_eq(&exp, &got, &format!("{sname}:{t:?}"));
            }
        }

        // Multi-style link span (enables cluster_style_indices) followed by single-style big tail
        // (exercises the `resize` bulk-style path), plus mixed-font same-segment merge (400 + 410).
        let text = "lead link AV\u{2066}mid\u{2069} tail_big";
        let mut link = base.clone();
        link.span_id = 2;
        link.range = 5..9;
        let mut tail = big.clone();
        tail.range = text.find("tail_big").unwrap()..text.len();
        let mut bold = base.clone();
        bold.weight = FontWeight::new(600.0);
        bold.span_id = 3;
        bold.range = 10..12;
        let mut italic = base.clone();
        italic.font_style = FontStyle::Italic;
        italic.span_id = 4;
        let mid_s = text.find("mid").unwrap();
        italic.range = mid_s..mid_s + 3;
        let ov = [link, bold, italic, tail];
        let exp = shape(&mut ref_eng, text, &base, &ov);
        let got = shape(&mut fast, text, &base, &ov);
        assert_bit_eq(&exp, &got, "mixed multi-style + single-style tail");

        // Adjacent weight 400 + 410 resolving to Inter-Regular merge cleanly.
        let mut w410 = base.clone();
        w410.weight = FontWeight::new(410.0);
        w410.span_id = 9;
        w410.range = 4..8;
        let merge_txt = "AAAAVVVV";
        let exp_m = shape(&mut ref_eng, merge_txt, &base, &[w410.clone()]);
        let got_m = shape(&mut fast, merge_txt, &base, &[w410]);
        assert_bit_eq(&exp_m, &got_m, "weight 400 + 410 merge");
        assert_eq!(got_m.runs.len(), 1);
    }

    #[test]
    fn single_punct_tzcnt_trailing_hidden_and_peeled_dense_kern_0ulp() {
        let mut col = FontCollection::new();
        col.register_fonts(FontBlob::from_static(INTER_REG), None);
        let inter = col.family_id("Inter").expect("Inter");
        col.set_generic_families(GenericFamily::SansSerif, [inter]);

        let mut ref_eng = EngineScratch::new();
        ref_eng.shaper.ascii_fast_path = false;
        let mut fast = EngineScratch::new();
        let shape = |e: &mut EngineScratch, t: &str, span: &SpanInput<'_>| {
            e.shape_paragraph(
                t,
                span,
                &[],
                &[],
                &[],
                BaseDirection::Ltr,
                AnalysisMode::default(),
                LineBreakConfig::default(),
                true,
                &col,
            )
        };
        let base = SpanInput::plain(FamilyStack::from_slice(&[inter]), 14.0);
        let mut ls = base.clone();
        ls.letter_spacing = 0.75;
        let mut ws = base.clone();
        ws.word_spacing = 2.0;
        let zero = SpanInput::plain(FamilyStack::from_slice(&[inter]), 0.0);
        let warm = "Amber lantern orchard quiet harbor, copper meadow signal drift under breeze.";
        for span in [&base, &ls, &ws] {
            let _ = shape(&mut fast, warm, span);
            let _ = shape(&mut fast, "a\u{202F}\u{200B}\u{2066}\u{2069}b", span);
        }
        let samples = [
            "A",
            "AV",
            "WAVE To Ty AVA VAV.",
            "\u{2066}",
            "\u{2069}",
            "\u{200B}",
            "\u{202F}",
            "\u{00B7}",
            "\u{00D7}",
            "\u{2014}",
            "A\u{2066}",
            "AV\u{2066}",
            "To\u{2069}",
            "hello\u{200B}",
            "\u{2069}hello\u{2066}",
            "A\u{2066}V",
            "T\u{2066}o",
            "a\u{200B}v",
            "A\u{200B}V",
            "A\u{2066}\u{2066}V",
            "A\u{202F}V",
        ];
        for (name, span) in [("base", &base), ("ls", &ls), ("ws", &ws), ("zero", &zero)] {
            for t in samples {
                let exp = shape(&mut ref_eng, t, span);
                let got = shape(&mut fast, t, span);
                assert_bit_eq(&exp, &got, &format!("{name}:{t:?}"));
            }
        }
    }
}
