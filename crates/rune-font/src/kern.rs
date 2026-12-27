use alloc::vec::Vec;
use core::cmp::Ordering;

use crate::be::{
    GlyphId, Tag, i16_at, slice_at, tags, tail_at, try_reserve, try_resize_fill, u16_at, u32_at,
};
use crate::error::FontError;
use crate::ot::layout::{class_def, coverage_index};
use crate::ot::value::{value_record_size, value_x_advance};
use crate::sfnt::FontRef;

const LOOKUP_PAIR_POS: u16 = 2;
const LOOKUP_EXTENSION_POS: u16 = 9;
pub(crate) const MAX_LEGACY_KERN_SUBTABLES: u32 = 64;
const MAX_GPOS_KERN_SUBTABLES: usize = 1024;
const MAX_GPOS_KERN_SKIPPED: usize = 65_536;
const MAX_GPOS_KERN_LINKS: usize = 262_144;

/// Zero-copy legacy `kern` table reader (OpenType version 0 and Apple AAT version 1, format 0).
#[derive(Clone, Copy, Debug)]
pub struct Kern<'a> {
    data: &'a [u8],
    is_aat: bool,
    n_tables: u32,
}

impl<'a> Kern<'a> {
    /// Parses a `kern` table from its raw bytes.
    pub fn parse(data: &'a [u8]) -> Result<Self, FontError> {
        let err = FontError::InvalidTable(tags::KERN);
        if data.len() < 4 {
            return Err(err);
        }
        let version_u16 = u16_at(data, 0).ok_or(err)?;
        if version_u16 == 0 {
            let n_tables = u16_at(data, 2).ok_or(err)? as u32;
            Ok(Self {
                data,
                is_aat: false,
                n_tables,
            })
        } else if u32_at(data, 0) == Some(0x0001_0000) && data.len() >= 8 {
            let n_tables = u32_at(data, 4).ok_or(err)?;
            Ok(Self {
                data,
                is_aat: true,
                n_tables,
            })
        } else {
            Err(FontError::UnsupportedFormat)
        }
    }

    /// Returns the horizontal kerning adjustment in font units for `(left, right)`.
    pub fn pair_value(&self, left: GlyphId, right: GlyphId) -> i16 {
        let needle = ((left.0 as u32) << 16) | right.0 as u32;
        let mut total = 0i16;
        self.for_each_format_0(|pairs, is_override| {
            if let Some(val) = search_kern_pairs(pairs, pairs.len() / 6, needle) {
                total = if is_override { val } else { total.saturating_add(val) };
            }
        });
        total
    }

