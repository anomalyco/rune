use alloc::vec::Vec;
use core::cmp::Ordering;

use crate::be::{GlyphId, Tag, i16_at, slice_at, tags, tail_at, try_reserve, u16_at, u32_at};
use crate::error::FontError;
use crate::sfnt::FontRef;

const LOOKUP_PAIR_POS: u16 = 2;
const LOOKUP_EXTENSION_POS: u16 = 9;
const VALUE_X_ADVANCE: u16 = 0x0004;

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
        for _ in 0..self.n_tables {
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
}

fn search_kern_format_0(body: &[u8], needle: u32) -> Option<i16> {
    let n_pairs = u16_at(body, 0)? as usize;
    let pairs = slice_at(body, 8, n_pairs.checked_mul(6)?)?;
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

/// Zero-copy `GPOS` `kern` feature reader supporting `PairPos` Format 1 & 2 and `ExtensionPos`.
#[derive(Clone, Debug)]
pub struct GposKern<'a> {
    lookup_list: &'a [u8],
    lookup_count: u16,
    lookups: Vec<u16>,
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
        lookups.sort_unstable();
        lookups.dedup();
        lookups.retain(|&idx| idx < lookup_count);

        Ok(Self {
            lookup_list,
            lookup_count,
            lookups,
        })
    }

    /// Returns `true` when at least one `kern` lookup was resolved in `GPOS`.
    #[inline]
    pub fn has_lookups(&self) -> bool {
        !self.lookups.is_empty()
    }

    /// Returns the horizontal X-advance kerning adjustment in font units for `(left, right)`.
    pub fn pair_value(&self, left: GlyphId, right: GlyphId) -> i16 {
        let mut total = 0i16;
        for &lookup_idx in &self.lookups {
            if lookup_idx >= self.lookup_count {
                continue;
            }
            if let Some(delta) = self.eval_lookup(lookup_idx, left, right) {
                total = total.saturating_add(delta);
            }
        }
        total
    }

    fn eval_lookup(&self, lookup_idx: u16, left: GlyphId, right: GlyphId) -> Option<i16> {
        let off = u16_at(self.lookup_list, 2 + lookup_idx as usize * 2)? as usize;
        let lookup = tail_at(self.lookup_list, off)?;
        let lookup_type = u16_at(lookup, 0)?;
        let sub_count = u16_at(lookup, 4)? as usize;
        for s in 0..sub_count {
            let sub_off = u16_at(lookup, 6 + s * 2)? as usize;
            let raw_sub = tail_at(lookup, sub_off)?;
            let (eff_type, sub) = if lookup_type == LOOKUP_EXTENSION_POS {
                let fmt = u16_at(raw_sub, 0)?;
                if fmt != 1 {
                    continue;
                }
                let ext_type = u16_at(raw_sub, 2)?;
                let ext_off = u32_at(raw_sub, 4)? as usize;
                (ext_type, tail_at(raw_sub, ext_off)?)
            } else {
                (lookup_type, raw_sub)
            };
            if eff_type != LOOKUP_PAIR_POS {
                continue;
            }
            if let Some(delta) = eval_pair_pos(sub, left, right) {
                return Some(delta);
            }
        }
        None
    }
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

#[inline]
fn value_record_size(value_format: u16) -> usize {
    (value_format & 0x00FF).count_ones() as usize * 2
}

#[inline]
fn value_x_advance(data: &[u8], offset: usize, value_format: u16) -> i16 {
    if (value_format & VALUE_X_ADVANCE) == 0 {
        return 0;
    }
    let field_off = (value_format & 0x0003).count_ones() as usize * 2;
    i16_at(data, offset + field_off).unwrap_or(0)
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

fn coverage_index(cov: &[u8], gid: GlyphId) -> Option<usize> {
    let format = u16_at(cov, 0)?;
    match format {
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

fn class_def(cd: &[u8], gid: GlyphId) -> u16 {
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
    pub fn is_none(&self) -> bool {
        matches!(self, Self::None)
    }
}