use alloc::vec::Vec;
use core::cmp::Ordering;

use crate::be::{
    F2Dot14, GlyphId, Tag, f2dot14_at, slice_at, tags, tail_at, try_reserve, try_resize_fill,
    u16_at, u32_at,
};
use crate::error::FontError;
use crate::ot::digest::NO_DIGEST;
use crate::ot::features::{RangedPlan, TAG_LTRA, TAG_LTRM};
use crate::ot::gdef::{Gdef, GlyphClass};
use crate::ot::normalize::legacy_script_tag;
use crate::ot::shape::{DEFAULT_FEATURES, FeatureSetting};

/// OpenType `LookupFlag` bit masks shared by `GSUB` and `GPOS`.
pub mod lookup_flag {
    pub const RIGHT_TO_LEFT: u16 = 0x0001;
    pub const IGNORE_BASE_GLYPHS: u16 = 0x0002;
    pub const IGNORE_LIGATURES: u16 = 0x0004;
    pub const IGNORE_MARKS: u16 = 0x0008;
    pub const USE_MARK_FILTERING_SET: u16 = 0x0010;
    pub const MARK_ATTACHMENT_TYPE_MASK: u16 = 0xFF00;
}

pub(crate) const ATTACH_NONE: u8 = 0;
pub(crate) const ATTACH_CURSIVE: u8 = 1;
pub(crate) const ATTACH_MARK: u8 = 2;

const MAX_COLLECT_LINKS: usize = 262_144;
const MAX_FEATURE_VAR_OPS: usize = 65_536;
const MAX_FEATURE_SUBST_RECORDS: usize = 65_536;

/// Internal glyph slot carried through `GSUB` and `GPOS` passes inside [`crate::ShapeBuffer`].
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct GlyphInfo {
    pub gid: GlyphId,
    pub cluster: u32,
    pub codepoint: char,
    pub mask: u32,
    pub feat_mask: u64,
    pub x_advance: f32,
    pub y_advance: f32,
    pub x_offset: f32,
    pub y_offset: f32,
    pub lig_id: u16,
    pub lig_comp: u8,
    pub lig_num_comps: u8,
    pub syllable: u8,
    pub indic_cat: u8,
    pub indic_pos: u8,
    pub allow_rtlm: bool,
    pub substituted: bool,
    pub hidden_ignorable: bool,
    pub attach_type: u8,
    pub gdef_class: u8,
    pub attach_chain: i32,
}

/// Active lookup index, feature value, optional per-glyph mask (`0` = global), execution stage,
/// and optional index into [`crate::ShapePlan`]'s precomputed first-glyph digest table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LookupEntry {
    pub index: u16,
    pub digest: u16,
    pub value: u32,
    pub only_rtlm: bool,
    pub mask: u32,
    pub feat_mask: u64,
    pub stage: u8,
}

/// Shared zero-copy header for OpenType `GSUB` and `GPOS` tables (v1.0 and v1.1).
#[derive(Clone, Copy, Debug)]
pub(crate) struct LayoutTable<'a> {
    pub script_list: &'a [u8],
    pub feature_list: &'a [u8],
    pub lookup_list: &'a [u8],
    pub feature_variations: Option<&'a [u8]>,
    pub lookup_count: u16,
}

