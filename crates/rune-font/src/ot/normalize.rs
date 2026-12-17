use alloc::vec::Vec;

use rune_unicode::Decomposed;

use crate::be::tags::{MYM2, MYMR};
use crate::be::{GlyphId, Tag, tags, try_reserve};
use crate::cmap::Cmap;
use crate::error::FontError;
use crate::ot::complex::{
    ComplexShaper, hebrew_combining_class, is_hangul_syllable, sort_marks_by_class,
    thai_combining_class, tibetan_combining_class,
};
use crate::ot::gpos::Gpos;
use crate::ot::gsub::{Gsub, MAX_GSUB_EXPANSION_BASE, MAX_GSUB_EXPANSION_FACTOR};
use crate::ot::layout::GlyphInfo;
use crate::ot::shape::Direction;

/// Returns the next lower OpenType script-version tag (`v3 -> v2`, `v2 -> v1`), if one exists.
#[inline]
pub(crate) const fn legacy_script_tag(script: Tag) -> Option<Tag> {
    match &script.to_bytes() {
        b"dev3" => Some(tags::DEV2),
        b"bng3" => Some(tags::BNG2),
        b"gjr3" => Some(tags::GJR2),
        b"gur3" => Some(tags::GUR2),
        b"knd3" => Some(tags::KND2),
        b"mlm3" => Some(tags::MLM2),
        b"ory3" => Some(tags::ORY2),
        b"tml3" => Some(tags::TML2),
        b"tel3" => Some(tags::TEL2),
        b"dev2" => Some(tags::DEVA),
        b"bng2" => Some(tags::BENG),
        b"gjr2" => Some(tags::GUJR),
        b"gur2" => Some(tags::GURU),
        b"knd2" => Some(tags::KNDA),
        b"mlm2" => Some(tags::MLYM),
        b"ory2" => Some(tags::ORYA),
        b"tml2" => Some(tags::TAML),
        b"tel2" => Some(tags::TELU),
        b"mym2" => Some(MYMR),
        _ => None,
    }
}

#[inline]
const fn indic_v3_tag(script: Tag) -> Option<Tag> {
    match script {
        tags::DEV2 => Some(Tag::new(*b"dev3")),
        tags::BNG2 => Some(Tag::new(*b"bng3")),
        tags::GJR2 => Some(Tag::new(*b"gjr3")),
        tags::GUR2 => Some(Tag::new(*b"gur3")),
        tags::KND2 => Some(Tag::new(*b"knd3")),
        tags::MLM2 => Some(Tag::new(*b"mlm3")),
        tags::ORY2 => Some(Tag::new(*b"ory3")),
        tags::TML2 => Some(Tag::new(*b"tml3")),
        tags::TEL2 => Some(Tag::new(*b"tel3")),
        _ => None,
    }
}

/// Resolves an Indic/Myanmar script tag against `GSUB` (then `GPOS`), matching HarfBuzz
/// `all_tags_from_script` precedence (`v3` > `v2` > `v1`, with no `mym3`). Leaves `script`
/// unchanged when none of its candidates is present (for `DFLT` fallback).
pub(crate) fn resolve_script_tag(
    gsub: Option<&Gsub<'_>>,
    gpos: Option<&Gpos<'_>>,
    script: Tag,
) -> Tag {
    let v3 = indic_v3_tag(script);
    let fb1 = legacy_script_tag(script);
    let fb2 = fb1.and_then(legacy_script_tag);
    if v3.is_none() && fb1.is_none() {
        return script;
    }
    let candidates = [v3, Some(script), fb1, fb2];
    for layout in [gsub.map(|t| t.layout), gpos.map(|t| t.layout)]
        .into_iter()
        .flatten()
    {
        for cand in candidates.into_iter().flatten() {
            if layout.has_script(cand) {
                return cand;
            }
        }
    }
    script
}

/// Returns `true` when `ch` carries the Unicode `Default_Ignorable_Code_Point` property.
#[inline]
pub const fn is_default_ignorable(ch: char) -> bool {
    matches!(
        ch as u32,
        0x00AD
            | 0x034F
            | 0x061C
            | 0x115F..=0x1160
            | 0x17B4..=0x17B5
            | 0x180B..=0x180F
            | 0x200B..=0x200F
            | 0x202A..=0x202E
            | 0x2060..=0x206F
            | 0x3164
            | 0xFE00..=0xFE0F
            | 0xFEFF
            | 0xFFA0
            | 0xFFF0..=0xFFF8
            | 0x1BCA0..=0x1BCA3
            | 0x1D173..=0x1D17A
            | 0xE0000..=0xE0FFF
    )
}

