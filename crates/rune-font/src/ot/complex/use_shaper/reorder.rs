//! Universal Shaping Engine (USE) per-syllable masks, substitution recording, dotted-circle
//! insertion, and `R` / `VPre` / `VMPre` reordering (matching `harfrust` 0.15.0 `use_.rs`).

use alloc::vec::Vec;

use crate::be::{GlyphId, try_reserve};
use crate::cmap::Cmap;
use crate::error::FontError;
use crate::ot::complex::{INSERTION_SORT_LIMIT, glyph_mask, merge_cluster_range};
use crate::ot::layout::GlyphInfo;

use super::syllable::{SyllableType, next_syllable};
use super::table::cat;

const DOTTED_CIRCLE: char = '\u{25CC}';

/// Bitmask covering the four USE topographical features (`isol`, `init`, `medi`, `fina`).
pub(super) const TOPO_ALL: u32 =
    glyph_mask::ISOL | glyph_mask::INIT | glyph_mask::MEDI | glyph_mask::FINA;

/// Copies the preceding glyph's joining-form mask onto each Mongolian free variation selector
/// (`U+180B..=U+180D`, `U+180F`), matching `harfrust` `arabic.rs::mongolian_variation_selectors`.
pub(super) fn copy_mongolian_vs_masks(glyphs: &mut [GlyphInfo]) {
    let Some((first, rest)) = glyphs.split_first_mut() else {
        return;
    };
    let mut action = first.mask & TOPO_ALL;
    for g in rest {
        if matches!(g.codepoint as u32, 0x180B..=0x180D | 0x180F) {
            g.mask = (g.mask & !TOPO_ALL) | action;
        }
        action = g.mask & TOPO_ALL;
    }
}

/// Sets `glyph_mask::RPHF` on the first glyph of each syllable when it starts with `R`, or the
/// first `min(3, len)` glyphs otherwise (matching HarfBuzz `setup_rphf_mask`).
pub(super) fn setup_rphf_mask(glyphs: &mut [GlyphInfo], has_rphf: bool) {
    if !has_rphf {
        return;
    }
    let mut start = 0usize;
    while start < glyphs.len() {
        let end = next_syllable(glyphs, start);
        let limit = if glyphs[start].indic_cat == cat::R {
            1
        } else {
            (end - start).min(3)
        };
        for g in &mut glyphs[start..start + limit] {
            g.mask |= glyph_mask::RPHF;
        }
        start = end;
    }
}

/// Assigns syllable-level `isol`/`init`/`medi`/`fina` masks for non-Arabic-joining USE scripts
/// across contiguous runs of non-hieroglyph, non-`NonCluster` syllables.
pub(super) fn setup_topographical_masks(glyphs: &mut [GlyphInfo], topo_masks: u32) {
    if topo_masks == 0 {
        return;
    }
    let form_masks = [
        topo_masks & glyph_mask::ISOL,
        topo_masks & glyph_mask::INIT,
        topo_masks & glyph_mask::MEDI,
        topo_masks & glyph_mask::FINA,
    ];
    let other = !topo_masks;
    let mut last_start = 0usize;
    let mut last_form: Option<usize> = None;
    let mut start = 0usize;
    while start < glyphs.len() {
        let end = next_syllable(glyphs, start);
        let kind = glyphs[start].syllable & 0x0F;
        if kind == SyllableType::HieroglyphCluster as u8 || kind == SyllableType::NonCluster as u8 {
            last_form = None;
        } else {
            let join = matches!(last_form, Some(0 | 3));
            if join {
                let prev_form = if last_form == Some(3) { 2 } else { 1 };
                for g in &mut glyphs[last_start..start] {
                    g.mask = (g.mask & other) | form_masks[prev_form];
                }
            }
            let cur_form = if join { 3 } else { 0 };
            last_form = Some(cur_form);
            for g in &mut glyphs[start..end] {
                g.mask = (g.mask & other) | form_masks[cur_form];
            }
        }
        last_start = start;
        start = end;
    }
}

/// Clears `GlyphInfo::substituted` before `rphf` and `pref` stages (matching HarfBuzz).
#[inline]
pub(super) fn clear_substitution_flags(glyphs: &mut [GlyphInfo]) {
    for g in glyphs {
        g.substituted = false;
    }
}

