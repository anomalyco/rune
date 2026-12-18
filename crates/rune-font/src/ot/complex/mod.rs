pub(crate) mod arabic;
pub(crate) mod hangul;
pub(crate) mod hebrew;
pub(crate) mod indic;
pub(crate) mod khmer;
pub(crate) mod myanmar;
pub(crate) mod thai_lao;
pub(crate) mod tibetan;
pub(crate) mod use_shaper;

use alloc::vec::Vec;
use core::ops::RangeInclusive;

use crate::be::{F2Dot14, Tag, tags, try_reserve, try_resize_fill, u16_at, u32_at};
use crate::cmap::Cmap;
use crate::error::FontError;
use crate::ot::context::{BufEdit, OuterContext};
use crate::ot::digest::{FirstGlyphDigest, NO_DIGEST};
use crate::ot::features::{MASK_FRAC_ALL, RangedPlan, TAG_RVRN};
use crate::ot::gdef::Gdef;
use crate::ot::gsub::Gsub;
use crate::ot::layout::{
    GlyphInfo, LayoutTable, LookupEntry, build_feature_subst_index, lookup_indexed_feature_subst,
    merge_feat_mask,
};
use crate::ot::shape::FeatureSetting;

pub use arabic::{JOINING_TABLE_BYTES, JoiningType, compute_joining_masks, joining_type};
pub use hangul::{compose_syllable, decompose_syllable, is_hangul_syllable};
pub use hebrew::modified_combining_class as hebrew_combining_class;
pub use indic::{IndicCategory, IndicScript, MAX_SYLLABLE_LEN, categorize as indic_category};
pub use thai_lao::modified_combining_class as thai_combining_class;
pub use tibetan::modified_combining_class as tibetan_combining_class;
pub use use_shaper::{USE_TABLE_BYTES, UseCategory, categorize as use_category};

pub(crate) const INSERTION_SORT_LIMIT: usize = 32;
const MAX_STAGED_LINKS: usize = 262_144;
const STAGED_MIN_CAP: usize = 64;
const STAGED_RESERVE_CHUNK: usize = 1024;
const STAGED_DEDUP_THRESHOLD: usize = 4096;

/// Runs script-specific preprocessing (decomposition, syllable segmentation, masks, reordering).
pub(crate) fn preprocess(
    shaper: ComplexShaper,
    script: Tag,
    cmap: &Cmap<'_>,
    outer: OuterContext<'_>,
    glyphs: &mut Vec<GlyphInfo>,
    scratch: &mut Vec<GlyphInfo>,
    has_thai_ot: bool,
    max_len: usize,
) -> Result<(), FontError> {
    match shaper {
        ComplexShaper::Default | ComplexShaper::Myanmar { is_v2: false } => Ok(()),
        ComplexShaper::Arabic { syriac } => {
            let chars = outer.chars();
            arabic::apply_masks_with_context(glyphs, chars.pre(), chars.post(), syriac);
            Ok(())
        }
        ComplexShaper::Hebrew => hebrew::reorder_marks(glyphs, scratch),
        ComplexShaper::Hangul => hangul::preprocess(cmap, glyphs, scratch, max_len),
        ComplexShaper::Indic { script, .. } => {
            indic::preprocess(cmap, glyphs, scratch, script, max_len)
        }
        ComplexShaper::ThaiLao { is_lao } => {
            thai_lao::preprocess(cmap, glyphs, scratch, is_lao, has_thai_ot, max_len)
        }
        ComplexShaper::Khmer => khmer::preprocess(cmap, glyphs, scratch, max_len),
        ComplexShaper::Myanmar { is_v2: true } => myanmar::preprocess(glyphs, scratch),
        ComplexShaper::Tibetan => tibetan::preprocess(cmap, glyphs, scratch, max_len),
        ComplexShaper::Use => {
            use_shaper::preprocess(script, cmap, outer, glyphs, scratch, max_len)
        }
    }
}