impl<'a> LayoutTable<'a> {
    pub fn parse(data: &'a [u8], tag: Tag) -> Result<Self, FontError> {
        let err = FontError::InvalidTable(tag);
        if data.len() < 10 {
            return Err(err);
        }
        let major = u16_at(data, 0).ok_or(err)?;
        if major != 1 {
            return Err(FontError::UnsupportedFormat);
        }
        let minor = u16_at(data, 2).ok_or(err)?;
        let script_off = u16_at(data, 4).ok_or(err)? as usize;
        let feature_off = u16_at(data, 6).ok_or(err)? as usize;
        let lookup_off = u16_at(data, 8).ok_or(err)? as usize;
        let script_list = tail_at(data, script_off).ok_or(err)?;
        let feature_list = tail_at(data, feature_off).ok_or(err)?;
        let lookup_list = tail_at(data, lookup_off).ok_or(err)?;
        let lookup_count = u16_at(lookup_list, 0).ok_or(err)?;
        let feature_variations = if minor >= 1 && data.len() >= 14 {
            let fv_off = u32_at(data, 10).ok_or(err)? as usize;
            if fv_off != 0 {
                Some(tail_at(data, fv_off).ok_or(err)?)
            } else {
                None
            }
        } else {
            None
        };
        Ok(Self {
            script_list,
            feature_list,
            lookup_list,
            feature_variations,
            lookup_count,
        })
    }