#[inline]
fn mapped_glyph(cmap: &Cmap<'_>, ch: char) -> Option<GlyphId> {
    cmap.map(ch).filter(|&id| id != GlyphId::NOTDEF)
}

/// Computes the shortest mapped canonical decomposition of `ch` (matching HarfRust
/// `normalize::decompose` with `shortest = true`), writing logical-order `(char, GlyphId)` pairs
/// into `out` and returning the count written (`0` when no fully mapped decomposition exists).
///
/// Unicode canonical decompositions `ab -> a b` always leave `b` in NFD and expand to at most 4
/// scalars, so walking `a` iteratively finds the shortest mapped prefix without recursion.
fn decompose_shortest_mapped(cmap: &Cmap<'_>, ch: char, out: &mut [(char, GlyphId); 8]) -> usize {
    if (ch as u32) < 0x00C0 {
        return 0;
    }
    let mut cur = ch;
    let mut rev = [('\0', GlyphId::NOTDEF); 8];
    let mut rev_len = 0usize;
    let mut found = false;
    for _ in 0..8 {
        match rune_unicode::decompose_canonical_one(cur) {
            Decomposed::Singleton(m) if m == cur => return 0,
            Decomposed::Singleton(m) => {
                if let Some(mg) = mapped_glyph(cmap, m) {
                    rev[rev_len] = (m, mg);
                    rev_len += 1;
                    found = true;
                    break;
                }
                cur = m;
            }
            Decomposed::Expansion(a, b) => {
                let Some(bg) = mapped_glyph(cmap, b) else {
                    return 0;
                };
                rev[rev_len] = (b, bg);
                rev_len += 1;
                if rev_len >= rev.len() {
                    return 0;
                }
                if let Some(ag) = mapped_glyph(cmap, a) {
                    rev[rev_len] = (a, ag);
                    rev_len += 1;
                    found = true;
                    break;
                }
                cur = a;
            }
        }
    }
    if !found {
        return 0;
    }
    for i in 0..rev_len {
        out[i] = rev[rev_len - 1 - i];
    }
    rev_len
}

fn decompose_missing_glyphs(
    cmap: &Cmap<'_>,
    skip_hangul: bool,
    glyphs: &mut Vec<GlyphInfo>,
    scratch: &mut Vec<GlyphInfo>,
    max_len: usize,
) -> Result<bool, FontError> {
    let mut pieces = [('\0', GlyphId::NOTDEF); 8];
    let mut any_decomposed = false;
    let mut extra = 0usize;
    for g in glyphs.iter() {
        if g.gid == GlyphId::NOTDEF
            && (g.codepoint as u32) >= 0x00C0
            && !(skip_hangul && is_hangul_syllable(g.codepoint))
        {
            let count = decompose_shortest_mapped(cmap, g.codepoint, &mut pieces);
            if count > 0 {
                any_decomposed = true;
                extra = extra
                    .checked_add(count - 1)
                    .ok_or(FontError::ExpansionLimitExceeded)?;
            }
        }
    }
    if !any_decomposed {
        return Ok(false);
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
        if g.gid == GlyphId::NOTDEF
            && (g.codepoint as u32) >= 0x00C0
            && !(skip_hangul && is_hangul_syllable(g.codepoint))
        {
            let count = decompose_shortest_mapped(cmap, g.codepoint, &mut pieces);
            if count > 0 {
                for &(codepoint, gid) in &pieces[..count] {
                    scratch.push(GlyphInfo {
                        gid,
                        codepoint,
                        ..g
                    });
                }
                continue;
            }
        }
        scratch.push(g);
    }
    core::mem::swap(glyphs, scratch);
    scratch.clear();
    Ok(true)
}