/// Runs staged `GSUB` lookups interleaved with any script-specific reorder/syllable-clear pauses.
pub(crate) fn run_gsub(
    shaper: ComplexShaper,
    script: Tag,
    cmap: &Cmap<'_>,
    gsub: Option<Gsub<'_>>,
    lookups: &[LookupEntry],
    digests: &[FirstGlyphDigest],
    gdef: Option<&Gdef<'_>>,
    outer: OuterContext<'_>,
    has_fraction: bool,
    glyphs: &mut Vec<GlyphInfo>,
    scratch: &mut Vec<GlyphInfo>,
    next_lig_id: &mut u16,
    edits: &mut Vec<BufEdit>,
    has_rphf: bool,
    max_len: usize,
    budget: &mut usize,
) -> Result<(), FontError> {
    let mut step =
        |stages: RangeInclusive<u8>, glyphs: &mut Vec<GlyphInfo>| -> Result<(), FontError> {
            let Some(gsub) = gsub else {
                return Ok(());
            };
            for &e in lookups {
                if !stages.contains(&e.stage)
                    || (!has_fraction && e.feat_mask != 0 && (e.feat_mask & !MASK_FRAC_ALL) == 0)
                {
                    continue;
                }
                let digest = if e.digest == NO_DIGEST {
                    None
                } else {
                    digests.get(e.digest as usize)
                };
                gsub.apply_lookup(
                    e.index,
                    e.value,
                    e.only_rtlm,
                    e.mask,
                    e.feat_mask,
                    digest,
                    gdef,
                    outer,
                    glyphs,
                    next_lig_id,
                    edits,
                    max_len,
                    budget,
                )?;
            }
            Ok(())
        };
    match shaper {
        ComplexShaper::Indic { script, is_v2 } => {
            step(0..=0, glyphs)?;
            indic::initial_reorder(glyphs, scratch, script, is_v2, has_rphf)?;
            step(1..=indic::FINAL_STAGE - 1, glyphs)?;
            indic::final_reorder(glyphs, scratch, script, has_rphf)?;
            step(indic::FINAL_STAGE..=indic::FINAL_STAGE, glyphs)?;
            clear_syllables(glyphs);
            step(indic::FINAL_STAGE + 1..=u8::MAX, glyphs)
        }
        ComplexShaper::Khmer => {
            step(0..=khmer::CLEAR_STAGE - 1, glyphs)?;
            clear_syllables(glyphs);
            step(khmer::CLEAR_STAGE..=u8::MAX, glyphs)
        }
        ComplexShaper::Myanmar { is_v2: true } => {
            step(0..=myanmar::REORDER_STAGE - 1, glyphs)?;
            myanmar::reorder(glyphs, scratch)?;
            step(myanmar::REORDER_STAGE..=myanmar::CLEAR_STAGE - 1, glyphs)?;
            clear_syllables(glyphs);
            step(myanmar::CLEAR_STAGE..=u8::MAX, glyphs)
        }
        ComplexShaper::Use => use_shaper::run_gsub(
            script, cmap, lookups, glyphs, scratch, has_rphf, max_len, step,
        ),
        _ => step(0..=u8::MAX, glyphs),
    }
}

/// Clears syllable IDs after a script's per-syllable shaping stage so presentation lookups and
/// cross-syllable context rules can match freely.
pub(crate) fn clear_syllables(glyphs: &mut [GlyphInfo]) {
    for g in glyphs {
        g.syllable = 0;
    }
}

/// Merges clusters across `start..end`, extending both boundaries to cover any adjacent glyphs
/// sharing the same original cluster (matching HarfBuzz `Buffer::try_merge_clusters`).
pub(crate) fn merge_cluster_range(glyphs: &mut [GlyphInfo], mut start: usize, end: usize) {
    let mut end = end.min(glyphs.len());
    if end.saturating_sub(start) < 2 {
        return;
    }
    let mut min_c = glyphs[start].cluster;
    for g in &glyphs[start + 1..end] {
        min_c = min_c.min(g.cluster);
    }
    if min_c != glyphs[end - 1].cluster {
        while end < glyphs.len() && glyphs[end - 1].cluster == glyphs[end].cluster {
            end += 1;
        }
    }
    if min_c != glyphs[start].cluster {
        while start > 0 && glyphs[start - 1].cluster == glyphs[start].cluster {
            start -= 1;
        }
    }
    for g in &mut glyphs[start..end] {
        g.cluster = min_c;
    }
}

/// Merges all glyph clusters in `slice` to the minimum cluster value present.
#[inline]
pub(crate) fn merge_clusters(slice: &mut [GlyphInfo]) {
    merge_cluster_range(slice, 0, slice.len());
}