    /// Returns the parsed [`LookupHeader`] for `index`, if in range and valid.
    pub fn lookup(&self, index: u16) -> Option<LookupHeader<'a>> {
        if index >= self.lookup_count {
            return None;
        }
        let off = u16_at(self.lookup_list, 2 + index as usize * 2)? as usize;
        let data = tail_at(self.lookup_list, off)?;
        let lookup_type = u16_at(data, 0)?;
        let flag = u16_at(data, 2)?;
        let subtable_count = u16_at(data, 4)?;
        let mfs_off = 6usize.checked_add((subtable_count as usize).checked_mul(2)?)?;
        let mark_filtering_set = if (flag & lookup_flag::USE_MARK_FILTERING_SET) != 0 {
            u16_at(data, mfs_off)
        } else {
            None
        };
        Some(LookupHeader {
            lookup_type,
            flag,
            subtable_count,
            mark_filtering_set,
            data,
        })
    }

    /// Returns `true` when this layout table lists an entry for `script`.
    #[inline]
    pub(crate) fn has_script(&self, script: Tag) -> bool {
        find_tagged_record(self.script_list, script).is_some()
    }

    /// Finds the preferred `LangSys` table for `(script, language)`, trying any legacy Indic/Myanmar
    /// v1 tag before falling back to `DFLT` / default.
    pub fn find_lang_sys(&self, script: Tag, language: Option<Tag>) -> Option<&'a [u8]> {
        self.find_lang_sys_any(script, language.as_slice())
    }

    pub fn find_lang_sys_any(&self, script: Tag, languages: &[Tag]) -> Option<&'a [u8]> {
        let script_table = find_tagged_record(self.script_list, script)
            .or_else(|| {
                legacy_script_tag(script).and_then(|v1| find_tagged_record(self.script_list, v1))
            })
            .or_else(|| find_tagged_record(self.script_list, tags::DFLT))?;
        let lang_count = u16_at(script_table, 2)? as usize;
        for &lang in languages {
            let needle = lang.to_u32();
            for i in 0..lang_count {
                let base = 4 + i * 6;
                if u32_at(script_table, base) == Some(needle)
                    && let Some(off) = u16_at(script_table, base + 4)
                    && let Some(ls) = tail_at(script_table, off as usize)
                {
                    return Some(ls);
                }
            }
        }
        let dflt_off = u16_at(script_table, 0)? as usize;
        (dflt_off != 0).then(|| tail_at(script_table, dflt_off)).flatten()
    }

    /// Collects sorted, deduplicated active lookups for `(script, language, features, coords)`.
    ///
    /// Returns `true` when at least one `kern` feature lookup was enabled and collected.
    pub fn collect_lookups(
        &self,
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
        let Some(lang_sys) = self.find_lang_sys_any(script, languages) else {
            return Ok(false);
        };
        let Some(feature_count) = u16_at(self.feature_list, 0).map(|c| c as usize) else {
            return Ok(false);
        };
        if feature_count == 0 {
            return Ok(false);
        }
        let mut stack_seen = [0u64; 16];
        let mut heap_seen = Vec::new();
        let seen: &mut [u64] = if feature_count <= 1024 {
            &mut stack_seen[..feature_count.div_ceil(64)]
        } else {
            try_resize_fill(&mut heap_seen, feature_count.div_ceil(64), 0u64)?;
            &mut heap_seen[..]
        };
        let mut mark_seen = |fi: u16| -> bool {
            let idx = fi as usize;
            if idx >= feature_count {
                return false;
            }
            let bit = 1u64 << (idx & 63);
            let slot = &mut seen[idx >> 6];
            if (*slot & bit) != 0 {
                return false;
            }
            *slot |= bit;
            true
        };

        let subst_table = self.resolve_feature_subst(var_index, coords);
        let subst_records = match subst_table {
            Some(st) => build_feature_subst_index(st)?,
            None => Vec::new(),
        };
        let subst = subst_table.map(|st| (st, subst_records.as_slice()));
        let mut has_kern = false;
        let mut remaining_links = MAX_COLLECT_LINKS;
        let mut next_dedup = 4096usize;

        let req_idx = u16_at(lang_sys, 2).unwrap_or(0xFFFF);
        if req_idx != 0xFFFF && mark_seen(req_idx) {
            has_kern |= self.add_feature(
                req_idx,
                true,
                is_rtl,
                features,
                ranged,
                subst,
                &mut remaining_links,
                &mut next_dedup,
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
                has_kern |= self.add_feature(
                    fi,
                    false,
                    is_rtl,
                    features,
                    ranged,
                    subst,
                    &mut remaining_links,
                    &mut next_dedup,
                    out,
                )?;
            }
        }

        dedup_lookups(out);
        Ok(has_kern)
    }

    fn add_feature(
        &self,
        feature_idx: u16,
        required: bool,
        is_rtl: bool,
        features: &[FeatureSetting],
        ranged: &RangedPlan,
        subst: Option<(&'a [u8], &[(u16, u16, u32)])>,
        remaining_links: &mut usize,
        next_dedup: &mut usize,
        out: &mut Vec<LookupEntry>,
    ) -> Result<bool, FontError> {
        let Some(count) = u16_at(self.feature_list, 0) else {
            return Ok(false);
        };
        if *remaining_links == 0 || feature_idx >= count {
            return Ok(false);
        }
        let Some(raw_tag) = u32_at(self.feature_list, 2 + feature_idx as usize * 6) else {
            return Ok(false);
        };
        let tag = Tag::from_u32(raw_tag);
        let mut feat_cache: Option<Option<&'a [u8]>> = None;
        let mut added_any = false;
        ranged.for_each_mode(tag, required, is_rtl, features, |value, feat_mask| {
            let feat = *feat_cache.get_or_insert_with(|| {
                subst
                    .and_then(|(st, records)| lookup_indexed_feature_subst(st, records, feature_idx))
                    .or_else(|| self.feature_table(feature_idx, None))
            });
            let Some(feat) = feat else { return Ok(()) };
            let take = (u16_at(feat, 2).unwrap_or(0) as usize).min(feat.len().saturating_sub(4) / 2);
            let mut i = 0usize;
            while i < take && *remaining_links > 0 {
                let chunk = (take - i).min(*remaining_links).min(1024);
                try_reserve(out, chunk)?;
                let end = i + chunk;
                while i < end && *remaining_links > 0 {
                    *remaining_links -= 1;
                    if let Some(li) = u16_at(feat, 4 + i * 2)
                        && li < self.lookup_count
                    {
                        out.push(LookupEntry {
                            index: li,
                            digest: NO_DIGEST,
                            value,
                            only_rtlm: tag == tags::RTLM,
                            mask: 0,
                            feat_mask,
                            stage: 0,
                        });
                        added_any = true;
                        if out.len() >= *next_dedup {
                            dedup_lookups(out);
                            *next_dedup = out.len().saturating_mul(2).max(4096);
                        }
                    }
                    i += 1;
                }
            }
            Ok(())
        })?;
        Ok(tag == tags::KERN && added_any)
    }

    pub(crate) fn feature_table(
        &self,
        feature_idx: u16,
        subst_table: Option<&'a [u8]>,
    ) -> Option<&'a [u8]> {
        subst_table
            .and_then(|st| lookup_feature_subst(st, feature_idx))
            .or_else(|| {
                let off = u16_at(self.feature_list, 2 + feature_idx as usize * 6 + 4)? as usize;
                tail_at(self.feature_list, off)
            })
    }

    pub(crate) fn resolve_feature_subst(
        &self,
        var_index: Option<Option<u32>>,
        coords: &[F2Dot14],
    ) -> Option<&'a [u8]> {
        let idx = match var_index {
            Some(cached) => cached?,
            None => self.matching_feature_variations_index(coords)?,
        };
        self.feature_subst_at(idx)
    }

    pub(crate) fn matching_feature_subst(&self, coords: &[F2Dot14]) -> Option<&'a [u8]> {
        self.feature_subst_at(self.matching_feature_variations_index(coords)?)
    }

    pub(crate) fn feature_subst_at(&self, index: u32) -> Option<&'a [u8]> {
        let fv = self.feature_variations?;
        let subst_off = u32_at(fv, 8 + (index as usize).checked_mul(8)? + 4)? as usize;
        (subst_off != 0).then(|| tail_at(fv, subst_off)).flatten()
    }

    pub(crate) fn matching_feature_variations_index(&self, coords: &[F2Dot14]) -> Option<u32> {
        let fv = self.feature_variations?;
        if u16_at(fv, 0) != Some(1) {
            return None;
        }
        let max_records = (u32_at(fv, 4)? as usize).min(fv.len().saturating_sub(8) / 8);
        let mut ops = MAX_FEATURE_VAR_OPS;
        let mut last_failed_cond_off: Option<usize> = None;
        for i in 0..max_records {
            if ops == 0 {
                return None;
            }
            ops -= 1;
            let cond_off = u32_at(fv, 8 + i * 8)? as usize;
            let matched = cond_off == 0
                || (last_failed_cond_off != Some(cond_off) && {
                    let ok = tail_at(fv, cond_off)
                        .is_some_and(|cs| condition_set_matches(cs, coords, &mut ops));
                    if !ok {
                        last_failed_cond_off = Some(cond_off);
                    }
                    ok
                });
            if matched {
                return u32::try_from(i).ok();
            }
        }
        None
    }
}