/// Normalizes missing precomposed glyphs and missing combining marks in-place.
///
/// Unmapped (`.notdef`) glyphs expand to their shortest fully mapped UAX #15 canonical
/// decomposition (keeping every piece on the source cluster), skipping precomposed Hangul
/// syllables when `complex == ComplexShaper::Hangul` so `complex::hangul::preprocess` owns them.
/// Whenever any glyph decomposes, contiguous combining marks are stably reordered by combining
/// class (matching HarfRust `normalize` rounds 1–2) before unmapped-mark composition runs.
pub(crate) fn normalize_missing_glyphs(
    cmap: &Cmap<'_>,
    complex: ComplexShaper,
    glyphs: &mut Vec<GlyphInfo>,
    scratch: &mut Vec<GlyphInfo>,
) -> Result<(), FontError> {
    let max_len = glyphs
        .len()
        .saturating_mul(MAX_GSUB_EXPANSION_FACTOR)
        .saturating_add(MAX_GSUB_EXPANSION_BASE);
    if decompose_missing_glyphs(
        cmap,
        complex == ComplexShaper::Hangul,
        glyphs,
        scratch,
        max_len,
    )? {
        let class_of: fn(char) -> u8 = match complex {
            ComplexShaper::Hebrew => hebrew_combining_class,
            ComplexShaper::ThaiLao { .. } => thai_combining_class,
            ComplexShaper::Tibetan => tibetan_combining_class,
            _ => rune_unicode::canonical_combining_class,
        };
        sort_marks_by_class(glyphs, scratch, class_of)?;
    }
    compose_missing_marks(cmap, glyphs);
    Ok(())
}

#[inline]
fn is_unsubstituted_default_ignorable(g: &GlyphInfo, cmap: &Cmap<'_>) -> bool {
    if !is_default_ignorable(g.codepoint) || g.substituted || (g.lig_id != 0 && g.lig_comp == 0) {
        return false;
    }
    g.gid == cmap.map(g.codepoint).unwrap_or(GlyphId::NOTDEF)
}

/// Hides unsubstituted default-ignorable glyphs after substitution, matching HarfRust
/// `hide_default_ignorables` when the font maps `U+0020` to a non-`.notdef` space glyph.
///
/// With a mapped space glyph, both mapped (e.g. fonts whose `ZWNJ`/`ZWJ` glyphs have visible
/// outlines) and unmapped default-ignorables are replaced with `space_gid` and tagged for
/// [`zero_width_default_ignorables`]. Without a mapped space glyph, unmapped (`.notdef`)
/// default-ignorables are dropped while mapped ones remain tagged for zero advance/offset to
/// preserve existing behavior on minimal space-less fonts.
pub(crate) fn hide_default_ignorables(cmap: &Cmap<'_>, glyphs: &mut Vec<GlyphInfo>) -> bool {
    if !glyphs
        .iter()
        .any(|g| is_unsubstituted_default_ignorable(g, cmap))
    {
        return false;
    }
    if let Some(space_gid) = mapped_glyph(cmap, ' ') {
        for g in glyphs.iter_mut() {
            if is_unsubstituted_default_ignorable(g, cmap) {
                g.gid = space_gid;
                g.hidden_ignorable = true;
            }
        }
        return true;
    }
    let mut kept_hidden = false;
    glyphs.retain_mut(|g| {
        if !is_unsubstituted_default_ignorable(g, cmap) {
            return true;
        }
        if g.gid == GlyphId::NOTDEF {
            return false;
        }
        g.hidden_ignorable = true;
        kept_hidden = true;
        true
    });
    kept_hidden
}

/// Zeroes advances and offsets on default-ignorable glyphs tagged by [`hide_default_ignorables`],
/// matching HarfRust `zero_width_default_ignorables` after positioning.
pub(crate) fn zero_width_default_ignorables(glyphs: &mut [GlyphInfo]) {
    for g in glyphs {
        if g.hidden_ignorable {
            g.x_advance = 0.0;
            g.y_advance = 0.0;
            g.x_offset = 0.0;
            g.y_offset = 0.0;
        }
    }
}

