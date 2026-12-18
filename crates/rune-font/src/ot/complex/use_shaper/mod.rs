//! OpenType Universal Shaping Engine (USE) complex-script shaper (`#![no_std]`, zero `unsafe`).
//!
//! Matches the Microsoft USE specification and `harfrust` 0.15.0 (`ot/shaper/use_.rs`):
//! vowel-sequence constraints, canonical split-mark decomposition, CCC mark ordering, optional
//! Arabic-joining masks (with Mongolian FVS mask propagation), pre-syllable `rtla`/`rtlm`,
//! iterative `O(N)` syllable segmentation, staged per-syllable `rphf`/`pref`/basic shaping,
//! `U+25CC` dotted-circle insertion, `R`/`VPre`/`VMPre` reordering, syllable-level topographical
//! joining (`isol`/`init`/`medi`/`fina`), and standard presentation/typographic features.

mod reorder;
mod syllable;
mod table;
mod vowel_constraints;

use alloc::vec::Vec;
use core::ops::RangeInclusive;

use rune_unicode::Decomposed;

use crate::be::{GlyphId, Tag, tags, try_reserve};
use crate::cmap::Cmap;
use crate::error::FontError;
use crate::ot::complex::{arabic, clear_syllables, glyph_mask, sort_marks_by_class};
use crate::ot::context::OuterContext;
use crate::ot::layout::{GlyphInfo, LookupEntry};

pub use table::{USE_TABLE_BYTES, UseCategory, categorize};

const PREPROCESS_STAGE: u8 = 1;
const RPHF_STAGE: u8 = 2;
const PREF_STAGE: u8 = 3;
const BASIC_STAGE: u8 = 4;
const TOPO_STAGE: u8 = 5;
const PRESENTATION_STAGE: u8 = 6;

/// Returns `true` when `script` is routed to the Universal Shaping Engine (`harfrust` 0.15.0).
///
/// Scripts already owned by dedicated shapers (`arab`, `syrc`, `hebr`, `hang`/`jamo`, Indic v1/v2
/// including `sinh`, `thai`, `lao `, `khmr`, `mym2`/`mymr`, and `tibt`) return `false`.
#[inline]
pub(crate) const fn is_use_script(script: Tag) -> bool {
    matches!(
        &script.to_bytes(),
        // Indic v3 tags (`indy3`) routed to USE by HarfBuzz.
        b"bng3" | b"dev3" | b"gjr3" | b"gur3" | b"knd3" | b"mlm3" | b"ory3" | b"tel3" | b"tml3"
        // Unicode 3.0–4.1
        | b"mong"
        | b"buhd" | b"hano" | b"tglg" | b"tagb"
        | b"limb" | b"tale"
        | b"bugi" | b"khar" | b"sylo" | b"tfng"
        // Unicode 5.0–5.2
        | b"bali" | b"nko " | b"phag"
        | b"cham" | b"kali" | b"lepc" | b"rjng" | b"saur" | b"sund"
        | b"egyp" | b"java" | b"kthi" | b"mtei" | b"lana" | b"tavt"
        // Unicode 6.0–6.1
        | b"batk" | b"brah" | b"mand"
        | b"cakm" | b"plrd" | b"shrd" | b"takr"
        // Unicode 7.0–8.0
        | b"dupl" | b"gran" | b"khoj" | b"sind" | b"mahj" | b"mani" | b"modi" | b"hmng"
        | b"phlp" | b"sidd" | b"tirh"
        | b"ahom" | b"mult"
        // Unicode 9.0–11.0
        | b"adlm" | b"bhks" | b"marc" | b"newa"
        | b"gonm" | b"soyo" | b"zanb"
        | b"dogr" | b"gong" | b"rohg" | b"maka" | b"medf" | b"sogo" | b"sogd"
        // Unicode 12.0–14.0
        | b"elym" | b"nand" | b"hmnp" | b"wcho"
        | b"chrs" | b"diak" | b"kits" | b"yezi"
        | b"cpmn" | b"ougr" | b"tnsa" | b"toto" | b"vith"
        // Unicode 15.0–18.0
        | b"kawi" | b"nagm"
        | b"gara" | b"gukh" | b"krai" | b"onao" | b"sunu" | b"todr" | b"tutg"
        | b"berf" | b"sidt" | b"tayo" | b"tols"
        | b"jurc" | b"pcun" | b"seal"
    )
}

