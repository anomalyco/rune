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
        let mut off = if self.is_aat { 8usize } else { 4 };
        for _ in 0..self.n_tables.min(MAX_LEGACY_KERN_SUBTABLES) {
            if off >= self.data.len() {
                break;
            }
            let (sub_len, header_len, is_horiz, is_cross, is_min, is_override, format) =
                if self.is_aat {
                    let (Some(len), Some(cov)) = (u32_at(self.data, off), u16_at(self.data, off + 4)) else {
                        break;
                    };
                    (
                        len as usize,
                        8usize,
                        (cov & 0x8000) == 0,
                        (cov & 0x4000) != 0,
                        false,
                        false,
                        cov & 0x00FF,
                    )
                } else {
                    let (Some(len), Some(cov)) = (u16_at(self.data, off + 2), u16_at(self.data, off + 4)) else {
                        break;
                    };
                    (
                        len as usize,
                        6usize,
                        (cov & 0x0001) != 0,
                        (cov & 0x0004) != 0,
                        (cov & 0x0002) != 0,
                        (cov & 0x0008) != 0,
                        cov >> 8,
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
            if let Some(val) = search_kern_format_0(&sub[header_len..], needle) {
                if is_override {
                    total = val;
                } else {
                    total = total.saturating_add(val);
                }
            }
        }
        total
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
    if n_pairs == 0 {
        return None;
    }
    let mut lo = 0usize;
    let mut hi = n_pairs;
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

fn search_kern_format_0(body: &[u8], needle: u32) -> Option<i16> {
    let n_pairs = u16_at(body, 0)? as usize;
    let pairs = slice_at(body, 8, n_pairs.checked_mul(6)?)?;
    search_kern_pairs(pairs, n_pairs, needle)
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
        collect_script_kern(script_list, feature_list, tags::LATN, &mut lookups)?;
        if lookups.is_empty() {
            collect_script_kern(script_list, feature_list, tags::DFLT, &mut lookups)?;
        }
        rune_alloc::sort::small_sort_unstable_by(&mut lookups, |a, b| a < b);
        lookups.dedup();
        lookups.retain(|&idx| idx < lookup_count);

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

    /// Returns `true` if any resolved `PairPos` subtable covers `left`.
    #[inline]
    pub(crate) fn may_have_left(&self, left: GlyphId) -> bool {
        self.subtables.iter().any(|&sub| {
            u16_at(sub, 2)
                .and_then(|off| tail_at(sub, off as usize))
                .and_then(|cov| coverage_index(cov, left))
                .is_some()
        })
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
    out: &mut Vec<u16>,
) -> Result<(), FontError> {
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
    let req_idx = u16_at(lang, 2).unwrap_or(0xFFFF);
    if req_idx != 0xFFFF {
        collect_feature_if_kern(feature_list, req_idx, out)?;
    }
    let Some(feat_count) = u16_at(lang, 4).map(|c| c as usize) else {
        return Ok(());
    };
    for i in 0..feat_count {
        let Some(fi) = u16_at(lang, 6 + i * 2) else {
            break;
        };
        collect_feature_if_kern(feature_list, fi, out)?;
    }
    Ok(())
}

fn collect_feature_if_kern(
    feature_list: &[u8],
    feature_idx: u16,
    out: &mut Vec<u16>,
) -> Result<(), FontError> {
    let Some(count) = u16_at(feature_list, 0) else {
        return Ok(());
    };
    if feature_idx >= count {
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
    let take = lc.min(max_entries);
    try_reserve(out, take)?;
    for i in 0..take {
        if let Some(li) = u16_at(feat, 4 + i * 2) {
            out.push(li);
        }
    }
    Ok(())
}

fn eval_pair_pos(sub: &[u8], left: GlyphId, right: GlyphId) -> Option<i16> {
    let format = u16_at(sub, 0)?;
    let cov_off = u16_at(sub, 2)? as usize;
    let vf1 = u16_at(sub, 4)?;
    let vf2 = u16_at(sub, 6)?;
    let sz1 = value_record_size(vf1);
    let sz2 = value_record_size(vf2);
    let cov_idx = coverage_index(tail_at(sub, cov_off)?, left)?;

    match format {
        1 => {
            let pair_set_count = u16_at(sub, 8)? as usize;
            if cov_idx >= pair_set_count {
                return None;
            }
            let ps_off = u16_at(sub, 10 + cov_idx * 2)? as usize;
            let ps = tail_at(sub, ps_off)?;
            let count = u16_at(ps, 0)? as usize;
            let rec_size = 2usize.checked_add(sz1)?.checked_add(sz2)?;
            let records = slice_at(ps, 2, count.checked_mul(rec_size)?)?;
            let mut lo = 0usize;
            let mut hi = count;
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                let base = mid * rec_size;
                let second = u16_at(records, base)?;
                match second.cmp(&right.0) {
                    Ordering::Less => lo = mid + 1,
                    Ordering::Greater => hi = mid,
                    Ordering::Equal => return Some(value_x_advance(records, base + 2, vf1)),
                }
            }
            None
        }
        2 => {
            let cd1_off = u16_at(sub, 8)? as usize;
            let cd2_off = u16_at(sub, 10)? as usize;
            let c1_count = u16_at(sub, 12)? as usize;
            let c2_count = u16_at(sub, 14)? as usize;
            let c1 = class_def(tail_at(sub, cd1_off)?, left) as usize;
            let c2 = class_def(tail_at(sub, cd2_off)?, right) as usize;
            if c1 >= c1_count || c2 >= c2_count {
                return None;
            }
            let cell_size = sz1.checked_add(sz2)?;
            let cell_idx = c1.checked_mul(c2_count)?.checked_add(c2)?;
            let off = 16usize.checked_add(cell_idx.checked_mul(cell_size)?)?;
            if off.checked_add(cell_size)? > sub.len() {
                return None;
            }
            Some(value_x_advance(sub, off, vf1))
        }
        _ => None,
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

    #[inline]
    pub fn pair_value(&self, left: GlyphId, right: GlyphId) -> i16 {
        match self {
            Self::None => 0,
            Self::Legacy(k) => k.pair_value(left, right),
            Self::Gpos(g) => g.pair_value(left, right),
        }
    }

    #[inline]
    pub fn may_have_left(&self, left: GlyphId) -> bool {
        match self {
            Self::None => false,
            Self::Legacy(_) => true,
            Self::Gpos(g) => g.may_have_left(left),
        }
    }

    #[inline]
    pub fn is_none(&self) -> bool {
        matches!(self, Self::None)
    }
}