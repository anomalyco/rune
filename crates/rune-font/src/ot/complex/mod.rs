pub(crate) mod arabic;
pub(crate) mod hangul;
pub(crate) mod hebrew;
pub(crate) mod indic;

use alloc::vec::Vec;

use crate::be::{F2Dot14, Tag, tags, try_reserve, u16_at, u32_at};
use crate::error::FontError;
use crate::ot::layout::{LayoutTable, LookupEntry};
use crate::ot::shape::FeatureSetting;

pub(crate) use indic::FINAL_STAGE as INDIC_FINAL_STAGE;
pub use arabic::{JOINING_TABLE_BYTES, JoiningType, compute_joining_masks, joining_type};
pub use hangul::{compose_syllable, decompose_syllable, is_hangul_syllable};
pub use hebrew::modified_combining_class as hebrew_combining_class;
pub use indic::{IndicCategory, IndicScript, MAX_SYLLABLE_LEN, categorize as indic_category};

/// Non-overlapping per-glyph OpenType feature bitmasks stored on [`crate::ShapeBuffer`].
///
/// A lookup with `mask == 0` applies globally to every glyph; a non-zero mask restricts the
/// lookup to glyphs whose `mask` shares at least one bit.
pub mod glyph_mask {
    // Arabic / Syriac joining forms.
    pub const ISOL: u32 = 1 << 0;
    pub const FINA: u32 = 1 << 1;
    pub const FIN2: u32 = 1 << 2;
    pub const FIN3: u32 = 1 << 3;
    pub const MEDI: u32 = 1 << 4;
    pub const MED2: u32 = 1 << 5;
    pub const INIT: u32 = 1 << 6;

    // Hangul Jamo positional forms.
    pub const LJMO: u32 = 1 << 8;
    pub const VJMO: u32 = 1 << 9;
    pub const TJMO: u32 = 1 << 10;

    // Indic basic and presentation forms.
    pub const RPHF: u32 = 1 << 12;
    pub const PREF: u32 = 1 << 13;
    pub const BLWF: u32 = 1 << 14;
    pub const ABVF: u32 = 1 << 15;
    pub const HALF: u32 = 1 << 16;
    pub const PSTF: u32 = 1 << 17;
    pub const VATU: u32 = 1 << 18;
    pub const CJCT: u32 = 1 << 19;
    pub const RKRF: u32 = 1 << 20;
    pub const NUKT: u32 = 1 << 21;
    pub const AKHN: u32 = 1 << 22;
    pub const PRES: u32 = 1 << 24;
    pub const ABVS: u32 = 1 << 25;
    pub const BLWS: u32 = 1 << 26;
    pub const PSTS: u32 = 1 << 27;
    pub const HALN: u32 = 1 << 28;

    // Selective `calt` gate used by Hangul to keep `calt` off decomposed Jamo runs.
    pub const CALT: u32 = 1 << 30;
}

/// Script-specific shaping engine selected automatically from [`crate::ShapePlan::script`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ComplexShaper {
    /// Default fast path for Latin, Greek, Cyrillic, CJK, `DFLT`, and other non-complex scripts.
    #[default]
    Default,
    /// Arabic (`arab`) or Syriac (`syrc`, `syriac = true`) cursive joining shaper.
    Arabic { syriac: bool },
    /// Hebrew (`hebr`) canonical combining-mark ordering shaper.
    Hebrew,
    /// Hangul (`hang` / `jamo`) Jamo composition/decomposition shaper.
    Hangul,
    /// Indic syllable shaper (`is_v2 = true` for v2 tags like `dev2`/`bng2`/`sinh`).
    Indic { script: IndicScript, is_v2: bool },
}

impl ComplexShaper {
    /// Selects the complex shaper for an OpenType four-byte `script` tag.
    #[inline]
    pub const fn from_script(script: Tag) -> Self {
        match script {
            tags::ARAB => Self::Arabic { syriac: false },
            tags::SYRC => Self::Arabic { syriac: true },
            tags::HEBR => Self::Hebrew,
            tags::HANG | tags::JAMO => Self::Hangul,
            tags::DEVA => Self::Indic { script: IndicScript::Devanagari, is_v2: false },
            tags::DEV2 => Self::Indic { script: IndicScript::Devanagari, is_v2: true },
            tags::BENG => Self::Indic { script: IndicScript::Bengali, is_v2: false },
            tags::BNG2 => Self::Indic { script: IndicScript::Bengali, is_v2: true },
            tags::GURU => Self::Indic { script: IndicScript::Gurmukhi, is_v2: false },
            tags::GUR2 => Self::Indic { script: IndicScript::Gurmukhi, is_v2: true },
            tags::GUJR => Self::Indic { script: IndicScript::Gujarati, is_v2: false },
            tags::GJR2 => Self::Indic { script: IndicScript::Gujarati, is_v2: true },
            tags::ORYA => Self::Indic { script: IndicScript::Oriya, is_v2: false },
            tags::ORY2 => Self::Indic { script: IndicScript::Oriya, is_v2: true },
            tags::TAML => Self::Indic { script: IndicScript::Tamil, is_v2: false },
            tags::TML2 => Self::Indic { script: IndicScript::Tamil, is_v2: true },
            tags::TELU => Self::Indic { script: IndicScript::Telugu, is_v2: false },
            tags::TEL2 => Self::Indic { script: IndicScript::Telugu, is_v2: true },
            tags::KNDA => Self::Indic { script: IndicScript::Kannada, is_v2: false },
            tags::KND2 => Self::Indic { script: IndicScript::Kannada, is_v2: true },
            tags::MLYM => Self::Indic { script: IndicScript::Malayalam, is_v2: false },
            tags::MLM2 => Self::Indic { script: IndicScript::Malayalam, is_v2: true },
            tags::SINH => Self::Indic { script: IndicScript::Sinhala, is_v2: true },
            _ => Self::Default,
        }
    }