#[inline]
const fn has_arabic_joining(script: Tag) -> bool {
    matches!(
        &script.to_bytes(),
        b"adlm"
            | b"chrs"
            | b"rohg"
            | b"mand"
            | b"mani"
            | b"mong"
            | b"nko "
            | b"ougr"
            | b"phag"
            | b"phlp"
            | b"sogd"
    )
}

#[inline]
fn mapped_mark_split(cmap: &Cmap<'_>, ch: char) -> Option<(char, GlyphId, char, GlyphId)> {
    if !rune_unicode::general_category(ch).is_mark() {
        return None;
    }
    let Decomposed::Expansion(a, b) = rune_unicode::decompose_canonical_one(ch) else {
        return None;
    };
    let ga = cmap.map(a).filter(|&id| id != GlyphId::NOTDEF)?;
    let gb = cmap.map(b).filter(|&id| id != GlyphId::NOTDEF)?;
    Some((a, ga, b, gb))
}

fn decompose_split_marks(
    cmap: &Cmap<'_>,
    glyphs: &mut Vec<GlyphInfo>,
    scratch: &mut Vec<GlyphInfo>,
    max_len: usize,
) -> Result<(), FontError> {
    let mut extra = 0usize;
    for &g in glyphs.iter() {
        if mapped_mark_split(cmap, g.codepoint).is_some() {
            extra += 1;
        }
    }
    if extra == 0 {
        return Ok(());
    }
    let out_len = glyphs
        .len()
        .checked_add(extra)
        .ok_or(FontError::ExpansionLimitExceeded)?;
    if out_len > max_len {
        return Err(FontError::ExpansionLimitExceeded);
    }
    scratch.clear();
    try_reserve(scratch, out_len)?;
    for &g in glyphs.iter() {
        if let Some((a, ga, b, gb)) = mapped_mark_split(cmap, g.codepoint) {
            scratch.push(GlyphInfo {
                gid: ga,
                codepoint: a,
                ..g
            });
            scratch.push(GlyphInfo {
                gid: gb,
                codepoint: b,
                ..g
            });
        } else {
            scratch.push(g);
        }
    }
    core::mem::swap(glyphs, scratch);
    scratch.clear();
    Ok(())
}

/// Decomposes mapped canonical split marks, sorts combining marks by CCC, applies Arabic-joining
/// masks when applicable, and records raw USE categories in `GlyphInfo::indic_cat`.
pub(crate) fn preprocess(
    script: Tag,
    cmap: &Cmap<'_>,
    outer: OuterContext<'_>,
    glyphs: &mut Vec<GlyphInfo>,
    scratch: &mut Vec<GlyphInfo>,
    max_len: usize,
) -> Result<(), FontError> {
    vowel_constraints::insert_vowel_constraints(script, cmap, glyphs, scratch, max_len)?;
    decompose_split_marks(cmap, glyphs, scratch, max_len)?;
    sort_marks_by_class(glyphs, scratch, rune_unicode::canonical_combining_class)?;
    if has_arabic_joining(script) {
        let chars = outer.chars();
        arabic::apply_masks_with_context(glyphs, chars.pre(), chars.post(), false);
        if script == tags::MONG {
            reorder::copy_mongolian_vs_masks(glyphs);
        }
    }
    for g in glyphs.iter_mut() {
        g.indic_cat = table::raw_category(g.codepoint);
    }
    Ok(())
}