fn dedup_lookups(out: &mut Vec<LookupEntry>) {
    rune_alloc::sort::small_sort_unstable_by(out, |a, b| {
        (a.index, a.value, a.feat_mask) < (b.index, b.value, b.feat_mask)
    });
    let mut write = 0usize;
    for read in 0..out.len() {
        let entry = out[read];
        if write > 0
            && out[write - 1].index == entry.index
            && (out[write - 1].value == entry.value
                || (out[write - 1].feat_mask == 0 && entry.feat_mask == 0))
        {
            out[write - 1].only_rtlm &= entry.only_rtlm;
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

#[inline]
pub(crate) const fn merge_feat_mask(a: u64, b: u64) -> u64 {
    if a == 0 || b == 0 { 0 } else { a | b }
}

fn condition_set_matches(cs: &[u8], coords: &[F2Dot14], ops: &mut usize) -> bool {
    let Some(count) = u16_at(cs, 0).map(|c| c as usize) else {
        return false;
    };
    for i in 0..count {
        if *ops == 0 {
            return false;
        }
        *ops -= 1;
        let Some(off) = u32_at(cs, 2 + i * 4).map(|o| o as usize) else {
            return false;
        };
        let Some(cond) = tail_at(cs, off) else {
            return false;
        };
        if u16_at(cond, 0) != Some(1) {
            return false;
        }
        let (Some(axis), Some(min_v), Some(max_v)) = (
            u16_at(cond, 2).map(|a| a as usize),
            f2dot14_at(cond, 4),
            f2dot14_at(cond, 6),
        ) else {
            return false;
        };
        let coord = coords.get(axis).copied().unwrap_or(F2Dot14::ZERO);
        if coord.0 < min_v.0 || coord.0 > max_v.0 {
            return false;
        }
    }
    true
}

/// Indexes `FeatureTableSubstitution` records as `(feature_idx, order, offset)`, sorted by
/// `feature_idx` while preserving the first occurrence for duplicate indices without extra sort
/// scratch allocation.
pub(crate) fn build_feature_subst_index(subst: &[u8]) -> Result<Vec<(u16, u16, u32)>, FontError> {
    if u16_at(subst, 0) != Some(1) {
        return Ok(Vec::new());
    }
    let Some(count) = u16_at(subst, 4).map(|c| c as usize) else {
        return Ok(Vec::new());
    };
    let max_records = subst.len().saturating_sub(6) / 6;
    let take = count.min(max_records).min(MAX_FEATURE_SUBST_RECORDS);
    if take == 0 {
        return Ok(Vec::new());
    }
    let mut records = Vec::new();
    try_reserve(&mut records, take)?;
    let mut prev: Option<u16> = None;
    let mut sorted = true;
    for i in 0..take {
        let base = 6 + i * 6;
        let (Some(fi), Some(off)) = (u16_at(subst, base), u32_at(subst, base + 2)) else {
            break;
        };
        if prev.is_some_and(|p| fi < p) {
            sorted = false;
        }
        prev = Some(fi);
        records.push((fi, i as u16, off));
    }
    if !sorted {
        rune_alloc::sort::small_sort_unstable_by(&mut records, |a, b| (a.0, a.1) < (b.0, b.1));
    }
    records.dedup_by_key(|r| r.0);
    Ok(records)
}

pub(crate) fn lookup_indexed_feature_subst<'a>(
    subst: &'a [u8],
    records: &[(u16, u16, u32)],
    feature_idx: u16,
) -> Option<&'a [u8]> {
    let pos = records
        .binary_search_by_key(&feature_idx, |&(idx, _, _)| idx)
        .ok()?;
    tail_at(subst, records[pos].2 as usize)
}

fn lookup_feature_subst(subst: &[u8], feature_idx: u16) -> Option<&[u8]> {
    if u16_at(subst, 0) != Some(1) {
        return None;
    }
    let count = u16_at(subst, 4)? as usize;
    for i in 0..count {
        let base = 6 + i * 6;
        if u16_at(subst, base)? == feature_idx {
            let off = u32_at(subst, base + 2)? as usize;
            return tail_at(subst, off);
        }
    }
    None
}

fn find_tagged_record(list: &[u8], tag: Tag) -> Option<&[u8]> {
    let count = u16_at(list, 0)? as usize;
    let needle = tag.to_u32();
    for i in 0..count {
        let base = 2 + i * 6;
        if u32_at(list, base)? == needle {
            let off = u16_at(list, base + 4)? as usize;
            return tail_at(list, off);
        }
    }
    None
}

pub(crate) fn resolve_feature_value(
    tag: Tag,
    required: bool,
    is_rtl: bool,
    features: &[FeatureSetting],
) -> u32 {
    if let Some(setting) = features.iter().rev().find(|s| s.tag == tag) {
        return setting.value;
    }
    if required {
        return 1;
    }
    if DEFAULT_FEATURES.contains(&tag) {
        return 1;
    }
    if is_rtl && (tag == tags::RTLA || tag == tags::RTLM) {
        return 1;
    }
    if !is_rtl && (tag == TAG_LTRA || tag == TAG_LTRM) {
        return 1;
    }
    0
}

/// Decoded header of a single `GSUB` or `GPOS` `Lookup` table.
#[derive(Clone, Copy, Debug)]
pub(crate) struct LookupHeader<'a> {
    pub lookup_type: u16,
    pub flag: u16,
    pub subtable_count: u16,
    pub mark_filtering_set: Option<u16>,
    pub data: &'a [u8],
}

