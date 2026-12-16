//! OpenType Hebrew shaping: modified canonical combining-mark ordering and `ccmp`/`mark`/`mkmk`.

use crate::be::{Tag, tags};
use crate::ot::layout::GlyphInfo;

const MCC_PATAH: u8 = 20;
const MCC_QAMATS: u8 = 21;
const MCC_SHEVA: u8 = 22;
const MCC_HIRIQ: u8 = 23;
const MCC_METEG: u8 = 25;
const MCC_BELOW: u8 = 220;

/// Returns the Hebrew-modified canonical combining class (SBL Hebrew / Uniscribe / OpenType order).
///
/// Reorders biblical Hebrew points (shin/sin dots, dagesh, rafe, holam, vowels, sheva, hiriq,
/// qubuts, meteg) so `ccmp` and `mark`/`mkmk` lookups observe deterministic mark order.
#[inline]
pub fn modified_combining_class(ch: char) -> u8 {
    match rune_unicode::canonical_combining_class(ch) {
        10 => MCC_SHEVA,
        11 => 15, // hataf segol
        12 => 16, // hataf patah
        13 => 17, // hataf qamats
        14 => MCC_HIRIQ,
        15 => 18, // tsere
        16 => 19, // segol
        17 => MCC_PATAH,
        18 => MCC_QAMATS,
        19 => 14, // holam / holam haser for vav
        20 => 24, // qubuts
        21 => 12, // dagesh
        22 => MCC_METEG,
        23 => 13, // rafe
        24 => 10, // shin dot
        25 => 11, // sin dot
        other => other,
    }
}

/// Reorders contiguous runs of combining marks in `glyphs` using [`modified_combining_class`]
/// plus the OpenType Hebrew `(patah|qamats, sheva|hiriq, meteg|below)` swap adjustment.
pub(crate) fn reorder_marks(glyphs: &mut [GlyphInfo]) {
    let n = glyphs.len();
    let mut i = 0usize;
    while i < n {
        if modified_combining_class(glyphs[i].codepoint) == 0 {
            i += 1;
            continue;
        }
        let start = i;
        while i < n && modified_combining_class(glyphs[i].codepoint) != 0 {
            i += 1;
        }
        let end = i;
        if end - start < 2 {
            continue;
        }
        // Stable insertion sort by modified combining class.
        let mut changed = false;
        for a in (start + 1)..end {
            let key = glyphs[a];
            let key_mcc = modified_combining_class(key.codepoint);
            let mut b = a;
            while b > start && modified_combining_class(glyphs[b - 1].codepoint) > key_mcc {
                glyphs[b] = glyphs[b - 1];
                b -= 1;
                changed = true;
            }
            glyphs[b] = key;
        }
        // OpenType Hebrew shaper adjustment: move meteg/below before sheva/hiriq after patah/qamats.
        if end - start >= 3 {
            let mut found = None;
            for k in start..(end - 2) {
                let c0 = modified_combining_class(glyphs[k].codepoint);
                let c1 = modified_combining_class(glyphs[k + 1].codepoint);
                let c2 = modified_combining_class(glyphs[k + 2].codepoint);
                if (c0 == MCC_PATAH || c0 == MCC_QAMATS)
                    && (c1 == MCC_SHEVA || c1 == MCC_HIRIQ)
                    && (c2 == MCC_METEG || c2 == MCC_BELOW)
                {
                    found = Some(k + 2);
                    break;
                }
            }
            if let Some(pos) = found {
                glyphs.swap(pos - 1, pos);
                changed = true;
            }
        }
        if changed {
            let mut min_cluster = glyphs[start].cluster;
            for g in &glyphs[start..end] {
                min_cluster = min_cluster.min(g.cluster);
            }
            for g in &mut glyphs[start..end] {
                g.cluster = min_cluster;
            }
        }
    }
}

/// Returns `Some((stage, mask))` for a default-enabled Hebrew `GSUB` feature tag.
pub(crate) fn gsub_feature_stage(tag: Tag, is_rtl: bool) -> Option<(u8, u32)> {
    match tag {
        tags::CCMP | tags::LOCL => Some((0, 0)),
        tags::RTLA | tags::RTLM if is_rtl => Some((0, 0)),
        tags::RLIG | tags::RCLT | tags::CALT | tags::LIGA | tags::CLIG => Some((1, 0)),
        _ => None,
    }
}

/// Returns `Some((stage, mask))` for a default-enabled Hebrew `GPOS` feature tag.
pub(crate) fn gpos_feature_stage(tag: Tag) -> Option<(u8, u32)> {
    match tag {
        tags::KERN | tags::MARK | tags::MKMK => Some((0, 0)),
        _ => None,
    }
}