/// Executes the staged USE `GSUB` pipeline interleaved with syllable setup, `rphf`/`pref`
/// recording pauses, dotted-circle insertion + reordering, and syllable clearing.
pub(crate) fn run_gsub(
    script: Tag,
    cmap: &Cmap<'_>,
    lookups: &[LookupEntry],
    glyphs: &mut Vec<GlyphInfo>,
    scratch: &mut Vec<GlyphInfo>,
    has_rphf: bool,
    max_len: usize,
    mut step: impl FnMut(RangeInclusive<u8>, &mut Vec<GlyphInfo>) -> Result<(), FontError>,
) -> Result<(), FontError> {
    // Directional features (`rtla`/`rtlm`) run before syllable setup (matching HarfBuzz).
    step(0..=0, glyphs)?;

    let has_broken = syllable::find_syllables(glyphs);
    reorder::setup_rphf_mask(glyphs, has_rphf);
    if !has_arabic_joining(script) {
        let mut topo_masks = 0u32;
        for &e in lookups {
            if e.stage == TOPO_STAGE {
                topo_masks |= e.mask & reorder::TOPO_ALL;
            }
        }
        reorder::setup_topographical_masks(glyphs, topo_masks);
    }

    // Default glyph pre-processing group (`locl`, `ccmp`, `nukt`, `akhn`), per-syllable.
    step(PREPROCESS_STAGE..=PREPROCESS_STAGE, glyphs)?;

    // Reordering group (`rphf`, then `pref`) with HarfBuzz substitution-flag recording.
    reorder::clear_substitution_flags(glyphs);
    step(RPHF_STAGE..=RPHF_STAGE, glyphs)?;
    reorder::record_rphf(glyphs, has_rphf);
    reorder::clear_substitution_flags(glyphs);
    step(PREF_STAGE..=PREF_STAGE, glyphs)?;
    reorder::record_pref(glyphs);

    // Orthographic unit shaping group (`rkrf`, `abvf`, `blwf`, `half`, `pstf`, `vatu`, `cjct`).
    step(BASIC_STAGE..=BASIC_STAGE, glyphs)?;

    reorder::reorder(cmap, glyphs, scratch, has_broken, max_len)?;
    clear_syllables(glyphs);

    // Topographical forms (`isol`/`init`/`medi`/`fina`) paused before presentation features.
    step(TOPO_STAGE..=TOPO_STAGE, glyphs)?;
    step(PRESENTATION_STAGE..=u8::MAX, glyphs)
}

/// Returns `Some((stage, mask))` for a default-enabled USE `GSUB` feature tag.
pub(crate) fn gsub_feature_stage(tag: Tag, is_rtl: bool) -> Option<(u8, u32)> {
    match tag {
        tags::RTLA | tags::RTLM if is_rtl => Some((0, 0)),
        tags::LOCL | tags::CCMP | tags::NUKT | tags::AKHN => Some((PREPROCESS_STAGE, 0)),
        tags::RPHF => Some((RPHF_STAGE, glyph_mask::RPHF)),
        tags::PREF => Some((PREF_STAGE, 0)),
        tags::RKRF
        | tags::ABVF
        | tags::BLWF
        | tags::HALF
        | tags::PSTF
        | tags::VATU
        | tags::CJCT => Some((BASIC_STAGE, 0)),
        tags::ISOL => Some((TOPO_STAGE, glyph_mask::ISOL)),
        tags::INIT => Some((TOPO_STAGE, glyph_mask::INIT)),
        tags::MEDI => Some((TOPO_STAGE, glyph_mask::MEDI)),
        tags::FINA => Some((TOPO_STAGE, glyph_mask::FINA)),
        tags::ABVS
        | tags::BLWS
        | tags::HALN
        | tags::PRES
        | tags::PSTS
        | tags::RLIG
        | tags::RCLT
        | tags::CALT
        | tags::LIGA
        | tags::CLIG => Some((PRESENTATION_STAGE, 0)),
        _ => None,
    }
}

/// Returns `Some((stage, mask))` for a default-enabled USE `GPOS` feature tag.
pub(crate) fn gpos_feature_stage(tag: Tag) -> Option<(u8, u32)> {
    match tag {
        tags::DIST
        | tags::ABVM
        | tags::BLWM
        | tags::CURS
        | tags::KERN
        | tags::MARK
        | tags::MKMK => Some((0, 0)),
        _ => None,
    }
}