/// Stably sorts contiguous runs of glyphs with non-zero class from `class_of`, using a counting
/// sort via `scratch` for long runs and merging clusters on any run whose order changes.
pub(crate) fn sort_marks_by_class(
    glyphs: &mut [GlyphInfo],
    scratch: &mut Vec<GlyphInfo>,
    class_of: fn(char) -> u8,
) -> Result<(), FontError> {
    sort_marks_by_class_with_merge(glyphs, scratch, class_of, true)
}

/// Variant of [`sort_marks_by_class`] that merges clusters only when `merge` is `true`: per moved
/// insertion interval `[b..=a]` (matching HarfRust `Buffer::sort` `buffer.rs:2188`) for runs up to
/// [`INSERTION_SORT_LIMIT`], and across the sorted run for the counting-sort fallback.
pub(crate) fn sort_marks_by_class_with_merge(
    glyphs: &mut [GlyphInfo],
    scratch: &mut Vec<GlyphInfo>,
    class_of: fn(char) -> u8,
    merge: bool,
) -> Result<(), FontError> {
    let n = glyphs.len();
    let mut i = 0usize;
    while i < n {
        if class_of(glyphs[i].codepoint) == 0 {
            i += 1;
            continue;
        }
        let start = i;
        while i < n && class_of(glyphs[i].codepoint) != 0 {
            i += 1;
        }
        let end = i;
        let run_len = end - start;
        if run_len < 2 {
            continue;
        }
        if run_len <= INSERTION_SORT_LIMIT {
            for a in (start + 1)..end {
                let key_cls = class_of(glyphs[a].codepoint);
                let mut b = a;
                while b > start && class_of(glyphs[b - 1].codepoint) > key_cls {
                    b -= 1;
                }
                if b != a {
                    if merge {
                        merge_cluster_range(glyphs, b, a + 1);
                    }
                    glyphs[b..=a].rotate_right(1);
                }
            }
        } else {
            let mut counts = [0usize; 256];
            let mut prev = 0u8;
            let mut sorted = true;
            for g in &glyphs[start..end] {
                let cls = class_of(g.codepoint);
                if cls < prev {
                    sorted = false;
                }
                prev = cls;
                counts[cls as usize] += 1;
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
                    let cls = class_of(g.codepoint) as usize;
                    glyphs[start + counts[cls]] = g;
                    counts[cls] += 1;
                }
                scratch.clear();
                if merge {
                    merge_cluster_range(glyphs, start, end);
                }
            }
        }
    }
    Ok(())
}

