//! Pre-parsed `GPOS` `PairPos` subtable evaluation and lookup-local stack cache for long runs.

use core::cmp::Ordering;

use crate::be::{F2Dot14, GlyphId, slice_at, tail_at, u16_at};
use crate::hvar::ItemVariationStore;
use crate::ot::gdef::Gdef;
use crate::ot::gpos::{GPOS_EXTENSION, GPOS_PAIR};
use crate::ot::layout::{GlyphInfo, LookupHeader, class_def, coverage_index, next_glyph};
use crate::ot::value::{ValueDelta, read_value_record, value_record_size};

/// Minimum glyph-run length that activates the lookup-local `PairPos` stack cache.
pub(super) const PAIR_CACHE_MIN_GLYPHS: usize = 64;
/// Maximum subtables per `PairPos` lookup handled by the stack-resolved fast path.
pub(super) const MAX_PAIR_SUBTABLES: usize = 8;
const PAIR_CACHE_SLOTS: usize = 32;

/// Validated `PairPos` Format 1 or Format 2 subtable header reused across positions in one lookup.
#[derive(Clone, Copy)]
pub(super) struct ParsedPairSubtable<'a> {
    cov: &'a [u8],
    vf1: u16,
    vf2: u16,
    sz1: usize,
    kind: PairSubtableKind<'a>,
}

#[derive(Clone, Copy)]
enum PairSubtableKind<'a> {
    Format1 {
        sub: &'a [u8],
        pair_set_count: usize,
        stride: usize,
    },
    Format2 {
        sub: &'a [u8],
        cd1: &'a [u8],
        cd2: &'a [u8],
        c1_count: usize,
        c2_count: usize,
        cell: usize,
    },
}

impl<'a> ParsedPairSubtable<'a> {
    /// Parses a `PairPos` Format 1 or Format 2 subtable header without evaluating any pair.
    #[inline]
    pub(super) fn parse(sub: &'a [u8]) -> Option<Self> {
        let format = u16_at(sub, 0)?;
        let cov = tail_at(sub, u16_at(sub, 2)? as usize)?;
        let vf1 = u16_at(sub, 4)?;
        let vf2 = u16_at(sub, 6)?;
        let sz1 = value_record_size(vf1);
        let sz2 = value_record_size(vf2);
        let kind = match format {
            1 => PairSubtableKind::Format1 {
                sub,
                pair_set_count: u16_at(sub, 8)? as usize,
                stride: 2usize.checked_add(sz1)?.checked_add(sz2)?,
            },
            2 => PairSubtableKind::Format2 {
                sub,
                cd1: tail_at(sub, u16_at(sub, 8)? as usize)?,
                cd2: tail_at(sub, u16_at(sub, 10)? as usize)?,
                c1_count: u16_at(sub, 12)? as usize,
                c2_count: u16_at(sub, 14)? as usize,
                cell: sz1.checked_add(sz2)?,
            },
            _ => return None,
        };
        Some(Self { cov, vf1, vf2, sz1, kind })
    }

    /// Evaluates `(left_gid, right_gid)`, returning `(first_delta, second_delta, value_format_2)`.
    #[inline]
    pub(super) fn eval(
        &self,
        left_gid: GlyphId,
        right_gid: GlyphId,
        ivs: Option<ItemVariationStore<'_>>,
        coords: &[F2Dot14],
    ) -> Option<(ValueDelta, ValueDelta, u16)> {
        let cov_idx = coverage_index(self.cov, left_gid)?;
        match self.kind {
            PairSubtableKind::Format1 { sub, pair_set_count, stride } => {
                if cov_idx >= pair_set_count {
                    return None;
                }
                let ps_off = 10usize.checked_add(cov_idx.checked_mul(2)?)?;
                let ps = tail_at(sub, u16_at(sub, ps_off)? as usize)?;
                let count = u16_at(ps, 0)? as usize;
                let records = slice_at(ps, 2, count.checked_mul(stride)?)?;
                let mut lo = 0usize;
                let mut hi = count;
                while lo < hi {
                    let mid = lo + (hi - lo) / 2;
                    let base = mid * stride;
                    match u16_at(records, base)?.cmp(&right_gid.0) {
                        Ordering::Less => lo = mid + 1,
                        Ordering::Greater => hi = mid,
                        Ordering::Equal => {
                            // In PairPosFormat1, Device/VariationIndex offsets are relative to PairSet (`ps`).
                            let d1 = read_value_record(ps, records, base + 2, self.vf1, ivs, coords);
                            let d2 = read_value_record(
                                ps,
                                records,
                                base + 2 + self.sz1,
                                self.vf2,
                                ivs,
                                coords,
                            );
                            return Some((d1, d2, self.vf2));
                        }
                    }
                }
                None
            }
            PairSubtableKind::Format2 { sub, cd1, cd2, c1_count, c2_count, cell } => {
                let c1 = class_def(cd1, left_gid) as usize;
                let c2 = class_def(cd2, right_gid) as usize;
                if c1 >= c1_count || c2 >= c2_count {
                    return None;
                }
                let off = 16usize.checked_add(
                    c1.checked_mul(c2_count)?
                        .checked_add(c2)?
                        .checked_mul(cell)?,
                )?;
                if off.checked_add(cell)? > sub.len() {
                    return None;
                }
                let d1 = read_value_record(sub, sub, off, self.vf1, ivs, coords);
                let d2 = read_value_record(sub, sub, off + self.sz1, self.vf2, ivs, coords);
                Some((d1, d2, self.vf2))
            }
        }
    }
}

