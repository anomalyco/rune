//! Single-pass cluster emitter for `rune-font`-verified plain-ASCII + UI punctuation LTR runs.

#![forbid(unsafe_code)]

use super::super::analyze::CharInfo;
use super::super::ascii_table::{AsciiShapeTable, decode_ui_punct_at, punct_tok};
use super::super::shaped::{ShapedCluster, ShapedParagraphBuilder};
use super::super::spans::SpanInput;
use super::super::unicode::Whitespace;

#[allow(clippy::too_many_arguments)]
pub(super) fn emit_clean_ascii_punct_slice(
    builder: &mut ShapedParagraphBuilder,
    bytes: &[u8],
    byte_base: usize,
    char_base: usize,
    infos: &[CharInfo],
    char_style_indices: &[u32],
    style: &SpanInput<'_>,
    run_style_idx: u32,
    scale: f32,
    table: &AsciiShapeTable,
    has_kern: bool,
    run_advance: &mut f32,
    run_multi_span: &mut bool,
) {
    let track_styles = !char_style_indices.is_empty();
    let mut i = 0_usize;
    let mut ci = 0_usize;
    while i < bytes.len() {
        let b = bytes[i];
        let info = infos[char_base + ci];
        let c_style = if track_styles {
            char_style_indices[char_base + ci]
        } else {
            0
        };
        if c_style != run_style_idx {
            *run_multi_span = true;
            builder.has_multi_span_cluster = true;
        }
        if b == b'\r' && i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
            builder.clusters.push(ShapedCluster::new(
                (byte_base + i) as u32,
                2,
                0.0,
                builder.glyphs.len() as u32,
                0,
                false,
                Whitespace::Newline,
                info.is_soft_wrap_before(),
                info.is_word_boundary(),
                false,
                true,
            ));
            if track_styles {
                builder.cluster_style_indices.push(c_style);
            }
            i += 2;
            ci += 2;
            continue;
        }
        if b == b'\r' || b == b'\n' {
            builder.clusters.push(ShapedCluster::new(
                (byte_base + i) as u32,
                1,
                0.0,
                builder.glyphs.len() as u32,
                0,
                false,
                Whitespace::Newline,
                info.is_soft_wrap_before(),
                info.is_word_boundary(),
                false,
                true,
            ));
            if track_styles {
                builder.cluster_style_indices.push(c_style);
            }
            i += 1;
            ci += 1;
            continue;
        }
        let (tok, len, gid, mut x_adv) = if b < 0x80 {
            (
                b,
                1_usize,
                u32::from(table.glyph_id(b)),
                table.base_x_advance(b),
            )
        } else {
            let (slot, len) = decode_ui_punct_at(bytes, i).expect("verified UI punctuation");
            (
                punct_tok(slot),
                len,
                u32::from(table.punct_glyph_id(slot)),
                table.punct_base_x_advance(slot),
            )
        };
        let next_i = i + len;
        if has_kern && next_i < bytes.len() {
            let nb = bytes[next_i];
            let next_tok = if nb < 0x80 {
                nb
            } else {
                decode_ui_punct_at(bytes, next_i).map_or(0, |(s, _)| punct_tok(s))
            };
            x_adv += table.pair_delta_or_punct(tok, next_tok);
        }
        let mut extra = 0.0_f32;
        if style.letter_spacing != 0.0 {
            extra += style.letter_spacing;
        }
        if style.word_spacing != 0.0 && b == b' ' {
            extra += style.word_spacing;
        }
        let adv = (x_adv as f32) * scale + extra;
        *run_advance += adv;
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
        if track_styles {
            builder.cluster_style_indices.push(c_style);
        }
        i = next_i;
        ci += 1;
    }
}