    fn fill_row(&self, left: GlyphId, rights: &[u16], unique: [u64; 4], out: &mut [i16]) -> bool {
        let mut touched = false;
        let left_hi = (left.0 as u32) << 16;
        self.for_each_format_0(|pairs, is_override| {
            // Advance the shared binary-search prefix while `mid_left != left.0` so unsorted and
            // duplicate-key tables stay bit-identical to `search_kern_pairs`.
            let (mut lo, mut hi) = (0usize, pairs.len() / 6);
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                let Some(mid_left) = u16_at(pairs, mid * 6) else { return; };
                match mid_left.cmp(&left.0) {
                    Ordering::Less => lo = mid + 1,
                    Ordering::Greater => hi = mid,
                    Ordering::Equal => break,
                }
            }
            if lo == hi {
                return;
            }
            let mut mask = unique;
            for_each_set_bit(&mut mask, |r| {
                if let Some(val) =
                    search_kern_pairs_range(pairs, lo, hi, left_hi | rights[r] as u32)
                {
                    out[r] = if is_override { val } else { out[r].saturating_add(val) };
                    touched |= out[r] != 0;
                }
                false
            });
        });
        touched
    }

    fn for_each_format_0(&self, mut f: impl FnMut(&'a [u8], bool)) {
        let mut off = if self.is_aat { 8usize } else { 4 };
        for _ in 0..self.n_tables.min(MAX_LEGACY_KERN_SUBTABLES) {
            if off >= self.data.len() {
                break;
            }
            let (sub_len, header_len, is_horiz, is_cross, is_min, is_override, format) =
                if self.is_aat {
                    let (Some(len), Some(cov)) =
                        (u32_at(self.data, off), u16_at(self.data, off + 4))
                    else {
                        break;
                    };
                    (
                        len as usize, 8usize, (cov & 0x8000) == 0, (cov & 0x4000) != 0,
                        false, false, cov & 0x00FF,
                    )
                } else {
                    let (Some(len), Some(cov)) =
                        (u16_at(self.data, off + 2), u16_at(self.data, off + 4))
                    else {
                        break;
                    };
                    (
                        len as usize, 6usize, (cov & 0x0001) != 0, (cov & 0x0004) != 0,
                        (cov & 0x0002) != 0, (cov & 0x0008) != 0, cov >> 8,
                    )
                };
            if sub_len < header_len {
                break;
            }
            let Some(sub) = slice_at(self.data, off, sub_len) else {
                break;
            };
            off = match off.checked_add(sub_len) {
                Some(next) => next,
                None => break,
            };
            if format != 0 || !is_horiz || is_cross || is_min {
                continue;
            }
            let body = &sub[header_len..];
            let Some(pairs) = u16_at(body, 0)
                .and_then(|n| (n as usize).checked_mul(6))
                .and_then(|len| slice_at(body, 8, len))
            else {
                continue;
            };
            f(pairs, is_override);
        }
    }

    /// Returns `true` when this `kern` table uses Apple AAT version 1.0 framing.
    #[inline]
    pub const fn is_aat(&self) -> bool {
        self.is_aat
    }

    /// Returns the declared subtable count from the `kern` table header.
    #[inline]
    pub const fn subtable_count(&self) -> u32 {
        self.n_tables
    }

    /// Returns a zero-copy, fail-closed iterator over the subtables of this `kern` table.
    ///
    /// Truncated headers, out-of-bounds lengths, or tables declaring more than 64 subtables yield
    /// `Err(FontError::InvalidTable(tags::KERN))` and terminate the iterator.
    #[inline]
    pub fn subtables(&self) -> crate::audit::KernSubtables<'a> {
        crate::audit::new_kern_subtables(self.data, self.is_aat, self.n_tables)
    }
}

pub(crate) fn search_kern_pairs(pairs: &[u8], n_pairs: usize, needle: u32) -> Option<i16> {
    search_kern_pairs_range(pairs, 0, n_pairs, needle)
}

#[inline]
fn search_kern_pairs_range(
    pairs: &[u8],
    mut lo: usize,
    mut hi: usize,
    needle: u32,
) -> Option<i16> {
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let key = u32_at(pairs, mid * 6)?;
        match key.cmp(&needle) {
            Ordering::Less => lo = mid + 1,
            Ordering::Greater => hi = mid,
            Ordering::Equal => return i16_at(pairs, mid * 6 + 4),
        }
    }
    None
}

/// Zero-copy `GPOS` `kern` feature reader supporting `PairPos` Format 1 & 2 and `ExtensionPos`.
#[derive(Clone, Debug)]
pub struct GposKern<'a> {
    lookup_ranges: Vec<(u16, u16)>,
    subtables: Vec<&'a [u8]>,
}