#[derive(Clone, Copy, Default)]
struct PairCacheSlot {
    key: u32,
    d1: ValueDelta,
    d2: ValueDelta,
    /// `0` marks an empty slot so `(GlyphId(0), GlyphId(0))` caches safely.
    attempts: u8,
    matched: bool,
    advance_second: bool,
}

#[inline]
pub(super) const fn pair_cache_index(key: u32) -> usize {
    (key.wrapping_mul(0x9E37_79B1) >> 27) as usize
}

/// Applies a top-level `PairPos`-only lookup using pre-parsed subtables, a single neighbor lookup
/// per eligible position, and a stack-local 32-slot direct-mapped cache discarded on return.
///
/// Returns `false` without mutating `glyphs` or `budget` if any subtable fails to resolve to a
/// valid `PairPos` Format 1/2 subtable, so the caller can fall back to the generic loop.
#[inline(never)]
pub(super) fn apply_pair_lookup_cached(
    header: &LookupHeader<'_>,
    lookup_mask: u32,
    feat_mask: u64,
    gdef: Option<&Gdef<'_>>,
    ivs: Option<ItemVariationStore<'_>>,
    coords: &[F2Dot14],
    glyphs: &mut [GlyphInfo],
    budget: &mut usize,
) -> bool {
    let subtable_count = usize::from(header.subtable_count);
    if subtable_count == 0 || subtable_count > MAX_PAIR_SUBTABLES {
        return false;
    }
    let mut subtables: [Option<ParsedPairSubtable<'_>>; MAX_PAIR_SUBTABLES] =
        [None; MAX_PAIR_SUBTABLES];
    for (s, slot) in subtables[..subtable_count].iter_mut().enumerate() {
        let Some((kind, raw)) = header.subtable(s, GPOS_EXTENSION) else {
            return false;
        };
        if kind != GPOS_PAIR {
            return false;
        }
        let Some(parsed) = ParsedPairSubtable::parse(raw) else {
            return false;
        };
        *slot = Some(parsed);
    }

    let mut cache = [PairCacheSlot::default(); PAIR_CACHE_SLOTS];
    let limit = glyphs.len();
    let mut pos = 0usize;
    while pos < limit && *budget > 0 {
        let left = glyphs[pos];
        if (lookup_mask != 0 && (left.mask & lookup_mask) == 0)
            || (feat_mask != 0 && (left.feat_mask & feat_mask) == 0)
            || header.should_skip(gdef, left.gid)
        {
            pos += 1;
            continue;
        }
        let Some(second) = next_glyph(glyphs, pos, limit, gdef, header) else {
            *budget = budget.saturating_sub(subtable_count);
            pos += 1;
            continue;
        };
        let right = glyphs[second];
        if feat_mask != 0 && (right.feat_mask & feat_mask) == 0 {
            *budget = budget.saturating_sub(subtable_count);
            pos += 1;
            continue;
        }

        let key = (u32::from(left.gid.0) << 16) | u32::from(right.gid.0);
        let idx = pair_cache_index(key);
        let cached = cache[idx];
        if cached.attempts != 0 && cached.key == key {
            let need = usize::from(cached.attempts);
            if *budget < need {
                *budget = 0;
                return true;
            }
            *budget -= need;
            if cached.matched {
                cached.d1.apply(&mut glyphs[pos]);
                cached.d2.apply(&mut glyphs[second]);
                pos = if cached.advance_second { second + 1 } else { pos + 1 };
            } else {
                pos += 1;
            }
            continue;
        }

        let mut matched_entry: Option<(ValueDelta, ValueDelta, bool, u8)> = None;
        let mut completed = true;
        for (s, maybe_sub) in subtables[..subtable_count].iter().enumerate() {
            if *budget == 0 {
                completed = false;
                break;
            }
            *budget -= 1;
            let Some(parsed) = maybe_sub else {
                continue;
            };
            if let Some((d1, d2, vf2)) = parsed.eval(left.gid, right.gid, ivs, coords) {
                matched_entry = Some((d1, d2, vf2 != 0, (s + 1) as u8));
                break;
            }
        }
        if !completed {
            return true;
        }
        if let Some((d1, d2, advance_second, attempts)) = matched_entry {
            d1.apply(&mut glyphs[pos]);
            d2.apply(&mut glyphs[second]);
            cache[idx] = PairCacheSlot {
                key,
                d1,
                d2,
                attempts,
                matched: true,
                advance_second,
            };
            pos = if advance_second { second + 1 } else { pos + 1 };
        } else {
            cache[idx] = PairCacheSlot {
                key,
                d1: ValueDelta::default(),
                d2: ValueDelta::default(),
                attempts: subtable_count as u8,
                matched: false,
                advance_second: false,
            };
            pos += 1;
        }
    }
    true
}