impl<'a> LookupHeader<'a> {
    /// Returns `(effective_lookup_type, subtable_slice)`, unwrapping `ext_type` extensions once.
    pub fn subtable(&self, index: usize, ext_type: u16) -> Option<(u16, &'a [u8])> {
        if index >= self.subtable_count as usize {
            return None;
        }
        let off = u16_at(self.data, 6 + index * 2)? as usize;
        let raw = tail_at(self.data, off)?;
        if self.lookup_type == ext_type {
            if u16_at(raw, 0)? != 1 {
                return None;
            }
            let inner_type = u16_at(raw, 2)?;
            if inner_type == ext_type {
                return None;
            }
            let inner_off = u32_at(raw, 4)? as usize;
            Some((inner_type, tail_at(raw, inner_off)?))
        } else {
            Some((self.lookup_type, raw))
        }
    }

    /// Returns `true` when this lookup cannot skip any glyph given `has_gdef` and `has_marks`.
    #[inline]
    pub const fn skips_none(&self, has_gdef: bool, has_marks: bool) -> bool {
        const NON_MARK: u16 = lookup_flag::IGNORE_BASE_GLYPHS | lookup_flag::IGNORE_LIGATURES;
        const MARK: u16 = lookup_flag::IGNORE_MARKS
            | lookup_flag::USE_MARK_FILTERING_SET
            | lookup_flag::MARK_ATTACHMENT_TYPE_MASK;
        !has_gdef || ((self.flag & NON_MARK) == 0 && (!has_marks || (self.flag & MARK) == 0))
    }

