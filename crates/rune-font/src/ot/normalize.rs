use alloc::vec::Vec;

use crate::be::{GlyphId, Tag, tags};
use crate::cmap::Cmap;
use crate::ot::gpos::Gpos;
use crate::ot::gsub::Gsub;
use crate::ot::layout::GlyphInfo;
use crate::ot::shape::Direction;

const MYM2: Tag = Tag::new(*b"mym2");
const MYMR: Tag = Tag::new(*b"mymr");

/// Returns the legacy OpenType v1 script tag for an Indic or Myanmar v2 tag, if one exists.
#[inline]
pub(crate) const fn legacy_script_tag(script: Tag) -> Option<Tag> {
    match script {
        tags::DEV2 => Some(tags::DEVA),
        tags::BNG2 => Some(tags::BENG),
        tags::GJR2 => Some(tags::GUJR),
        tags::GUR2 => Some(tags::GURU),
        tags::KND2 => Some(tags::KNDA),
        tags::MLM2 => Some(tags::MLYM),
        tags::ORY2 => Some(tags::ORYA),
        tags::TML2 => Some(tags::TAML),
        tags::TEL2 => Some(tags::TELU),
        MYM2 => Some(MYMR),
        _ => None,
    }
}

/// Resolves an Indic/Myanmar v2 script tag to its legacy v1 tag when `GSUB` (or `GPOS`) carries
/// only the v1 tag, leaving `script` unchanged when neither is present (for `DFLT` fallback).
pub(crate) fn resolve_script_tag(
    gsub: Option<&Gsub<'_>>,
    gpos: Option<&Gpos<'_>>,
    script: Tag,
) -> Tag {
    let Some(v1) = legacy_script_tag(script) else {
        return script;
    };
    for layout in [gsub.map(|t| t.layout), gpos.map(|t| t.layout)]
        .into_iter()
        .flatten()
    {
        if layout.has_script(script) {
            return script;
        }
        if layout.has_script(v1) {
            return v1;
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

/// Performs in-place font-aware UAX #15 canonical composition (D117) for unblocked combining marks
/// when the starter or mark is unmapped (`.notdef`) and `cmap` provides the composed glyph.
///
/// Leaving pairs whose starter and mark are both mapped preserves font-driven `ccmp` / `GPOS`
/// mark positioning (including when callers explicitly disable `ccmp`). Checking `ccc != 0` skips
/// Hangul Jamo, which `complex::hangul::preprocess` handles separately.
pub(crate) fn compose_missing_marks(cmap: &Cmap<'_>, glyphs: &mut Vec<GlyphInfo>) {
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
            && let Some(composed) = rune_unicode::compose_canonical(glyphs[si].codepoint, g.codepoint)
            && let Some(composed_gid) = cmap.map(composed).filter(|&id| id != GlyphId::NOTDEF)
        {
            glyphs[si].codepoint = composed;
            glyphs[si].gid = composed_gid;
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
        Script::Lao => Tag::new(*b"lao "),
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