/// Marks the first `rphf`-substituted glyph within each syllable's masked prefix as `cat::R`.
pub(super) fn record_rphf(glyphs: &mut [GlyphInfo], has_rphf: bool) {
    if !has_rphf {
        return;
    }
    let mut start = 0usize;
    while start < glyphs.len() {
        let end = next_syllable(glyphs, start);
        for g in &mut glyphs[start..end] {
            if (g.mask & glyph_mask::RPHF) == 0 {
                break;
            }
            if g.substituted {
                g.indic_cat = cat::R;
                break;
            }
        }
        start = end;
    }
}

/// Marks the first `pref`-substituted glyph within each syllable as `cat::V_PRE` so it reorders
/// identically to pre-base dependent vowels (including substituted `MPre` medials).
pub(super) fn record_pref(glyphs: &mut [GlyphInfo]) {
    let mut start = 0usize;
    while start < glyphs.len() {
        let end = next_syllable(glyphs, start);
        for g in &mut glyphs[start..end] {
            if g.substituted {
                g.indic_cat = cat::V_PRE;
                break;
            }
        }
        start = end;
    }
}

/// Inserts `U+25CC` dotted circles into broken syllables (when mapped) and reorders `R` forward
/// and `VPre`/`VMPre` backward inside every reorderable USE syllable.
pub(super) fn reorder(
    cmap: &Cmap<'_>,
    glyphs: &mut Vec<GlyphInfo>,
    scratch: &mut Vec<GlyphInfo>,
    has_broken: bool,
    max_len: usize,
) -> Result<(), FontError> {
    if has_broken {
        insert_dotted_circles(cmap, glyphs, scratch, max_len)?;
    }
    let mut start = 0usize;
    while start < glyphs.len() {
        let end = next_syllable(glyphs, start);
        reorder_syllable(glyphs, scratch, start, end)?;
        start = end;
    }
    Ok(())
}

#[inline]
fn needs_dotted_circle(syl: &[GlyphInfo]) -> bool {
    !syl.is_empty()
        && (syl[0].syllable & 0x0F) == SyllableType::BrokenCluster as u8
        && syl[0].codepoint != DOTTED_CIRCLE
}