impl<'a> GposKern<'a> {
    /// Parses a `GPOS` table and indexes the deduplicated `kern` lookup list for `latn`/`DFLT`.
    pub fn parse(data: &'a [u8]) -> Result<Self, FontError> {
        let err = FontError::InvalidTable(tags::GPOS);
        if data.len() < 10 {
            return Err(err);
        }
        let major = u16_at(data, 0).ok_or(err)?;
        if major != 1 {
            return Err(FontError::UnsupportedFormat);
        }
        let script_off = u16_at(data, 4).ok_or(err)? as usize;
        let feature_off = u16_at(data, 6).ok_or(err)? as usize;
        let lookup_off = u16_at(data, 8).ok_or(err)? as usize;
        let script_list = tail_at(data, script_off).ok_or(err)?;
        let feature_list = tail_at(data, feature_off).ok_or(err)?;
        let lookup_list = tail_at(data, lookup_off).ok_or(err)?;
        let lookup_count = u16_at(lookup_list, 0).ok_or(err)?;

        let mut lookups = Vec::new();
        collect_script_kern(script_list, feature_list, tags::LATN, lookup_count, &mut lookups)?;
        if lookups.is_empty() {
            collect_script_kern(script_list, feature_list, tags::DFLT, lookup_count, &mut lookups)?;
        }
        rune_alloc::sort::small_sort_unstable_by(&mut lookups, |a, b| a < b);

        let mut lookup_ranges = Vec::new();
        let mut subtables = Vec::new();
        if lookups.is_empty() {
            return Ok(Self {
                lookup_ranges,
                subtables,
            });
        }

        // Bitset of visited `Lookup` offsets within `lookup_list` (offsets are `u16`).
        let mut seen_lookups = Vec::new();
        let words = lookup_list.len().min(65_536).div_ceil(64);
        try_resize_fill(&mut seen_lookups, words, 0u64)?;
        let mut seen_subs = Vec::new();
        // Caps ignored malformed, non-PairPos, or duplicate subtable entries across lookups.
        let mut skipped = 0usize;

        for &lookup_idx in &lookups {
            if subtables.len() >= MAX_GPOS_KERN_SUBTABLES || skipped >= MAX_GPOS_KERN_SKIPPED {
                break;
            }
            let Some(off) = u16_at(lookup_list, 2 + lookup_idx as usize * 2).map(|o| o as usize)
            else {
                break;
            };
            let Some(lookup) = tail_at(lookup_list, off) else {
                continue;
            };
            let Some(lookup_type) = u16_at(lookup, 0) else {
                continue;
            };
            let word = &mut seen_lookups[off >> 6];
            let bit = 1u64 << (off & 63);
            if (*word & bit) != 0 {
                continue;
            }
            *word |= bit;
            if lookup_type != LOOKUP_PAIR_POS && lookup_type != LOOKUP_EXTENSION_POS {
                continue;
            }
            let Some(sub_count) = u16_at(lookup, 4).map(|c| c as usize) else {
                continue;
            };
            let range_start = subtables.len();
            seen_subs.clear();
            for s in 0..sub_count {
                if subtables.len() >= MAX_GPOS_KERN_SUBTABLES {
                    break;
                }
                let Some(sub_off) = u16_at(lookup, 6 + s * 2).map(|o| o as usize) else {
                    break;
                };
                let Some(sub) = resolve_pair_pos_subtable(lookup_type, lookup, sub_off) else {
                    skipped += 1;
                    if skipped >= MAX_GPOS_KERN_SKIPPED {
                        break;
                    }
                    continue;
                };
                let sub_addr = sub.as_ptr().addr();
                match seen_subs.binary_search(&sub_addr) {
                    Ok(_) => {
                        skipped += 1;
                        if skipped >= MAX_GPOS_KERN_SKIPPED {
                            break;
                        }
                        continue;
                    }
                    Err(pos) => {
                        reserve_capped(&mut seen_subs, MAX_GPOS_KERN_SUBTABLES)?;
                        seen_subs.insert(pos, sub_addr);
                    }
                }
                reserve_capped(&mut subtables, MAX_GPOS_KERN_SUBTABLES)?;
                subtables.push(sub);
            }
            if subtables.len() > range_start {
                reserve_capped(&mut lookup_ranges, MAX_GPOS_KERN_SUBTABLES)?;
                lookup_ranges.push((range_start as u16, subtables.len() as u16));
            }
        }

        Ok(Self {
            lookup_ranges,
            subtables,
        })
    }

    /// Returns `true` when at least one `kern` lookup was resolved in `GPOS`.
    #[inline]
    pub fn has_lookups(&self) -> bool {
        !self.lookup_ranges.is_empty()
    }

    /// Returns the horizontal X-advance kerning adjustment in font units for `(left, right)`.
    pub fn pair_value(&self, left: GlyphId, right: GlyphId) -> i16 {
        let mut total = 0i16;
        for &(start, end) in &self.lookup_ranges {
            for &sub in &self.subtables[start as usize..end as usize] {
                if let Some(delta) = eval_pair_pos(sub, left, right) {
                    total = total.saturating_add(delta);
                    break;
                }
            }
        }
        total
    }

    fn fill_row(&self, left: GlyphId, rights: &[u16], unique: [u64; 4], out: &mut [i16]) -> bool {
        let mut touched = false;
        for &(start, end) in &self.lookup_ranges {
            let mut remaining = unique;
            for &sub in &self.subtables[start as usize..end as usize] {
                if remaining == [0; 4] { break; }
                let Some(prepared) = prepare_pair_pos(sub, left) else { continue; };
                match prepared {
                    PairPosRow::Format1 { records, count, rec_size, vf1 } => {
                        apply_pair_matches(&mut remaining, out, &mut touched, |r| {
                            search_pair_set(records, count, rec_size, vf1, rights[r])
                        });
                    }
                    PairPosRow::Format2 { cd2, row, valid_c2, cell_size, vf1 } => {
                        apply_pair_matches(&mut remaining, out, &mut touched, |r| {
                            let c2 = class_def(cd2, GlyphId(rights[r])) as usize;
                            if c2 >= valid_c2 { return None; }
                            Some(value_x_advance(row, c2 * cell_size, vf1))
                        });
                    }
                }
            }
        }
        touched
    }
}

