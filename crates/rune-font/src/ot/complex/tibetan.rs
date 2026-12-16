//! OpenType Tibetan (`tibt`) shaper: precomposed/discouraged vowel decomposition, modified
//! canonical combining-class ordering (matching HarfBuzz), and `abvs`/`blws`/`abvm`/`blwm` routing.

use alloc::vec::Vec;

use crate::be::{GlyphId, Tag, tags, try_reserve};
use crate::cmap::Cmap;
use crate::error::FontError;
use crate::ot::complex::sort_marks_by_class;
use crate::ot::layout::GlyphInfo;

/// Returns the Tibetan-modified canonical combining class (matches HarfBuzz).
///
/// Orders `U+0F39` (`TSA -PHRU`, `127`) before vowel signs, `U+0F71` (`AA`, `129`) first,
/// `U+0F74` (`U`, `131`) before `U+0F72`/`U+0F7A..=U+0F7D`/`U+0F80` (`132`), and `U+0FC6`
/// (`PADMA`, `254`) after vowel marks while leaving subjoined consonants (`CCC = 0`) in place.
#[inline]
pub fn modified_combining_class(ch: char) -> u8 {
    match ch {
        '\u{0FC6}' => 254,
        '\u{0F39}' => 127,
        _ => match rune_unicode::canonical_combining_class(ch) {
            130 => 132,
            132 => 131,
            other => other,
        },
    }
}

fn vowel_decomposition(ch: char) -> Option<(&'static [char], Option<&'static [char]>)> {
    match ch {
        '\u{0F73}' => Some((&['\u{0F71}', '\u{0F72}'], None)),
        '\u{0F75}' => Some((&['\u{0F71}', '\u{0F74}'], None)),
        '\u{0F76}' => Some((&['\u{0FB2}', '\u{0F80}'], None)),
        '\u{0F77}' => Some((
            &['\u{0FB2}', '\u{0F71}', '\u{0F80}'],
            Some(&['\u{0FB2}', '\u{0F81}']),
        )),
        '\u{0F78}' => Some((&['\u{0FB3}', '\u{0F80}'], None)),
        '\u{0F79}' => Some((
            &['\u{0FB3}', '\u{0F71}', '\u{0F80}'],
            Some(&['\u{0FB3}', '\u{0F81}']),
        )),
        '\u{0F81}' => Some((&['\u{0F71}', '\u{0F80}'], None)),
        _ => None,
    }
}

fn map_parts(cmap: &Cmap<'_>, parts: &'static [char]) -> Option<(&'static [char], [GlyphId; 3])> {
    let mut gids = [GlyphId::NOTDEF; 3];
    for (idx, &ch) in parts.iter().enumerate() {
        gids[idx] = cmap.map(ch).filter(|&id| id != GlyphId::NOTDEF)?;
    }
    Some((parts, gids))
}

fn mapped_decomposition(cmap: &Cmap<'_>, ch: char) -> Option<(&'static [char], [GlyphId; 3])> {
    let (primary, fallback) = vowel_decomposition(ch)?;
    map_parts(cmap, primary).or_else(|| fallback.and_then(|fb| map_parts(cmap, fb)))
}

/// Decomposes compound Tibetan vowel signs (`U+0F73`, `U+0F75..=U+0F79`, `U+0F81`) when their
/// component glyphs exist in `cmap`, then reorders contiguous combining marks via
/// [`modified_combining_class`].
pub(crate) fn preprocess(
    cmap: &Cmap<'_>,
    glyphs: &mut Vec<GlyphInfo>,
    scratch: &mut Vec<GlyphInfo>,
    max_len: usize,
) -> Result<(), FontError> {
    if glyphs
        .iter()
        .any(|g| vowel_decomposition(g.codepoint).is_some())
    {
        let mut out_len = 0usize;
        for &g in glyphs.iter() {
            let add = mapped_decomposition(cmap, g.codepoint).map_or(1, |(p, _)| p.len());
            out_len = out_len
                .checked_add(add)
                .ok_or(FontError::ExpansionLimitExceeded)?;
            if out_len > max_len {
                return Err(FontError::ExpansionLimitExceeded);
            }
        }
        if out_len > glyphs.len() {
            scratch.clear();
            try_reserve(scratch, out_len)?;
            for &g in glyphs.iter() {
                if let Some((parts, gids)) = mapped_decomposition(cmap, g.codepoint) {
                    for (idx, &ch) in parts.iter().enumerate() {
                        scratch.push(GlyphInfo {
                            gid: gids[idx],
                            codepoint: ch,
                            ..g
                        });
                    }
                } else {
                    scratch.push(g);
                }
            }
            core::mem::swap(glyphs, scratch);
            scratch.clear();
        }
    }
    sort_marks_by_class(glyphs, scratch, modified_combining_class)
}

/// Returns `Some((stage, mask))` for a default-enabled Tibetan `GSUB` feature tag.
pub(crate) fn gsub_feature_stage(tag: Tag) -> Option<(u8, u32)> {
    match tag {
        tags::CCMP | tags::LOCL => Some((0, 0)),
        tags::ABVS | tags::BLWS => Some((1, 0)),
        tags::RLIG | tags::RCLT | tags::CALT | tags::LIGA | tags::CLIG => Some((2, 0)),
        _ => None,
    }
}

/// Returns `Some((stage, mask))` for a default-enabled Tibetan `GPOS` feature tag.
pub(crate) fn gpos_feature_stage(tag: Tag) -> Option<(u8, u32)> {
    match tag {
        tags::DIST | tags::ABVM | tags::BLWM | tags::KERN | tags::MARK | tags::MKMK => Some((0, 0)),
        _ => None,
    }
}
