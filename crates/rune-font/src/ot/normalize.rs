use alloc::vec::Vec;

use rune_unicode::Decomposed;

use crate::be::tags::{MYM2, MYMR};
use crate::be::{GlyphId, Tag, tags, try_reserve};
use crate::cmap::Cmap;
use crate::error::FontError;
use crate::ot::buffer::BufferClusterLevel;
use crate::ot::complex::{
    ComplexShaper, IndicCategory, hebrew_combining_class, indic_category, is_hangul_syllable,
    merge_cluster_range, sort_marks_by_class_with_merge, thai_combining_class,
    tibetan_combining_class,
};
use crate::ot::fallback::is_unicode_mark;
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

/// Returns `true` when `ch` is treated as default-ignorable for shaping and hiding, matching
/// HarfRust `CharExt::is_default_ignorable`.
///
/// Follows HarfBuzz/Uniscribe by excluding the four Hangul fillers (`U+115F`, `U+1160`, `U+3164`,
/// `U+FFA0`, which fonts ship as spacing glyphs) and Duployan shorthand format controls
/// (`U+1BCA0..=U+1BCA3`, `harfbuzz/harfbuzz#503`).
#[inline]
pub const fn is_default_ignorable(ch: char) -> bool {
    matches!(
        ch as u32,
        0x00AD
            | 0x034F
            | 0x061C
            | 0x17B4..=0x17B5
            | 0x180B..=0x180F
            | 0x200B..=0x200F
            | 0x202A..=0x202E
            | 0x2060..=0x206F
            | 0xFE00..=0xFE0F
            | 0xFEFF
            | 0xFFF0..=0xFFF8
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

#[inline]
fn skip_canonical_decompose(complex: ComplexShaper, use_morx: bool, ch: char) -> bool {
    match complex {
        ComplexShaper::Hangul => !use_morx && is_hangul_syllable(ch),
        // Match HarfRust `ot/shaper/indic.rs::decompose` exclusions (Devanagari RRA, Bengali
        // RRA/RHA, Tamil AU) and delegate Indic split matras to `complex::indic::preprocess` so
        // trailing halants/al-lakuna (e.g. Sinhala U+0DDA) keep their `MatraPost` tag.
        ComplexShaper::Indic { script, .. } => {
            matches!(ch as u32, 0x0931 | 0x09DC | 0x09DD | 0x0B94)
                || (!use_morx
                    && matches!(
                        indic_category(ch, script),
                        IndicCategory::MatraPre
                            | IndicCategory::MatraPost
                            | IndicCategory::MatraAbove
                            | IndicCategory::MatraBelow
                    ))
        }
        _ => false,
    }
}

/// Returns the canonical combining class with HarfRust's Arabic shadda remap (moving `CCC33`
/// before `CCC27..=CCC32`; `harfrust` `unicode/mod.rs:308-321`).
#[inline]
fn arabic_modified_combining_class(ch: char) -> u8 {
    match rune_unicode::canonical_combining_class(ch) {
        c @ 27..=32 => c + 1,
        33 => 27,
        other => other,
    }
}

/// UTR #53 Arabic Modifier Combining Marks (`harfrust` `ot/shaper/arabic.rs:667-682`).
#[inline]
const fn is_arabic_modifier_combining_mark(ch: char) -> bool {
    matches!(
        ch as u32,
        0x0654
            | 0x0655
            | 0x0658
            | 0x06DC
            | 0x06E3
            | 0x06E7
            | 0x06E8
            | 0x08CA
            | 0x08CB
            | 0x08CD
            | 0x08CE
            | 0x08CF
            | 0x08D3
            | 0x08F3
    )
}

/// Promotes leading runs of Arabic `CCC220` then `CCC230` modifier combining marks ahead of other
/// marks in each contiguous non-zero-CCC run (`harfrust` `ot/shaper/arabic.rs:690-749`).
fn reorder_arabic_modifier_combining_marks(glyphs: &mut [GlyphInfo], merge: bool) {
    let n = glyphs.len();
    let mut run_start = 0usize;
    while run_start < n {
        if arabic_modified_combining_class(glyphs[run_start].codepoint) == 0 {
            run_start += 1;
            continue;
        }
        let mut end = run_start + 1;
        while end < n && arabic_modified_combining_class(glyphs[end].codepoint) != 0 {
            end += 1;
        }
        if end - run_start >= 2 {
            let mut start = run_start;
            let mut i = start;
            for cc in [220u8, 230] {
                while i < end && arabic_modified_combining_class(glyphs[i].codepoint) < cc {
                    i += 1;
                }
                if i == end {
                    break;
                }
                if arabic_modified_combining_class(glyphs[i].codepoint) > cc {
                    continue;
                }
                let mut j = i;
                while j < end
                    && arabic_modified_combining_class(glyphs[j].codepoint) == cc
                    && is_arabic_modifier_combining_mark(glyphs[j].codepoint)
                {
                    j += 1;
                }
                if i == j {
                    continue;
                }
                if i > start {
                    if merge {
                        merge_cluster_range(glyphs, start, j);
                    }
                    glyphs[start..j].rotate_left(i - start);
                }
                start += j - i;
                i = j;
            }
        }
        run_start = end;
    }
}

fn decompose_missing_glyphs(
    cmap: &Cmap<'_>,
    complex: ComplexShaper,
    use_morx: bool,
    glyphs: &mut Vec<GlyphInfo>,
    scratch: &mut Vec<GlyphInfo>,
    max_len: usize,
) -> Result<(), FontError> {
    let mut pieces = [('\0', GlyphId::NOTDEF); 8];
    let mut any_decomposed = false;
    let mut extra = 0usize;
    for g in glyphs.iter() {
        if g.gid == GlyphId::NOTDEF
            && (g.codepoint as u32) >= 0x00C0
            && !skip_canonical_decompose(complex, use_morx, g.codepoint)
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
        if g.gid == GlyphId::NOTDEF
            && (g.codepoint as u32) >= 0x00C0
            && !skip_canonical_decompose(complex, use_morx, g.codepoint)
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
    Ok(())
}

/// Normalizes missing precomposed glyphs and canonical combining-mark sequences in-place.
///
/// Unmapped (`.notdef`) glyphs expand to their shortest fully mapped UAX #15 canonical
/// decomposition (keeping every piece on the source cluster), skipping Hangul syllables and Indic
/// split matras owned by `complex::preprocess` (plus HarfRust's four Indic letter exclusions).
/// Contiguous non-zero-CCC combining marks are then stably reordered by modified combining class
/// (matching HarfRust `normalize.rs:447-475`, merging clusters only when
/// `cluster_level.is_monotone()`, plus UTR #53 modifier-combining-mark promotion for
/// Arabic/Syriac) before canonical composition runs.
pub(crate) fn normalize_missing_glyphs(
    cmap: &Cmap<'_>,
    complex: ComplexShaper,
    use_morx: bool,
    cluster_level: BufferClusterLevel,
    glyphs: &mut Vec<GlyphInfo>,
    scratch: &mut Vec<GlyphInfo>,
) -> Result<(), FontError> {
    let max_len = glyphs
        .len()
        .saturating_mul(MAX_GSUB_EXPANSION_FACTOR)
        .saturating_add(MAX_GSUB_EXPANSION_BASE);
    decompose_missing_glyphs(cmap, complex, use_morx, glyphs, scratch, max_len)?;
    let merge = cluster_level.is_monotone();
    let class_of: fn(char) -> u8 = match complex {
        ComplexShaper::Hebrew => hebrew_combining_class,
        ComplexShaper::ThaiLao { .. } => thai_combining_class,
        ComplexShaper::Tibetan => tibetan_combining_class,
        _ => arabic_modified_combining_class,
    };
    sort_marks_by_class_with_merge(glyphs, scratch, class_of, merge)?;
    if matches!(complex, ComplexShaper::Arabic { .. }) {
        reorder_arabic_modifier_combining_marks(glyphs, merge);
    }
    if should_compose_marks(complex) {
        compose_canonical_marks(cmap, complex, class_of, merge, glyphs);
    }
    Ok(())
}

#[inline]
fn is_unsubstituted_default_ignorable(g: &GlyphInfo, cmap: &Cmap<'_>) -> bool {
    if !is_default_ignorable(g.codepoint) || g.substituted || (g.lig_id != 0 && g.lig_comp == 0) {
        return false;
    }
    g.gid == cmap.map(g.codepoint).unwrap_or(GlyphId::NOTDEF)
}

/// Tags unsubstituted default-ignorable glyphs immediately after substitution without mutating
/// glyph IDs, so positioning (`GPOS`/`kerx`/`kern`) observes their original `GDEF` classes
/// (matching HarfRust `substitute_pre` -> `position` -> `substitute_post`).
pub(crate) fn mark_hidden_default_ignorables(cmap: &Cmap<'_>, glyphs: &mut [GlyphInfo]) -> bool {
    let mut any = false;
    for g in glyphs {
        if is_unsubstituted_default_ignorable(g, cmap) {
            g.hidden_ignorable = true;
            any = true;
        }
    }
    any
}

/// Hides default-ignorable glyphs tagged by [`mark_hidden_default_ignorables`] after positioning
/// and attachment resolution, matching HarfRust `substitute_post` / `hide_default_ignorables`.
///
/// With a mapped non-`.notdef` `U+0020` space glyph, tagged default-ignorables (both mapped, e.g.
/// fonts with visible `ZWNJ`/`ZWJ` outlines, and unmapped) are replaced with `space_gid` at zero
/// advance and offset. Without a mapped space glyph, unmapped (`.notdef`) ones are dropped while
/// mapped ones remain at zero advance and offset to preserve existing space-less font behavior.
pub(crate) fn hide_default_ignorables(cmap: &Cmap<'_>, glyphs: &mut Vec<GlyphInfo>) {
    if let Some(space_gid) = mapped_glyph(cmap, ' ') {
        for g in glyphs.iter_mut() {
            if g.hidden_ignorable {
                g.gid = space_gid;
                g.x_advance = 0.0;
                g.y_advance = 0.0;
                g.x_offset = 0.0;
                g.y_offset = 0.0;
            }
        }
        return;
    }
    glyphs.retain_mut(|g| {
        if !g.hidden_ignorable {
            return true;
        }
        if g.gid == GlyphId::NOTDEF {
            return false;
        }
        g.x_advance = 0.0;
        g.y_advance = 0.0;
        g.x_offset = 0.0;
        g.y_offset = 0.0;
        true
    });
}

/// Zeroes advances and longitudinal (`x`) offsets on default-ignorable glyphs tagged by
/// [`mark_hidden_default_ignorables`] ahead of attachment resolution, preserving `y_offset` for
/// horizontal attachment chains (matching HarfRust `zero_width_default_ignorables`).
pub(crate) fn zero_width_default_ignorables(glyphs: &mut [GlyphInfo]) {
    for g in glyphs {
        if g.hidden_ignorable {
            g.x_advance = 0.0;
            g.y_advance = 0.0;
            g.x_offset = 0.0;
        }
    }
}

/// Returns `true` when `complex` uses HarfRust `ComposedDiacritics` recomposition (skipping
/// `Hangul` and legacy `Myanmar` `mymr`, which use `NormalizationMode::None`).
#[inline]
const fn should_compose_marks(complex: ComplexShaper) -> bool {
    !matches!(
        complex,
        ComplexShaper::Hangul | ComplexShaper::Myanmar { is_v2: false }
    )
}

/// Performs in-place font-aware UAX #15 canonical composition (D117) for unblocked combining marks
/// whenever `cmap` maps the composed glyph, matching HarfRust `normalize.rs`
/// (`NormalizationMode::ComposedDiacritics`).
///
/// Checking `ccc != 0` skips base-to-base pairs (including Hangul Jamo, handled by
/// `complex::hangul::preprocess`). For `Indic`, `Khmer`, and `Use`, mark starters are skipped so
/// split matras (such as Sinhala `U+0DD9 + U+0DCA`) do not recompose (matching HarfRust
/// `ot/shaper/{indic,khmer,use_}.rs::compose`). Cluster merging runs only when `merge` is `true`
/// (monotone cluster levels), matching HarfRust `Buffer::merge_out_clusters`.
fn compose_canonical_marks(
    cmap: &Cmap<'_>,
    complex: ComplexShaper,
    class_of: fn(char) -> u8,
    merge: bool,
    glyphs: &mut Vec<GlyphInfo>,
) {
    if glyphs.len() < 2 {
        return;
    }
    let skip_mark_starter = matches!(
        complex,
        ComplexShaper::Indic { .. } | ComplexShaper::Khmer | ComplexShaper::Use
    );
    let mut starter: Option<usize> = None;
    let mut last_ccc = 0u8;
    let mut write = 0usize;
    for read in 0..glyphs.len() {
        let g = glyphs[read];
        let ccc = class_of(g.codepoint);
        if ccc != 0
            && let Some(si) = starter
            && (last_ccc == 0 || last_ccc < ccc)
            && (!skip_mark_starter || !is_unicode_mark(glyphs[si].codepoint))
            && let Some(composed) =
                rune_unicode::compose_canonical(glyphs[si].codepoint, g.codepoint)
            && let Some(composed_gid) = mapped_glyph(cmap, composed)
        {
            glyphs[si].codepoint = composed;
            glyphs[si].gid = composed_gid;
            if merge {
                merge_composed_clusters(glyphs, si, write, read, g.cluster);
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

/// Mirrors HarfRust `Buffer::merge_out_clusters` across `glyphs[si..write]` and the consumed mark
/// at `read` (extending across contiguous equal-cluster neighbors on both boundaries).
fn merge_composed_clusters(
    glyphs: &mut [GlyphInfo],
    si: usize,
    write: usize,
    read: usize,
    mark_cluster: u32,
) {
    let mut min_c = mark_cluster;
    for slot in &glyphs[si..write] {
        min_c = min_c.min(slot.cluster);
    }
    let start_c = glyphs[si].cluster;
    let mut ext_start = si;
    while ext_start > 0 && glyphs[ext_start - 1].cluster == start_c {
        ext_start -= 1;
    }
    for slot in &mut glyphs[ext_start..write] {
        slot.cluster = min_c;
    }
    for slot in &mut glyphs[read + 1..] {
        if slot.cluster != mark_cluster {
            break;
        }
        slot.cluster = min_c;
    }
}

/// Returns the horizontal native shaping direction for an OpenType script tag, matching HarfRust
/// `Direction::from_script` (`direction.rs:64-152`) for all RTL, directionless (`hung`, `ital`,
/// `runr`, `tfng`), and LTR scripts (including `zyyy`, `zinh`, and `zzzz`).
///
/// Intentional deviation from HarfRust: `DFLT` returns `None` instead of `Some(Direction::Ltr)` so
/// callers that invoke `ShapePlan::new(..., tags::DFLT, ..., Direction::Rtl, ...)` keep explicit
/// unflipped RTL shaping (preserving existing `rune-font` `DFLT` RTL cursive/mark-chain tests).
pub(crate) const fn script_native_direction(script: Tag) -> Option<Direction> {
    match &script.to_bytes() {
        b"arab" | b"hebr" | b"syrc" | b"thaa" | b"cprt" | b"khar" | b"phnx" | b"nko " | b"lydi"
        | b"avst" | b"armi" | b"phli" | b"prti" | b"sarb" | b"orkh" | b"samr" | b"mand"
        | b"merc" | b"mero" | b"mani" | b"mend" | b"nbat" | b"narb" | b"palm" | b"phlp"
        | b"hatr" | b"adlm" | b"rohg" | b"sogo" | b"sogd" | b"elym" | b"chrs" | b"yezi"
        | b"ougr" | b"gara" | b"sidt" => Some(Direction::Rtl),
        b"DFLT" | b"hung" | b"ital" | b"runr" | b"tfng" => None,
        _ => Some(Direction::Ltr),
    }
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