    fn gsub_stage(self, tag: Tag, is_rtl: bool) -> Option<(u8, u32)> {
        match self {
            Self::Default => None,
            Self::Arabic { syriac } => arabic::gsub_feature_stage(tag, syriac, is_rtl),
            Self::Hebrew => hebrew::gsub_feature_stage(tag, is_rtl),
            Self::Hangul => hangul::gsub_feature_stage(tag),
            Self::Indic { .. } => indic::gsub_feature_stage(tag),
        }
    }

    fn gpos_stage(self, tag: Tag) -> Option<(u8, u32)> {
        match self {
            Self::Default => None,
            Self::Arabic { .. } => arabic::gpos_feature_stage(tag),
            Self::Hebrew => hebrew::gpos_feature_stage(tag),
            Self::Hangul => hangul::gpos_feature_stage(tag),
            Self::Indic { .. } => indic::gpos_feature_stage(tag),
        }
    }
}

/// Collects stage-ordered, deduplicated lookups for a complex script from `GSUB` or `GPOS`.
///
/// Returns `true` when at least one `kern` feature lookup was enabled and collected.
pub(crate) fn collect_staged_lookups(
    layout: &LayoutTable<'_>,
    shaper: ComplexShaper,
    is_gpos: bool,
    script: Tag,
    language: Option<Tag>,
    is_rtl: bool,
    features: &[FeatureSetting],
    coords: &[F2Dot14],
    out: &mut Vec<LookupEntry>,
) -> Result<bool, FontError> {
    out.clear();
    let Some(lang_sys) = layout.find_lang_sys(script, language) else {
        return Ok(false);
    };
    let subst_table = layout.matching_feature_subst(coords);
    let mut has_kern = false;

    let req_idx = u16_at(lang_sys, 2).unwrap_or(0xFFFF);
    if req_idx != 0xFFFF {
        has_kern |= add_staged_feature(
            layout, shaper, is_gpos, req_idx, true, is_rtl, features, subst_table, out,
        )?;
    }
    let feat_count = u16_at(lang_sys, 4).unwrap_or(0) as usize;
    let max_feats = lang_sys.len().saturating_sub(6) / 2;
    for i in 0..feat_count.min(max_feats) {
        if let Some(fi) = u16_at(lang_sys, 6 + i * 2) {
            has_kern |= add_staged_feature(
                layout, shaper, is_gpos, fi, false, is_rtl, features, subst_table, out,
            )?;
        }
    }

    out.sort_unstable_by_key(|e| (e.stage, e.index));
    let mut write = 0usize;
    for read in 0..out.len() {
        let entry = out[read];
        if entry.index >= layout.lookup_count {
            continue;
        }
        if write > 0
            && out[write - 1].stage == entry.stage
            && out[write - 1].index == entry.index
        {
            out[write - 1].only_rtlm &= entry.only_rtlm;
            out[write - 1].mask = if out[write - 1].mask == 0 || entry.mask == 0 {
                0
            } else {
                out[write - 1].mask | entry.mask
            };
            if out[write - 1].value == 0 {
                out[write - 1].value = entry.value;
            }
        } else {
            out[write] = entry;
            write += 1;
        }
    }
    out.truncate(write);
    Ok(has_kern)
}

fn add_staged_feature(
    layout: &LayoutTable<'_>,
    shaper: ComplexShaper,
    is_gpos: bool,
    feature_idx: u16,
    required: bool,
    is_rtl: bool,
    features: &[FeatureSetting],
    subst_table: Option<&[u8]>,
    out: &mut Vec<LookupEntry>,
) -> Result<bool, FontError> {
    let Some(count) = u16_at(layout.feature_list, 0) else {
        return Ok(false);
    };
    if feature_idx >= count {
        return Ok(false);
    }
    let base = 2 + feature_idx as usize * 6;
    let Some(raw_tag) = u32_at(layout.feature_list, base) else {
        return Ok(false);
    };
    let tag = Tag::from_u32(raw_tag);
    let user_val = features.iter().rev().find(|s| s.tag == tag).map(|s| s.value);
    if user_val == Some(0) {
        return Ok(false);
    }
    let spec = if is_gpos {
        shaper.gpos_stage(tag)
    } else {
        shaper.gsub_stage(tag, is_rtl)
    };
    let (stage, mask, value) = match (spec, user_val, required) {
        (Some((st, mk)), Some(v), _) => (st, mk, v),
        (Some((st, mk)), None, _) => (st, mk, 1),
        (None, Some(v), _) => (if is_gpos { 1 } else { 20 }, 0, v),
        (None, None, true) => (0, 0, 1),
        (None, None, false) => return Ok(false),
    };
    let Some(feat) = layout.feature_table(feature_idx, subst_table) else {
        return Ok(false);
    };
    let lc = u16_at(feat, 2).unwrap_or(0) as usize;
    let take = lc.min(feat.len().saturating_sub(4) / 2);
    try_reserve(out, take)?;
    for i in 0..take {
        if let Some(li) = u16_at(feat, 4 + i * 2) {
            out.push(LookupEntry {
                index: li,
                value,
                only_rtlm: tag == tags::RTLM,
                mask,
                stage,
            });
        }
    }
    Ok(tag == tags::KERN && take > 0)
}
