//! Universal Shaping Engine (USE) vowel-sequence constraints (`harfrust` 0.15.0).
//!
//! Inserts a mapped `U+25CC` dotted circle between disallowed consecutive vowels that visually
//! resemble another encoded vowel (matching HarfBuzz `preprocess_text_vowel_constraints`). Skips
//! insertion cleanly when `U+25CC` is absent from `cmap` to avoid injecting `.notdef` boxes.

use alloc::vec::Vec;

use crate::be::{GlyphId, Tag, try_reserve};
use crate::cmap::Cmap;
use crate::error::FontError;
use crate::ot::layout::GlyphInfo;

const DOTTED_CIRCLE: char = '\u{25CC}';

#[inline]
const fn has_constraints(script: &[u8; 4]) -> bool {
    matches!(
        script,
        b"dev3"
            | b"bng3"
            | b"gur3"
            | b"gjr3"
            | b"ory3"
            | b"tml3"
            | b"tel3"
            | b"knd3"
            | b"mlm3"
            | b"brah"
            | b"khoj"
            | b"sind"
            | b"tirh"
            | b"modi"
            | b"takr"
    )
}

#[inline]
const fn is_constrained_pair(script: &[u8; 4], a: u32, b: u32) -> bool {
    matches!(
        (script, a, b),
        (
            b"dev3",
            0x0905,
            0x093A | 0x093B | 0x093E | 0x0945 | 0x0946 | 0x0949..=0x094C | 0x094F | 0x0956 | 0x0957
        ) | (b"dev3", 0x0906, 0x093A | 0x0945..=0x0948)
            | (b"dev3", 0x0909, 0x0941)
            | (b"dev3", 0x090F, 0x0945..=0x0947)
            | (b"bng3", 0x0985, 0x09BE)
            | (b"bng3", 0x098B, 0x09C3)
            | (b"bng3", 0x098C, 0x09E2)
            | (b"gur3", 0x0A05, 0x0A3E | 0x0A48 | 0x0A4C)
            | (b"gur3", 0x0A72, 0x0A3F | 0x0A40 | 0x0A47)
            | (b"gur3", 0x0A73, 0x0A41 | 0x0A42 | 0x0A4B)
            | (
                b"gjr3",
                0x0A85,
                0x0ABE | 0x0AC5 | 0x0AC7..=0x0AC9 | 0x0ACB | 0x0ACC
            )
            | (b"gjr3", 0x0AC5, 0x0ABE)
            | (b"ory3", 0x0B05, 0x0B3E)
            | (b"ory3", 0x0B0F | 0x0B13, 0x0B57)
            | (b"tml3", 0x0B85, 0x0BC2)
            | (b"tel3", 0x0C12, 0x0C4C | 0x0C55)
            | (b"tel3", 0x0C3F | 0x0C46 | 0x0C4A, 0x0C55)
            | (b"knd3", 0x0C89 | 0x0C8B, 0x0CBE)
            | (b"knd3", 0x0C92, 0x0CCC)
            | (b"mlm3", 0x0D07 | 0x0D09, 0x0D57)
            | (b"mlm3", 0x0D0E, 0x0D46)
            | (b"mlm3", 0x0D12, 0x0D3E | 0x0D57)
            | (b"brah", 0x11005, 0x11038)
            | (b"brah", 0x1100B, 0x1103E)
            | (b"brah", 0x1100F, 0x11042)
            | (b"khoj", 0x11200, 0x1122C | 0x11231 | 0x11233)
            | (b"khoj", 0x11206, 0x1122C)
            | (b"khoj", 0x1122C, 0x11230 | 0x11231)
            | (b"khoj", 0x11240, 0x1122E)
            | (b"sind", 0x112B0, 0x112E0 | 0x112E5..=0x112E8)
            | (b"tirh", 0x11481, 0x114B0)
            | (b"tirh", 0x1148B | 0x1148D, 0x114BA)
            | (b"tirh", 0x114AA, 0x114B5 | 0x114B6)
            | (b"modi", 0x11600 | 0x11601, 0x11639 | 0x1163A)
            | (b"takr", 0x11680, 0x116AD | 0x116B4 | 0x116B5)
            | (b"takr", 0x11686, 0x116B2)
    )
}

#[inline]
fn insert_offset(script: &[u8; 4], glyphs: &[GlyphInfo], i: usize) -> Option<usize> {
    let a = glyphs[i].codepoint as u32;
    let b = glyphs[i + 1].codepoint as u32;
    if script == b"dev3"
        && a == 0x0930
        && b == 0x094D
        && glyphs
            .get(i + 2)
            .is_some_and(|g| g.codepoint as u32 == 0x0907)
    {
        return Some(2);
    }
    is_constrained_pair(script, a, b).then_some(1)
}

/// Inserts `U+25CC` before the trailing glyph of each disallowed vowel sequence in `glyphs`.
pub(super) fn insert_vowel_constraints(
    script: Tag,
    cmap: &Cmap<'_>,
    glyphs: &mut Vec<GlyphInfo>,
    scratch: &mut Vec<GlyphInfo>,
    max_len: usize,
) -> Result<(), FontError> {
    let tag = script.to_bytes();
    if glyphs.len() < 2 || !has_constraints(&tag) {
        return Ok(());
    }
    let Some(dotted_gid) = cmap.map(DOTTED_CIRCLE).filter(|&id| id != GlyphId::NOTDEF) else {
        return Ok(());
    };
    let mut inserts = 0usize;
    let mut i = 0usize;
    while i + 1 < glyphs.len() {
        if let Some(off) = insert_offset(&tag, glyphs, i) {
            inserts += 1;
            i += off + 1;
        } else {
            i += 1;
        }
    }
    if inserts == 0 {
        return Ok(());
    }
    let out_len = glyphs
        .len()
        .checked_add(inserts)
        .ok_or(FontError::ExpansionLimitExceeded)?;
    if out_len > max_len {
        return Err(FontError::ExpansionLimitExceeded);
    }
    scratch.clear();
    try_reserve(scratch, out_len)?;

    let mut i = 0usize;
    while i + 1 < glyphs.len() {
        if let Some(off) = insert_offset(&tag, glyphs, i) {
            scratch.extend_from_slice(&glyphs[i..i + off]);
            let trailing = glyphs[i + off];
            scratch.push(GlyphInfo {
                gid: dotted_gid,
                codepoint: DOTTED_CIRCLE,
                cluster: trailing.cluster,
                mask: trailing.mask,
                allow_rtlm: trailing.allow_rtlm,
                ..GlyphInfo::default()
            });
            scratch.push(trailing);
            i += off + 1;
        } else {
            scratch.push(glyphs[i]);
            i += 1;
        }
    }
    if i < glyphs.len() {
        scratch.push(glyphs[i]);
    }
    core::mem::swap(glyphs, scratch);
    scratch.clear();
    Ok(())
}