/// Stably sorts `syl` by `GlyphInfo::indic_pos` (all Indic and Myanmar position tags lie in
/// `0..16`), using in-place insertion sort for short slices and a stable counting sort via
/// `scratch` otherwise.
///
/// Returns `true` when at least one glyph moved.
pub(crate) fn sort_by_indic_pos(
    syl: &mut [GlyphInfo],
    scratch: &mut Vec<GlyphInfo>,
) -> Result<bool, FontError> {
    let len = syl.len();
    if len < 2 {
        return Ok(false);
    }
    if len <= INSERTION_SORT_LIMIT {
        let mut changed = false;
        for a in 1..len {
            let key = syl[a];
            let mut b = a;
            while b > 0 && syl[b - 1].indic_pos > key.indic_pos {
                syl[b] = syl[b - 1];
                b -= 1;
                changed = true;
            }
            syl[b] = key;
        }
        return Ok(changed);
    }
    let mut counts = [0usize; 16];
    let mut prev = 0u8;
    let mut sorted = true;
    for g in syl.iter() {
        let pos = g.indic_pos.min(15);
        debug_assert!(g.indic_pos < 16, "indic_pos out of counting-sort range");
        if pos < prev {
            sorted = false;
        }
        prev = pos;
        counts[pos as usize] += 1;
    }
    if sorted {
        return Ok(false);
    }
    let mut total = 0usize;
    for c in &mut counts {
        let count = *c;
        *c = total;
        total += count;
    }
    scratch.clear();
    try_reserve(scratch, len)?;
    scratch.extend_from_slice(syl);
    for &g in scratch.iter() {
        let pos = g.indic_pos.min(15) as usize;
        syl[counts[pos]] = g;
        counts[pos] += 1;
    }
    scratch.clear();
    Ok(true)
}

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
    /// Khmer conjoining form applied to glyphs following reordered `Coeng + Ro`.
    pub const CFAR: u32 = 1 << 23;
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
    /// Thai (`thai`, `is_lao = false`) or Lao (`lao `, `is_lao = true`) shaper.
    ThaiLao { is_lao: bool },
    /// Khmer (`khmr`) syllable shaper (split matras, `Coeng + Ro` reordering, `cfar` masks).
    Khmer,
    /// Myanmar shaper (`mym2` when `is_v2 = true`; legacy pre-spec `mymr` when `is_v2 = false`,
    /// which skips `mym2` syllable reordering to match HarfBuzz).
    Myanmar { is_v2: bool },
    /// Tibetan (`tibt`) vowel decomposition, mark ordering, and `abvs`/`blws` shaper.
    Tibetan,
    /// Universal Shaping Engine (USE) shaper (Balinese, Javanese, Tai Tham, Grantha, etc.).
    Use,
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
            tags::DEVA => Self::Indic {
                script: IndicScript::Devanagari,
                is_v2: false,
            },
            tags::DEV2 => Self::Indic {
                script: IndicScript::Devanagari,
                is_v2: true,
            },
            tags::BENG => Self::Indic {
                script: IndicScript::Bengali,
                is_v2: false,
            },
            tags::BNG2 => Self::Indic {
                script: IndicScript::Bengali,
                is_v2: true,
            },
            tags::GURU => Self::Indic {
                script: IndicScript::Gurmukhi,
                is_v2: false,
            },
            tags::GUR2 => Self::Indic {
                script: IndicScript::Gurmukhi,
                is_v2: true,
            },
            tags::GUJR => Self::Indic {
                script: IndicScript::Gujarati,
                is_v2: false,
            },
            tags::GJR2 => Self::Indic {
                script: IndicScript::Gujarati,
                is_v2: true,
            },
            tags::ORYA => Self::Indic {
                script: IndicScript::Oriya,
                is_v2: false,
            },
            tags::ORY2 => Self::Indic {
                script: IndicScript::Oriya,
                is_v2: true,
            },
            tags::TAML => Self::Indic {
                script: IndicScript::Tamil,
                is_v2: false,
            },
            tags::TML2 => Self::Indic {
                script: IndicScript::Tamil,
                is_v2: true,
            },
            tags::TELU => Self::Indic {
                script: IndicScript::Telugu,
                is_v2: false,
            },
            tags::TEL2 => Self::Indic {
                script: IndicScript::Telugu,
                is_v2: true,
            },
            tags::KNDA => Self::Indic {
                script: IndicScript::Kannada,
                is_v2: false,
            },
            tags::KND2 => Self::Indic {
                script: IndicScript::Kannada,
                is_v2: true,
            },
            tags::MLYM => Self::Indic {
                script: IndicScript::Malayalam,
                is_v2: false,
            },
            tags::MLM2 => Self::Indic {
                script: IndicScript::Malayalam,
                is_v2: true,
            },
            tags::SINH => Self::Indic {
                script: IndicScript::Sinhala,
                is_v2: true,
            },
            tags::THAI => Self::ThaiLao { is_lao: false },
            tags::LAO => Self::ThaiLao { is_lao: true },
            tags::KHMR => Self::Khmer,
            tags::MYM2 => Self::Myanmar { is_v2: true },
            tags::MYMR => Self::Myanmar { is_v2: false },
            tags::TIBT => Self::Tibetan,
            s if use_shaper::is_use_script(s) => Self::Use,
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
            Self::ThaiLao { .. } => thai_lao::gsub_feature_stage(tag),
            Self::Khmer => khmer::gsub_feature_stage(tag),
            Self::Myanmar { is_v2 } => myanmar::gsub_feature_stage(tag, is_v2),
            Self::Tibetan => tibetan::gsub_feature_stage(tag),
            Self::Use => use_shaper::gsub_feature_stage(tag, is_rtl),
        }
    }

    fn gpos_stage(self, tag: Tag) -> Option<(u8, u32)> {
        match self {
            Self::Default => None,
            Self::Arabic { .. } => arabic::gpos_feature_stage(tag),
            Self::Hebrew => hebrew::gpos_feature_stage(tag),
            Self::Hangul => hangul::gpos_feature_stage(tag),
            Self::Indic { .. } => indic::gpos_feature_stage(tag),
            Self::ThaiLao { .. } => thai_lao::gpos_feature_stage(tag),
            Self::Khmer => khmer::gpos_feature_stage(tag),
            Self::Myanmar { is_v2 } => myanmar::gpos_feature_stage(tag, is_v2),
            Self::Tibetan => tibetan::gpos_feature_stage(tag),
            Self::Use => use_shaper::gpos_feature_stage(tag),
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
    languages: &[Tag],
    is_rtl: bool,
    features: &[FeatureSetting],
    ranged: &RangedPlan,
    var_index: Option<Option<u32>>,
    coords: &[F2Dot14],
    out: &mut Vec<LookupEntry>,
) -> Result<bool, FontError> {
    out.clear();
    let Some(lang_sys) = layout.find_lang_sys_any(script, languages) else {
        return Ok(false);
    };
    let feature_count = u16_at(layout.feature_list, 0).unwrap_or(0) as usize;
    let valid_features = feature_count.min(layout.feature_list.len() / 6);
    if valid_features == 0 {
        return Ok(false);
    }
    let mut seen_stack = [0u64; 16];
    let mut seen_heap = Vec::new();
    let seen: &mut [u64] = if valid_features <= 1024 {
        &mut seen_stack
    } else {
        try_resize_fill(&mut seen_heap, valid_features.div_ceil(64), 0u64)?;
        &mut seen_heap
    };
    let mut mark_seen = |fi: u16| -> bool {
        let idx = fi as usize;
        if idx >= valid_features {
            return false;
        }
        let word = &mut seen[idx >> 6];
        let bit = 1u64 << (idx & 63);
        if (*word & bit) != 0 {
            return false;
        }
        *word |= bit;
        true
    };

    let subst_table = layout.resolve_feature_subst(var_index, coords);
    let subst_index = match subst_table {
        Some(st) => build_feature_subst_index(st)?,
        None => Vec::new(),
    };
    let mut remaining_links = MAX_STAGED_LINKS;
    let mut dedup_at = STAGED_DEDUP_THRESHOLD;
    let mut has_kern = false;

    let req_idx = u16_at(lang_sys, 2).unwrap_or(0xFFFF);
    if req_idx != 0xFFFF && mark_seen(req_idx) {
        has_kern |= add_staged_feature(
            layout,
            shaper,
            is_gpos,
            req_idx,
            true,
            is_rtl,
            features,
            ranged,
            subst_table,
            &subst_index,
            &mut remaining_links,
            &mut dedup_at,
            out,
        )?;
    }
    let feat_count = u16_at(lang_sys, 4).unwrap_or(0) as usize;
    let max_feats = lang_sys.len().saturating_sub(6) / 2;
    for i in 0..feat_count.min(max_feats) {
        if remaining_links == 0 {
            break;
        }
        if let Some(fi) = u16_at(lang_sys, 6 + i * 2)
            && mark_seen(fi)
        {
            has_kern |= add_staged_feature(
                layout,
                shaper,
                is_gpos,
                fi,
                false,
                is_rtl,
                features,
                ranged,
                subst_table,
                &subst_index,
                &mut remaining_links,
                &mut dedup_at,
                out,
            )?;
        }
    }

    dedup_staged_lookups(out);
    Ok(has_kern)
}

fn dedup_staged_lookups(out: &mut Vec<LookupEntry>) {
    if out.len() < 2 {
        return;
    }
    rune_alloc::sort::small_sort_unstable_by(out, |a, b| {
        (a.stage, a.index, a.value, a.feat_mask) < (b.stage, b.index, b.value, b.feat_mask)
    });
    let mut write = 0usize;
    for read in 0..out.len() {
        let entry = out[read];
        if write > 0
            && out[write - 1].stage == entry.stage
            && out[write - 1].index == entry.index
            && (out[write - 1].value == entry.value
                || (out[write - 1].feat_mask == 0 && entry.feat_mask == 0))
        {
            out[write - 1].only_rtlm &= entry.only_rtlm;
            out[write - 1].mask = if out[write - 1].mask == 0 || entry.mask == 0 {
                0
            } else {
                out[write - 1].mask | entry.mask
            };
            out[write - 1].feat_mask = merge_feat_mask(out[write - 1].feat_mask, entry.feat_mask);
            if out[write - 1].value == 0 {
                out[write - 1].value = entry.value;
            }
        } else {
            out[write] = entry;
            write += 1;
        }
    }
    out.truncate(write);
}

fn add_staged_feature<'a>(
    layout: &LayoutTable<'a>,
    shaper: ComplexShaper,
    is_gpos: bool,
    feature_idx: u16,
    required: bool,
    is_rtl: bool,
    features: &[FeatureSetting],
    ranged: &RangedPlan,
    subst_table: Option<&'a [u8]>,
    subst_index: &[(u16, u16, u32)],
    remaining_links: &mut usize,
    dedup_at: &mut usize,
    out: &mut Vec<LookupEntry>,
) -> Result<bool, FontError> {
    let Some(count) = u16_at(layout.feature_list, 0) else {
        return Ok(false);
    };
    if feature_idx >= count || *remaining_links == 0 {
        return Ok(false);
    }
    let Some(raw_tag) = u32_at(layout.feature_list, 2 + feature_idx as usize * 6) else {
        return Ok(false);
    };
    let tag = Tag::from_u32(raw_tag);
    let user_val = features.iter().rev().find(|s| s.tag == tag).map(|s| s.value);
    if !ranged.is_ranged_tag(tag) && user_val == Some(0) {
        return Ok(false);
    }
    let spec = if is_gpos {
        shaper.gpos_stage(tag)
    } else if tag == TAG_RVRN {
        Some((0, 0))
    } else {
        shaper.gsub_stage(tag, is_rtl)
    };
    let fallback_stage = if is_gpos { 1 } else { 20 };
    let frac_mask = ranged.auto_frac_mask(tag);
    let (stage, mask, base_feat_mask) = match (spec, user_val, required, ranged.is_ranged_tag(tag), frac_mask != 0) {
        (Some((st, mk)), _, _, _, _) => (st, mk, frac_mask),
        (None, Some(_), _, _, _) | (None, _, _, true, _) => (fallback_stage, 0, 0),
        (None, None, true, false, _) => (0, 0, 0),
        (None, None, false, false, true) => (fallback_stage, 0, frac_mask),
        (None, None, false, false, false) => return Ok(false),
    };
    let Some(feat) = subst_table
        .and_then(|st| lookup_indexed_feature_subst(st, subst_index, feature_idx))
        .or_else(|| layout.feature_table(feature_idx, None))
    else {
        return Ok(false);
    };
    let lc = (u16_at(feat, 2).unwrap_or(0) as usize).min(feat.len().saturating_sub(4) / 2);
    let mut added_any = false;
    let push_mode = |value: u32,
                     feat_mask: u64,
                     rem: &mut usize,
                     dedup_at: &mut usize,
                     out: &mut Vec<LookupEntry>,
                     added: &mut bool|
     -> Result<(), FontError> {
        let take = lc.min(*rem);
        *rem -= take;
        let mut offset = 0usize;
        while offset < take {
            let end = (offset + STAGED_RESERVE_CHUNK).min(take);
            for i in offset..end {
                if let Some(li) = u16_at(feat, 4 + i * 2)
                    && li < layout.lookup_count
                {
                    if out.len() == out.capacity() {
                        let required_len = out.len().saturating_add(end - i);
                        let max_cap = out
                            .len()
                            .saturating_add(*rem)
                            .saturating_add(take - i)
                            .min(MAX_STAGED_LINKS)
                            .max(required_len);
                        let grow_to = required_len
                            .max(out.capacity().saturating_mul(2))
                            .max(STAGED_MIN_CAP)
                            .min(max_cap);
                        try_reserve(out, grow_to - out.len())?;
                    }
                    out.push(LookupEntry {
                        index: li,
                        digest: NO_DIGEST,
                        value,
                        only_rtlm: tag == tags::RTLM,
                        mask,
                        feat_mask,
                        stage,
                    });
                    *added = true;
                }
            }
            if out.len() >= *dedup_at {
                dedup_staged_lookups(out);
                *dedup_at = out.len().saturating_mul(2).max(STAGED_DEDUP_THRESHOLD);
            }
            offset = end;
        }
        Ok(())
    };
    if ranged.is_ranged_tag(tag) {
        for slot in &ranged.slots {
            if slot.tag == tag {
                push_mode(slot.value, slot.bit, remaining_links, dedup_at, out, &mut added_any)?;
            }
        }
    } else {
        push_mode(
            user_val.unwrap_or(1), base_feat_mask, remaining_links, dedup_at, out, &mut added_any,
        )?;
    }
    Ok(tag == tags::KERN && added_any)
}