fn reserve_capped<T>(vec: &mut Vec<T>, cap: usize) -> Result<(), FontError> {
    if vec.len() == vec.capacity() {
        let grow = vec.len().max(8).min(cap.saturating_sub(vec.len()).max(1));
        try_reserve(vec, grow)?;
    }
    Ok(())
}

fn resolve_pair_pos_subtable(lookup_type: u16, lookup: &[u8], sub_off: usize) -> Option<&[u8]> {
    let raw_sub = tail_at(lookup, sub_off)?;
    let (eff_type, sub) = if lookup_type == LOOKUP_EXTENSION_POS {
        if u16_at(raw_sub, 0)? != 1 {
            return None;
        }
        let ext_type = u16_at(raw_sub, 2)?;
        let ext_off = u32_at(raw_sub, 4)? as usize;
        (ext_type, tail_at(raw_sub, ext_off)?)
    } else {
        (lookup_type, raw_sub)
    };
    if eff_type != LOOKUP_PAIR_POS || !matches!(u16_at(sub, 0), Some(1 | 2)) {
        return None;
    }
    let cov_off = u16_at(sub, 2)? as usize;
    tail_at(sub, cov_off)?;
    Some(sub)
}

fn collect_script_kern(
    script_list: &[u8],
    feature_list: &[u8],
    script_tag: Tag,
    lookup_count: u16,
    out: &mut Vec<u16>,
) -> Result<(), FontError> {
    if lookup_count == 0 {
        return Ok(());
    }
    let Some(script_count) = u16_at(script_list, 0).map(|c| c as usize) else {
        return Ok(());
    };
    let needle = script_tag.to_u32();
    let mut script_table_off = None;
    for i in 0..script_count {
        let base = 2 + i * 6;
        let Some(tag) = u32_at(script_list, base) else {
            break;
        };
        if tag == needle {
            script_table_off = u16_at(script_list, base + 4).map(|o| o as usize);
            break;
        }
    }
    let Some(st_off) = script_table_off else {
        return Ok(());
    };
    let Some(script) = tail_at(script_list, st_off) else {
        return Ok(());
    };
    let Some(dflt_off) = u16_at(script, 0).map(|o| o as usize) else {
        return Ok(());
    };
    if dflt_off == 0 {
        return Ok(());
    }
    let Some(lang) = tail_at(script, dflt_off) else {
        return Ok(());
    };
    let feat_total = u16_at(feature_list, 0).unwrap_or(0) as usize;
    let valid_features = feat_total.min(feature_list.len().saturating_sub(2) / 6);
    if valid_features == 0 {
        return Ok(());
    }
    let mut feat_stack = [0u64; 16];
    let mut feat_heap = Vec::new();
    let seen_features: &mut [u64] = if valid_features <= 1024 {
        &mut feat_stack[..valid_features.div_ceil(64)]
    } else {
        try_resize_fill(&mut feat_heap, valid_features.div_ceil(64), 0u64)?;
        &mut feat_heap[..]
    };
    let lookup_len = lookup_count as usize;
    let mut lookup_stack = [0u64; 16];
    let mut lookup_heap = Vec::new();
    let seen_lookups: &mut [u64] = if lookup_len <= 1024 {
        &mut lookup_stack[..lookup_len.div_ceil(64)]
    } else {
        try_resize_fill(&mut lookup_heap, lookup_len.div_ceil(64), 0u64)?;
        &mut lookup_heap[..]
    };
    let mut mark_feature = |fi: u16| -> bool {
        let idx = fi as usize;
        if idx >= valid_features {
            return false;
        }
        let bit = 1u64 << (idx & 63);
        let slot = &mut seen_features[idx >> 6];
        if (*slot & bit) != 0 {
            return false;
        }
        *slot |= bit;
        true
    };
    let mut remaining_links = MAX_GPOS_KERN_LINKS;
    let req_idx = u16_at(lang, 2).unwrap_or(0xFFFF);
    if req_idx != 0xFFFF && mark_feature(req_idx) {
        collect_feature_if_kern(
            feature_list,
            req_idx,
            lookup_count,
            seen_lookups,
            &mut remaining_links,
            out,
        )?;
    }
    let Some(feat_count) = u16_at(lang, 4).map(|c| c as usize) else {
        return Ok(());
    };
    for i in 0..feat_count {
        if remaining_links == 0 {
            break;
        }
        let Some(fi) = u16_at(lang, 6 + i * 2) else {
            break;
        };
        if mark_feature(fi) {
            collect_feature_if_kern(
                feature_list,
                fi,
                lookup_count,
                seen_lookups,
                &mut remaining_links,
                out,
            )?;
        }
    }
    Ok(())
}

