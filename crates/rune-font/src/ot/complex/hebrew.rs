//! OpenType Hebrew shaping: modified canonical combining-mark ordering and `ccmp`/`mark`/`mkmk`.

use alloc::vec::Vec;

use crate::be::{Tag, tags, try_reserve};
use crate::error::FontError;
use crate::ot::layout::GlyphInfo;

const INSERTION_SORT_LIMIT: usize = 32;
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
pub(crate) fn reorder_marks(
    glyphs: &mut [GlyphInfo],
    scratch: &mut Vec<GlyphInfo>,
) -> Result<(), FontError> {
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
        let run_len = end - start;
        if run_len < 2 {
            continue;
        }
        let mut changed = false;
        if run_len <= INSERTION_SORT_LIMIT {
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
        } else {
            let mut counts = [0usize; 256];
            let mut prev_mcc = 0u8;
            let mut sorted = true;
            for g in &glyphs[start..end] {
                let mcc = modified_combining_class(g.codepoint);
                if mcc < prev_mcc {
                    sorted = false;
                }
                prev_mcc = mcc;
                counts[mcc as usize] += 1;
            }
            if !sorted {
                let mut total = 0usize;
                for c in &mut counts {
                    let count = *c;
                    *c = total;
                    total += count;
                }
                scratch.clear();
                try_reserve(scratch, run_len)?;
                scratch.extend_from_slice(&glyphs[start..end]);
                for &g in scratch.iter() {
                    let mcc = modified_combining_class(g.codepoint) as usize;
                    glyphs[start + counts[mcc]] = g;
                    counts[mcc] += 1;
                }
                scratch.clear();
                changed = true;
            }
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
    Ok(())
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