    /// Returns `true` when `gid` should be ignored under this lookup's `LookupFlag`.
    #[inline]
    pub fn should_skip(&self, gdef: Option<&Gdef<'_>>, gid: GlyphId) -> bool {
        let Some(gd) = gdef else { return false };
        !self.skips_none(true, true) && self.should_skip_class(Some(gd), gid, gd.glyph_class(gid), true)
    }

    /// Like [`Self::should_skip`], reusing a pre-cached `GDEF` [`GlyphClass`] and run mark flag.
    #[inline]
    pub fn should_skip_class(
        &self,
        gdef: Option<&Gdef<'_>>,
        gid: GlyphId,
        cls: GlyphClass,
        has_marks: bool,
    ) -> bool {
        let Some(gdef) = gdef else { return false };
        debug_assert_eq!(cls, gdef.glyph_class(gid));
        debug_assert!(has_marks || cls != GlyphClass::Mark);
        if self.skips_none(true, has_marks) {
            return false;
        }
        match cls {
            GlyphClass::Base => (self.flag & lookup_flag::IGNORE_BASE_GLYPHS) != 0,
            GlyphClass::Ligature => (self.flag & lookup_flag::IGNORE_LIGATURES) != 0,
            GlyphClass::Mark => {
                if (self.flag & lookup_flag::IGNORE_MARKS) != 0 {
                    return true;
                }
                if (self.flag & lookup_flag::USE_MARK_FILTERING_SET) != 0
                    && let Some(set_idx) = self.mark_filtering_set
                {
                    return !gdef.mark_glyph_set_contains(set_idx, gid);
                }
                let mac = (self.flag & lookup_flag::MARK_ATTACHMENT_TYPE_MASK) >> 8;
                mac != 0 && gdef.mark_attach_class(gid) != mac
            }
            GlyphClass::Unclassified | GlyphClass::Component => false,
        }
    }
}

