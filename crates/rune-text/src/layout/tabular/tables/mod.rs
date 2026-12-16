//! Fail-closed OpenType table safety verification for tabular-digit substitution.
//!
//! Shaping the 10 uniform fills (`'0'..='9'`) and an order-2 De Bruijn sequence over `'0'..='9'`
//! exhaustively tests every single glyph and every adjacent pair (including `GPOS` PairPos and
//! legacy Format-0 `kern`). This module closes the remaining multi-glyph and contextual cases:
//! ligatures across mixed digits and separators (e.g. `1/2` under `frac` or `dlig`), contextual
//! GSUB/GPOS rules of length >= 3, mark/cursive attachments, and AAT state-machine tables
//! (`morx`/`mort`/`kerx`). Any table or rule that cannot be proven invariant to digit choice
//! returns `false` so the caller falls back to full shaping.


use rune_core::tok::{Family, TextStyle};
use skrifa::raw::tables::layout::{FeatureList, FeatureVariations, LookupFlag};
use skrifa::raw::{FontRef, TableProvider};
use skrifa::Tag;

mod context;
mod placement;
mod run;
mod subst;

use placement::verify_gpos;
use run::RunState;
use subst::verify_gsub;

/// Verifies that the OpenType/AAT tables of the font face used by one run cannot produce any
/// digit-dependent substitution or positioning beyond what the 10 uniform fills and order-2
/// De Bruijn probe already verified.
pub(super) fn verify_run_tables(
    font_data: &[u8],
    font_index: u32,
    run_mask: &[u8],
    style: TextStyle,
    family_defaults: &[([u8; 4], u16)],
    observed_digits: &[[u32; 10]],
    observed_fixed: &[(usize, u32)],
) -> bool {
    let Ok(font) = FontRef::from_index(font_data, font_index) else {
        return false;
    };
    // Reject AAT state-machine tables: their arbitrary state transitions are not bounded by
    // OpenType lookup structure.
    for aat in [b"morx", b"mort", b"kerx"] {
        if font.table_data(Tag::new(aat)).is_some() {
            return false;
        }
    }
    // Legacy TrueType `kern` is safe only when every subtable is strictly pairwise (no AAT
    // state-machine or cross-stream subtables).
    if font.table_data(Tag::new(b"kern")).is_some() {
        let Ok(kern) = font.kern() else { return false };
        for sub in kern.subtables() {
            let Ok(sub) = sub else { return false };
            if sub.is_state_machine() || sub.is_cross_stream() {
                return false;
            }
        }
    }

    let Some(mut state) = RunState::new(&font, run_mask, observed_digits, observed_fixed) else {
        return false;
    };

    let mark_class_def = match font.gdef() {
        Ok(gdef) => match gdef.glyph_class_def() {
            Some(Ok(cd)) => Some(cd),
            Some(Err(_)) => return false,
            None => None,
        },
        Err(_) => {
            if font.table_data(Tag::new(b"GDEF")).is_some() {
                return false;
            }
            None
        }
    };
    let no_marks = |st: &RunState| -> bool {
        let Some(cd) = &mark_class_def else { return true };
        st.pos_glyphs.iter().all(|gs| gs.iter().all(|&g| cd.get(g) != 3))
    };
    if !no_marks(&state) {
        return false;
    }

    let active_tags = active_feature_tags(style, family_defaults);

    if font.table_data(Tag::new(b"GSUB")).is_some() {
        let Ok(gsub) = font.gsub() else { return false };
        if !verify_gsub(&gsub, &active_tags, &mut state) {
            return false;
        }
        if !no_marks(&state) {
            return false;
        }
    }
    if !state.observed_accounted_for() {
        return false;
    }

    // For GPOS, use the exact final shaped digit glyphs as `cur_digit`.
    state.cur_digit.clone_from(&state.observed_digits);

    if font.table_data(Tag::new(b"GPOS")).is_some() {
        let Ok(gpos) = font.gpos() else { return false };
        if !verify_gpos(&gpos, &active_tags, &state) {
            return false;
        }
    }

    true
}

/// Active OpenType feature tags for plain Latin/Common LTR shaping in `style`, matching
/// HarfRust's defaults plus `shape.rs`'s overrides.
fn active_feature_tags(style: TextStyle, family_defaults: &[([u8; 4], u16)]) -> Vec<Tag> {
    let mut tags: Vec<Tag> = [
        b"abvm", b"blwm", b"calt", b"ccmp", b"clig", b"curs", b"dist", b"kern", b"liga", b"locl",
        b"ltra", b"ltrm", b"mark", b"mkmk", b"rand", b"rclt", b"rlig", b"rvrn",
    ]
    .into_iter()
    .map(Tag::new)
    .collect();

    for &(raw, value) in family_defaults {
        let tag = Tag::new(&raw);
        if value != 0 {
            if !tags.contains(&tag) {
                tags.push(tag);
            }
        } else {
            tags.retain(|&t| t != tag);
        }
    }
    for feat in crate::fonts::css::parse_css_feature_list(style.features).flatten() {
        let tag = Tag::new(&feat.tag);
        if feat.value != 0 {
            if !tags.contains(&tag) {
                tags.push(tag);
            }
        } else {
            tags.retain(|&t| t != tag);
        }
    }
    if matches!(style.family, Family::Mono | Family::SystemMono) {
        for off in [b"liga", b"clig", b"calt", b"dlig"].map(Tag::new) {
            tags.retain(|&t| t != off);
        }
    }
    tags
}

/// Collects sorted, deduplicated lookup indices referenced by any feature record matching
/// `active_tags`, including alternate feature tables in `FeatureVariations`.
fn collect_active_lookups(
    feature_list: &FeatureList<'_>,
    feature_variations: Option<Result<FeatureVariations<'_>, skrifa::raw::ReadError>>,
    active_tags: &[Tag],
) -> Option<Vec<u16>> {
    let data = feature_list.offset_data();
    let records = feature_list.feature_records();
    let mut active_feature_indices = Vec::new();
    let mut lookups = Vec::new();

    for (fi, rec) in records.iter().enumerate() {
        if !active_tags.contains(&rec.feature_tag()) {
            continue;
        }
        active_feature_indices.push(fi as u16);
        let feat = rec.feature(data).ok()?;
        for idx in feat.lookup_list_indices() {
            lookups.push(idx.get());
        }
    }

    if let Some(fv) = feature_variations {
        let fv = fv.ok()?;
        let fv_data = fv.offset_data();
        for rec in fv.feature_variation_records() {
            let Some(subst) = rec.feature_table_substitution(fv_data) else { continue };
            let subst = subst.ok()?;
            let s_data = subst.offset_data();
            for srec in subst.substitutions() {
                if !active_feature_indices.contains(&srec.feature_index()) {
                    continue;
                }
                let alt_off = srec.alternate_feature_offset().to_u32() as usize;
                let alt_bytes = s_data.slice(alt_off..)?;
                let feat = skrifa::raw::tables::layout::Feature::read(alt_bytes, Tag::new(b"    ")).ok()?;
                for idx in feat.lookup_list_indices() {
                    lookups.push(idx.get());
                }
            }
        }
    }

    rune_core::sort::small_sort_unstable_by(&mut lookups, |a, b| a < b);
    lookups.dedup();
    Some(lookups)
}

fn flag_skips_bases_or_ligs(flag: LookupFlag) -> bool {
    flag.contains(LookupFlag::IGNORE_BASE_GLYPHS) || flag.contains(LookupFlag::IGNORE_LIGATURES)
}