/// Performs in-place font-aware UAX #15 canonical composition (D117) for unblocked combining marks
/// when the starter or mark is unmapped (`.notdef`) and `cmap` provides the composed glyph.
///
/// Leaving pairs whose starter and mark are both mapped preserves font-driven `ccmp` / `GPOS`
/// mark positioning (including when callers explicitly disable `ccmp`). Checking `ccc != 0` skips
/// Hangul Jamo, which `complex::hangul::preprocess` handles separately.
fn compose_missing_marks(cmap: &Cmap<'_>, glyphs: &mut Vec<GlyphInfo>) {
    if glyphs.len() < 2 {
        return;
    }
    let mut starter: Option<usize> = None;
    let mut last_ccc = 0u8;
    let mut write = 0usize;
    for read in 0..glyphs.len() {
        let g = glyphs[read];
        let ccc = rune_unicode::canonical_combining_class(g.codepoint);
        if ccc != 0
            && let Some(si) = starter
            && (last_ccc == 0 || last_ccc < ccc)
            && (glyphs[si].gid == GlyphId::NOTDEF || g.gid == GlyphId::NOTDEF)
            && let Some(composed) =
                rune_unicode::compose_canonical(glyphs[si].codepoint, g.codepoint)
            && let Some(composed_gid) = cmap.map(composed).filter(|&id| id != GlyphId::NOTDEF)
        {
            glyphs[si].codepoint = composed;
            glyphs[si].gid = composed_gid;
            let min_c = glyphs[si].cluster.min(g.cluster);
            for slot in &mut glyphs[si..write] {
                slot.cluster = slot.cluster.min(min_c);
            }
            continue;
        }
        if ccc == 0 {
            starter = Some(write);
            last_ccc = 0;
        } else {
            last_ccc = ccc;
        }
        glyphs[write] = g;
        write += 1;
    }
    glyphs.truncate(write);
}

/// Guesses the primary OpenType script tag and horizontal direction of `text`.
///
/// Mirrors HarfBuzz `guess_segment_properties` without querying host locale: picks the first
/// non-neutral Unicode script (defaulting to [`tags::LATN`]) and the first strong UAX #9 P2/P3
/// bidi direction outside isolates up to the first paragraph separator (`\n`, `\r`, `\u{0085}`,
/// `\u{2029}`, defaulting to [`Direction::Ltr`]).
pub fn guess_script_direction(text: &str) -> (Tag, Direction) {
    use rune_unicode::BidiClass;
    let mut script_tag = None;
    let mut direction = None;
    let mut dir_done = false;
    let mut isolates = 0u32;
    for ch in text.chars() {
        if script_tag.is_none() {
            let sc = rune_unicode::script(ch);
            if !sc.is_neutral() {
                script_tag = Some(script_to_ot_tag(sc));
            }
        }
        if !dir_done {
            match rune_unicode::bidi_class(ch) {
                BidiClass::LeftToRightIsolate
                | BidiClass::RightToLeftIsolate
                | BidiClass::FirstStrongIsolate => isolates = isolates.saturating_add(1),
                BidiClass::PopDirectionalIsolate => isolates = isolates.saturating_sub(1),
                BidiClass::ParagraphSeparator => dir_done = true,
                BidiClass::LeftToRight if isolates == 0 => {
                    direction = Some(Direction::Ltr);
                    dir_done = true;
                }
                BidiClass::RightToLeft | BidiClass::ArabicLetter if isolates == 0 => {
                    direction = Some(Direction::Rtl);
                    dir_done = true;
                }
                _ => {}
            }
        }
        if script_tag.is_some() && dir_done {
            break;
        }
    }
    (
        script_tag.unwrap_or(tags::LATN),
        direction.unwrap_or(Direction::Ltr),
    )
}

fn script_to_ot_tag(sc: rune_unicode::Script) -> Tag {
    use rune_unicode::Script;
    match sc {
        Script::Bengali => tags::BNG2,
        Script::Devanagari => tags::DEV2,
        Script::Gujarati => tags::GJR2,
        Script::Gurmukhi => tags::GUR2,
        Script::Hiragana | Script::Katakana | Script::KatakanaOrHiragana => Tag::new(*b"kana"),
        Script::Kannada => tags::KND2,
        Script::Lao => tags::LAO,
        Script::Malayalam => tags::MLM2,
        Script::Myanmar => MYM2,
        Script::Nko => Tag::new(*b"nko "),
        Script::Oriya => tags::ORY2,
        Script::Tamil => tags::TML2,
        Script::Telugu => tags::TEL2,
        Script::Vai => Tag::new(*b"vai "),
        Script::Yi => Tag::new(*b"yi  "),
        _ => {
            let mut tag = sc.iso15924_tag();
            tag.make_ascii_lowercase();
            Tag::new(tag)
        }
    }
}