fn insert_dotted_circles(
    cmap: &Cmap<'_>,
    glyphs: &mut Vec<GlyphInfo>,
    scratch: &mut Vec<GlyphInfo>,
    max_len: usize,
) -> Result<(), FontError> {
    let Some(dotted_gid) = cmap.map(DOTTED_CIRCLE).filter(|&id| id != GlyphId::NOTDEF) else {
        return Ok(());
    };
    let mut inserts = 0usize;
    let mut start = 0usize;
    while start < glyphs.len() {
        let end = next_syllable(glyphs, start);
        if needs_dotted_circle(&glyphs[start..end]) {
            inserts += 1;
        }
        start = end;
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

    let mut start = 0usize;
    while start < glyphs.len() {
        let end = next_syllable(glyphs, start);
        if needs_dotted_circle(&glyphs[start..end]) {
            let first = glyphs[start];
            let mut i = start;
            // Insert dotted circle after any leading Repha (matching HarfBuzz `syllabic.rs`).
            while i < end && glyphs[i].indic_cat == cat::R {
                scratch.push(glyphs[i]);
                i += 1;
            }
            scratch.push(GlyphInfo {
                gid: dotted_gid,
                cluster: first.cluster,
                codepoint: DOTTED_CIRCLE,
                mask: first.mask,
                syllable: first.syllable,
                indic_cat: cat::B,
                ..GlyphInfo::default()
            });
            scratch.extend_from_slice(&glyphs[i..end]);
        } else {
            scratch.extend_from_slice(&glyphs[start..end]);
        }
        start = end;
    }
    core::mem::swap(glyphs, scratch);
    scratch.clear();
    Ok(())
}

#[inline]
const fn is_halant_use(g: GlyphInfo) -> bool {
    matches!(g.indic_cat, cat::H | cat::HVM | cat::IS) && !(g.lig_id != 0 && g.lig_comp == 0)
}

#[inline]
const fn is_post_base_glyph(c: u8) -> bool {
    matches!(
        c,
        cat::F_ABV
            | cat::F_BLW
            | cat::F_PST
            | cat::FM_ABV
            | cat::FM_BLW
            | cat::FM_PST
            | cat::M_ABV
            | cat::M_BLW
            | cat::M_PST
            | cat::M_PRE
            | cat::V_ABV
            | cat::V_BLW
            | cat::V_PST
            | cat::V_PRE
            | cat::VM_ABV
            | cat::VM_BLW
            | cat::VM_PST
            | cat::VM_PRE
    )
}

#[inline]
const fn is_reorderable_syllable(kind: u8) -> bool {
    kind == SyllableType::ViramaTerminatedCluster as u8
        || kind == SyllableType::SakotTerminatedCluster as u8
        || kind == SyllableType::StandardCluster as u8
        || kind == SyllableType::SymbolCluster as u8
        || kind == SyllableType::BrokenCluster as u8
}

#[inline]
const fn is_pre_use(g: GlyphInfo) -> bool {
    matches!(g.indic_cat, cat::V_PRE | cat::VM_PRE) && g.lig_comp == 0
}

/// Applies the exact cumulative cluster-merge effect of calling
/// `merge_cluster_range(glyphs, seg_start, i + 1)` before `rotate_right(1)` for every `is_pre_use`
/// index `i` in `(seg_start + 1)..=last_pre` in a single forward pass.
fn merge_pre_segment_clusters(glyphs: &mut [GlyphInfo], seg_start: usize, last_pre: usize) {
    let mut left = seg_start;
    let mut right = seg_start;
    let mut cur_min = glyphs[seg_start].cluster;
    let mut merged_min = cur_min;
    for i in (seg_start + 1)..=last_pre {
        let eff = if i < right {
            merged_min
        } else {
            glyphs[i].cluster
        };
        cur_min = cur_min.min(eff);
        if is_pre_use(glyphs[i]) {
            if cur_min != eff {
                let mut r = i + 1;
                while r < glyphs.len() && glyphs[r].cluster == eff {
                    r += 1;
                }
                right = r;
            } else {
                right = right.max(i + 1);
            }
            if cur_min != merged_min {
                while left > 0 && glyphs[left - 1].cluster == merged_min {
                    left -= 1;
                }
            }
            merged_min = cur_min;
        }
    }
    for g in &mut glyphs[left..right] {
        g.cluster = merged_min;
    }
}

fn reorder_syllable(
    glyphs: &mut [GlyphInfo],
    scratch: &mut Vec<GlyphInfo>,
    start: usize,
    end: usize,
) -> Result<(), FontError> {
    let len = end.saturating_sub(start);
    if len < 2 || !is_reorderable_syllable(glyphs[start].syllable & 0x0F) {
        return Ok(());
    }
    // Move leading Repha forward to just before the first post-base glyph or unligated halant.
    if glyphs[start].indic_cat == cat::R {
        for i in (start + 1)..end {
            let g = glyphs[i];
            let post = is_post_base_glyph(g.indic_cat) || is_halant_use(g);
            if post || i == end - 1 {
                let target = if post { i - 1 } else { i };
                if target > start {
                    merge_cluster_range(glyphs, start, target + 1);
                    glyphs[start..=target].rotate_left(1);
                }
                break;
            }
        }
    }
    // Move `VPre` / `VMPre` (and `pref`-substituted `MPre`, promoted to `VPre` by `record_pref`)
    // backward to the syllable start or right after the preceding unligated halant.
    if len <= INSERTION_SORT_LIMIT {
        let mut j = start;
        for i in start..end {
            let g = glyphs[i];
            if is_halant_use(g) {
                j = i + 1;
            } else if is_pre_use(g) && j < i {
                merge_cluster_range(glyphs, j, i + 1);
                glyphs[j..=i].rotate_right(1);
            }
        }
        return Ok(());
    }
    let mut seg_start = start;
    while seg_start < end {
        if is_halant_use(glyphs[seg_start]) {
            seg_start += 1;
            continue;
        }
        let mut seg_end = seg_start + 1;
        let mut last_pre = None;
        while seg_end < end && !is_halant_use(glyphs[seg_end]) {
            if is_pre_use(glyphs[seg_end]) {
                last_pre = Some(seg_end);
            }
            seg_end += 1;
        }
        if let Some(last_pre) = last_pre {
            merge_pre_segment_clusters(glyphs, seg_start, last_pre);
            let span = &mut glyphs[seg_start..=last_pre];
            scratch.clear();
            try_reserve(scratch, span.len())?;
            scratch.extend_from_slice(span);
            let mut write = 0usize;
            for &g in scratch[1..].iter().rev() {
                if is_pre_use(g) {
                    span[write] = g;
                    write += 1;
                }
            }
            span[write] = scratch[0];
            write += 1;
            for &g in &scratch[1..] {
                if !is_pre_use(g) {
                    span[write] = g;
                    write += 1;
                }
            }
            debug_assert_eq!(write, span.len());
            scratch.clear();
        }
        seg_start = seg_end + 1;
    }
    Ok(())
}