/// Returns the next non-ignored glyph index strictly after `index` (and `< limit`).
#[inline]
pub(crate) fn next_glyph(
    glyphs: &[GlyphInfo],
    index: usize,
    limit: usize,
    gdef: Option<&Gdef<'_>>,
    header: &LookupHeader<'_>,
) -> Option<usize> {
    let end = limit.min(glyphs.len());
    let mut i = index.checked_add(1)?;
    while i < end {
        if !glyphs[i].hidden_ignorable && !header.should_skip(gdef, glyphs[i].gid) {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// Returns the previous non-ignored glyph index strictly before `index`.
#[inline]
pub(crate) fn prev_glyph(
    glyphs: &[GlyphInfo],
    index: usize,
    gdef: Option<&Gdef<'_>>,
    header: &LookupHeader<'_>,
) -> Option<usize> {
    let mut i = index;
    while i > 0 {
        i -= 1;
        if !glyphs[i].hidden_ignorable && !header.should_skip(gdef, glyphs[i].gid) {
            return Some(i);
        }
    }
    None
}

/// Looks up `gid` inside an OpenType `Coverage` table (formats 1 and 2).
pub(crate) fn coverage_index(cov: &[u8], gid: GlyphId) -> Option<usize> {
    match u16_at(cov, 0)? {
        1 => {
            let count = u16_at(cov, 2)? as usize;
            let glyphs = slice_at(cov, 4, count.checked_mul(2)?)?;
            let mut lo = 0usize;
            let mut hi = count;
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                match u16_at(glyphs, mid * 2)?.cmp(&gid.0) {
                    Ordering::Less => lo = mid + 1,
                    Ordering::Greater => hi = mid,
                    Ordering::Equal => return Some(mid),
                }
            }
            None
        }
        2 => {
            let count = u16_at(cov, 2)? as usize;
            let ranges = slice_at(cov, 4, count.checked_mul(6)?)?;
            let mut lo = 0usize;
            let mut hi = count;
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                let end = u16_at(ranges, mid * 6 + 2)?;
                if end < gid.0 {
                    lo = mid + 1;
                } else {
                    hi = mid;
                }
            }
            if lo >= count {
                return None;
            }
            let base = lo * 6;
            let start = u16_at(ranges, base)?;
            if gid.0 < start {
                return None;
            }
            let start_idx = u16_at(ranges, base + 4)? as usize;
            Some(start_idx + (gid.0 - start) as usize)
        }
        _ => None,
    }
}

/// Looks up the class value for `gid` inside an OpenType `ClassDef` table (formats 1 and 2).
pub(crate) fn class_def(cd: &[u8], gid: GlyphId) -> u16 {
    let Some(format) = u16_at(cd, 0) else {
        return 0;
    };
    match format {
        1 => {
            let (Some(start), Some(count)) = (u16_at(cd, 2), u16_at(cd, 4)) else {
                return 0;
            };
            let Some(delta) = gid.0.checked_sub(start) else {
                return 0;
            };
            if delta >= count {
                return 0;
            }
            u16_at(cd, 6 + delta as usize * 2).unwrap_or(0)
        }
        2 => {
            let Some(count) = u16_at(cd, 2).map(|c| c as usize) else {
                return 0;
            };
            let Some(ranges) = count.checked_mul(6).and_then(|n| slice_at(cd, 4, n)) else {
                return 0;
            };
            let mut lo = 0usize;
            let mut hi = count;
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                let Some(end) = u16_at(ranges, mid * 6 + 2) else {
                    return 0;
                };
                if end < gid.0 {
                    lo = mid + 1;
                } else {
                    hi = mid;
                }
            }
            if lo >= count {
                return 0;
            }
            let base = lo * 6;
            let Some(start) = u16_at(ranges, base) else {
                return 0;
            };
            if gid.0 < start {
                return 0;
            }
            u16_at(ranges, base + 4).unwrap_or(0)
        }
        _ => 0,
    }
}