fn collect_feature_if_kern(
    feature_list: &[u8],
    feature_idx: u16,
    lookup_count: u16,
    seen_lookups: &mut [u64],
    remaining_links: &mut usize,
    out: &mut Vec<u16>,
) -> Result<(), FontError> {
    if *remaining_links == 0 {
        return Ok(());
    }
    let base = 2 + feature_idx as usize * 6;
    if u32_at(feature_list, base) != Some(tags::KERN.to_u32()) {
        return Ok(());
    }
    let Some(off) = u16_at(feature_list, base + 4).map(|o| o as usize) else {
        return Ok(());
    };
    let Some(feat) = tail_at(feature_list, off) else {
        return Ok(());
    };
    let Some(lc) = u16_at(feat, 2).map(|c| c as usize) else {
        return Ok(());
    };
    let max_entries = feat.len().saturating_sub(4) / 2;
    let take = lc.min(max_entries).min(*remaining_links);
    *remaining_links -= take;
    for i in 0..take {
        if let Some(li) = u16_at(feat, 4 + i * 2)
            && li < lookup_count
        {
            let idx = li as usize;
            let bit = 1u64 << (idx & 63);
            let slot = &mut seen_lookups[idx >> 6];
            if (*slot & bit) == 0 {
                *slot |= bit;
                if out.len() == out.capacity() {
                    try_reserve(out, 1)?;
                }
                out.push(li);
            }
        }
    }
    Ok(())
}

enum PairPosRow<'a> {
    Format1 { records: &'a [u8], count: usize, rec_size: usize, vf1: u16 },
    Format2 { cd2: &'a [u8], row: &'a [u8], valid_c2: usize, cell_size: usize, vf1: u16 },
}

fn prepare_pair_pos(sub: &[u8], left: GlyphId) -> Option<PairPosRow<'_>> {
    let format = u16_at(sub, 0)?;
    let cov_off = u16_at(sub, 2)? as usize;
    let vf1 = u16_at(sub, 4)?;
    let vf2 = u16_at(sub, 6)?;
    let sz1 = value_record_size(vf1);
    let sz2 = value_record_size(vf2);
    let cov_idx = coverage_index(tail_at(sub, cov_off)?, left)?;

    match format {
        1 => {
            if cov_idx >= u16_at(sub, 8)? as usize { return None; }
            let ps = tail_at(sub, u16_at(sub, 10 + cov_idx * 2)? as usize)?;
            let count = u16_at(ps, 0)? as usize;
            if count == 0 { return None; }
            let rec_size = 2usize.checked_add(sz1)?.checked_add(sz2)?;
            let records = slice_at(ps, 2, count.checked_mul(rec_size)?)?;
            Some(PairPosRow::Format1 { records, count, rec_size, vf1 })
        }
        2 => {
            let cd1_off = u16_at(sub, 8)? as usize;
            let cd2_off = u16_at(sub, 10)? as usize;
            let c1_count = u16_at(sub, 12)? as usize;
            let c2_count = u16_at(sub, 14)? as usize;
            let c1 = class_def(tail_at(sub, cd1_off)?, left) as usize;
            if c1 >= c1_count { return None; }
            let cd2 = tail_at(sub, cd2_off)?;
            let cell_size = sz1.checked_add(sz2)?;
            let row_base = c1.checked_mul(c2_count)?.checked_mul(cell_size)?;
            let row_tail = tail_at(sub, 16usize.checked_add(row_base)?)?;
            // Preserve per-cell truncation parity: `c2 < valid_c2` matches, larger `c2` misses.
            let valid_c2 = if cell_size > 0 {
                c2_count.min(row_tail.len() / cell_size)
            } else {
                c2_count
            };
            if valid_c2 == 0 { return None; }
            let row = &row_tail[..valid_c2 * cell_size];
            Some(PairPosRow::Format2 { cd2, row, valid_c2, cell_size, vf1 })
        }
        _ => None,
    }
}

