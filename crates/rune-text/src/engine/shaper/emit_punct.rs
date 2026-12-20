//! Single-pass cluster emitter for `rune-font`-verified plain-ASCII + UI punctuation LTR runs.

#![forbid(unsafe_code)]

use super::super::analyze::CharInfo;
use super::super::ascii_table::{
    AsciiShapeTable, PUNCT_CHARS, UI_PUNCT_COUNT, decode_punct_at, is_format_ignorable_punct,
    punct_tok,
};
use super::super::shaped::{
    L1_ENTRY_INDEX_MASK, L1_ENTRY_X9_BIT, ShapedCluster, ShapedParagraphBuilder,
};
use super::super::spans::SpanInput;
use super::super::unicode::Whitespace;

const SLOT_NNBSP: usize = 10;
const SLOT_ZWSP: usize = 11;
const SLOT_LRI: usize = 12;
const SLOT_PDI: usize = 13;

const _: () = {
    assert!(PUNCT_CHARS.len() == 14);
    assert!(UI_PUNCT_COUNT == SLOT_NNBSP);
    assert!(PUNCT_CHARS[SLOT_NNBSP] == '\u{202F}');
    assert!(PUNCT_CHARS[SLOT_ZWSP] == '\u{200B}');
    assert!(PUNCT_CHARS[SLOT_LRI] == '\u{2066}');
    assert!(PUNCT_CHARS[SLOT_PDI] == '\u{2069}');
};

#[allow(clippy::too_many_arguments)]
pub(super) fn emit_clean_ascii_punct_slice(
    builder: &mut ShapedParagraphBuilder,
    bytes: &[u8],
    char_len: usize,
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
    let letter_spacing = style.letter_spacing;
    let word_spacing = style.word_spacing;
    let has_ls = letter_spacing != 0.0;
    let has_ws = word_spacing != 0.0;
    let hidden_ign_mask = table.punct_hidden_ignorable_mask();
    let infos = &infos[char_base..char_base + char_len];
    let styles = if track_styles {
        &char_style_indices[char_base..char_base + char_len]
    } else {
        &[]
    };
    let mut adv_acc = *run_advance;
    let mut multi = *run_multi_span || (!track_styles && !bytes.is_empty() && run_style_idx != 0);
    if bulk_styles && !multi {
        multi = styles.iter().any(|&s| s != run_style_idx);
    }
    if bulk_styles && (multi || builder.has_multi_span_cluster) {
        if !builder.has_multi_span_cluster {
            builder.enable_cluster_styles(builder.clusters.len(), run_style_idx);
        }
        builder.cluster_style_indices.extend_from_slice(styles);
    }
    let glyph_len = builder.glyphs.len() as u32;
    let mut i = 0_usize;
    let mut ci = 0_usize;
    while i < bytes.len() {
        let b = bytes[i];
        let info = infos[ci];
        if track_styles && !bulk_styles {
            builder.push_cluster_style(
                true,
                builder.clusters.len(),
                run_style_idx,
                styles[ci],
                &mut multi,
            );
        }
        if has_nl && (b == b'\r' || b == b'\n') {
            let step = if b == b'\r' && i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
                2
            } else {
                1
            };
            builder.clusters.push(ShapedCluster::new(
                (byte_base + i) as u32,
                step as u16,
                0.0,
                glyph_len,
                0,
                false,
                Whitespace::Newline,
                info.is_soft_wrap_before(),
                info.is_word_boundary(),
                false,
                true,
            ));
            i += step;
            ci += step;
            continue;
        }
        let (tok, len, gid, mut x_adv, is_zw_fmt, is_hidden) = if b < 0x80 {
            (
                b,
                1_usize,
                u32::from(table.glyph_id(b)),
                table.base_x_advance(b),
                false,
                false,
            )
        } else {
            let (slot, len) = decode_punct_at(bytes, i).expect("verified UI punctuation");
            if slot > SLOT_NNBSP {
                let idx = builder.clusters.len() as u32;
                let masked = idx & L1_ENTRY_INDEX_MASK;
                match slot {
                    SLOT_ZWSP => builder.l1_resettable_clusters.push(masked | L1_ENTRY_X9_BIT),
                    SLOT_LRI => {
                        builder.l1_resettable_clusters.push(masked);
                        builder.isolate_events.push((idx, 1));
                    }
                    SLOT_PDI => {
                        builder.l1_resettable_clusters.push(masked);
                        builder.isolate_events.push((idx, -1));
                    }
                    _ => {}
                }
            } else {
                debug_assert!(
                    slot != SLOT_NNBSP
                        || (!info.is_l1_resettable() && !info.is_l1_x9_transparent()),
                    "NNBSP must not carry L1 resettable or X9 flags",
                );
            }
            (
                punct_tok(slot),
                len,
                u32::from(table.punct_glyph_id(slot)),
                table.punct_base_x_advance(slot),
                is_format_ignorable_punct(slot),
                (hidden_ign_mask & (1_u16 << slot)) != 0,
            )
        };
        let next_i = i + len;
        if has_kern && !is_hidden && next_i < bytes.len() {
            let nb = bytes[next_i];
            if nb < 0x80 {
                if b < 0x80 {
                    x_adv += table.pair_delta(b, nb);
                } else {
                    x_adv += table.pair_delta_or_punct(tok, nb);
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
                    let Some((ns, nlen)) = decode_punct_at(bytes, probe_i) else {
                        break;
                    };
                    if (hidden_ign_mask & (1_u16 << ns)) != 0 {
                        probe_i += nlen;
                        continue;
                    }
                    next_tok = punct_tok(ns);
                    break;
                }
                if next_tok != 0 {
                    x_adv += table.pair_delta_or_punct(tok, next_tok);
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
            info.whitespace,
            info.is_soft_wrap_before(),
            info.is_word_boundary(),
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