fn search_pair_set(recs: &[u8], count: usize, stride: usize, vf1: u16, right: u16) -> Option<i16> {
    let mut lo = 0usize;
    let mut hi = count;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let base = mid * stride;
        match u16_at(recs, base)?.cmp(&right) {
            Ordering::Less => lo = mid + 1,
            Ordering::Greater => hi = mid,
            Ordering::Equal => return Some(value_x_advance(recs, base + 2, vf1)),
        }
    }
    None
}

fn eval_pair_pos(sub: &[u8], left: GlyphId, right: GlyphId) -> Option<i16> {
    match prepare_pair_pos(sub, left)? {
        PairPosRow::Format1 { records, count, rec_size, vf1 } => {
            search_pair_set(records, count, rec_size, vf1, right.0)
        }
        PairPosRow::Format2 { cd2, row, valid_c2, cell_size, vf1 } => {
            let c2 = class_def(cd2, right) as usize;
            if c2 >= valid_c2 { return None; }
            Some(value_x_advance(row, c2 * cell_size, vf1))
        }
    }
}

#[inline]
fn apply_pair_matches(
    remaining: &mut [u64; 4],
    out: &mut [i16],
    touched: &mut bool,
    mut eval: impl FnMut(usize) -> Option<i16>,
) {
    for_each_set_bit(remaining, |r| {
        let Some(delta) = eval(r) else { return false; };
        if delta != 0 {
            out[r] = out[r].saturating_add(delta);
            *touched = true;
        }
        true
    });
}

#[inline]
fn for_each_set_bit(mask: &mut [u64; 4], mut f: impl FnMut(usize) -> bool) {
    for (word_idx, slot) in mask.iter_mut().enumerate() {
        let mut pending = *slot;
        while pending != 0 {
            let bit = pending.trailing_zeros() as usize;
            pending &= pending - 1;
            if f((word_idx << 6) | bit) {
                *slot &= !(1u64 << bit);
            }
        }
    }
}

/// Active horizontal kerning table source (preferring `GPOS` `kern` over legacy `kern`).
pub(crate) enum KernSource<'a> {
    None,
    Legacy(Kern<'a>),
    Gpos(GposKern<'a>),
}

impl<'a> KernSource<'a> {
    pub fn for_font(font: &FontRef<'a>) -> Self {
        if let Ok(Some(gpos)) = font.gpos_kern() && gpos.has_lookups() {
            return Self::Gpos(gpos);
        }
        if let Ok(Some(kern)) = font.kern() {
            return Self::Legacy(kern);
        }
        Self::None
    }

    /// Fills `out` (up to 256 entries) with horizontal kerning for `(left, rights[r])`.
    ///
    /// Zero glyph IDs stay `0`; `first_occ[r]` must name the smallest index `<= r` sharing
    /// `rights[r]`. Returns `true` iff at least one entry in `out` is non-zero.
    pub(crate) fn fill_row(
        &self,
        left: GlyphId,
        rights: &[u16],
        first_occ: &[u8],
        out: &mut [i16],
    ) -> bool {
        let n = rights.len().min(first_occ.len()).min(out.len()).min(256);
        let out = &mut out[..n];
        out.fill(0);
        if n == 0 || self.is_none() {
            return false;
        }
        let rights = &rights[..n];
        let first_occ = &first_occ[..n];
        let mut unique = [0u64; 4];
        for r in 0..n {
            if rights[r] != 0 && first_occ[r] as usize == r {
                unique[r >> 6] |= 1u64 << (r & 63);
            }
        }
        if unique == [0; 4] {
            return false;
        }
        let touched = match self {
            Self::None => false,
            Self::Legacy(k) => k.fill_row(left, rights, unique, out),
            Self::Gpos(g) => g.fill_row(left, rights, unique, out),
        };
        if !touched || !out.iter().any(|&v| v != 0) {
            return false;
        }
        for r in 0..n {
            let prev_r = first_occ[r] as usize;
            if prev_r < r {
                out[r] = out[prev_r];
            }
        }
        true
    }

    #[inline]
    pub fn is_none(&self) -> bool {
        matches!(self, Self::None)
    }
}