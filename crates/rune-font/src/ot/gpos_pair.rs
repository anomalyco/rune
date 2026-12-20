//! Pre-parsed `GPOS` `PairPos` subtable evaluation and lookup-local stack cache for long runs.

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::cell::Cell;
use core::cmp::Ordering;

use crate::be::{
    F2Dot14, GlyphId, slice_at, tags, tail_at, try_reserve, try_resize_fill, u16_at,
};
use crate::error::FontError;
use crate::hvar::ItemVariationStore;
use crate::ot::digest::{TableSig, table_sig};
use crate::ot::gdef::Gdef;
use crate::ot::gpos::{GPOS_EXTENSION, GPOS_PAIR, Gpos, next_glyph_opt, should_skip_opt};
use crate::ot::layout::{GlyphInfo, LookupEntry, LookupHeader, class_def, coverage_index};
use crate::ot::shaper::TableView;
use crate::ot::value::{ValueDelta, read_value_record, value_record_size};

/// Minimum glyph-run length that activates the lookup-local `PairPos` stack cache.
pub(super) const PAIR_CACHE_MIN_GLYPHS: usize = 16;
/// Minimum glyph-run length when precomputed `PairPos` glyph-ID LUTs are active.
pub(super) const PAIR_LUT_MIN_GLYPHS: usize = 2;
/// Cumulative multi-glyph count before lazily building per-plan `PairPos` glyph-ID LUTs.
pub(super) const PAIR_LUT_WARMUP_GLYPHS: u16 = 128;
/// Maximum subtables per `PairPos` lookup handled by the stack-resolved fast path.
pub(super) const MAX_PAIR_SUBTABLES: usize = 8;
const PAIR_CACHE_SLOTS: usize = 32;
const MAX_LUT_GID: usize = 2048;
/// Allows `InterVariable`'s two 3-subtable kerning lookups (`24.5 KiB`) alongside `Inter-Regular`
/// (`16.5 KiB`) while capping per-plan LUT memory.
const MAX_PAIR_LUT_BYTES: usize = 32 * 1024;
const MIN_PAIR_F1_COV_ENTRIES: usize = 16;
pub(super) const COV_UNCOVERED: u16 = u16::MAX;
pub(super) const COV_FALLBACK: u16 = u16::MAX - 1;

#[inline]
pub(super) fn record_pair_lut_warmup(seen: &Cell<u16>, glyphs: usize) -> bool {
    let next = seen.get().saturating_add(glyphs.min(u16::MAX as usize) as u16);
    seen.set(next);
    next >= PAIR_LUT_WARMUP_GLYPHS
}

/// Per-`ShapePlan` `PairPos` coverage/class lookup tables for low glyph IDs, guarded by `GPOS`
/// content fingerprint [`TableSig`].
#[derive(Clone, Debug, Default)]
pub(crate) struct GposPairLuts {
    sig: Option<TableSig>,
    entries: Vec<(u16, PairLookupLut)>,
}

/// Precomputed per-subtable LUTs for a single `GPOS` `PairPos` lookup.
#[derive(Clone, Debug)]
pub(super) struct PairLookupLut {
    subtables: Box<[Option<PairSubtableLut>]>,
}

#[derive(Clone, Debug)]
enum PairSubtableLut {
    Format1 {
        cov_idx: Box<[u16]>,
    },
    Format2 {
        cov_bits: Box<[u64]>,
        cd1: Box<[u8]>,
        cd2: Box<[u8]>,
    },
}

impl PairLookupLut {
    #[inline]
    fn subtable(&self, idx: usize) -> Option<&PairSubtableLut> {
        self.subtables.get(idx).and_then(Option::as_ref)
    }

    #[cfg(test)]
    fn heap_bytes(&self) -> usize {
        self.subtables
            .iter()
            .flatten()
            .map(|sub| match sub {
                PairSubtableLut::Format1 { cov_idx } => cov_idx.len() * 2,
                PairSubtableLut::Format2 { cov_bits, cd1, cd2 } => {
                    cov_bits.len() * 8 + cd1.len() + cd2.len()
                }
            })
            .sum()
    }
}

impl GposPairLuts {
    pub(crate) fn build(
        gpos: Option<Gpos<'_>>,
        tv: TableView<'_>,
        cached_sig: Option<TableSig>,
        lookups: &[LookupEntry],
    ) -> Result<Self, FontError> {
        let Some(gpos) = gpos else {
            return Ok(Self::default());
        };
        let num_glyphs = tv
            .data
            .map_or_else(|| tv.font.maxp().map_or(0, |m| m.num_glyphs), |d| d.num_glyphs);
        let lut_len = usize::from(num_glyphs).min(MAX_LUT_GID);
        if lut_len == 0 || lookups.is_empty() {
            return Ok(Self::default());
        }
        let mut entries: Vec<(u16, PairLookupLut)> = Vec::new();
        let mut seen: Vec<u16> = Vec::new();
        let mut last_idx: Option<u16> = None;
        let mut used_bytes = 0usize;
        for entry in lookups {
            let idx = entry.index;
            if last_idx == Some(idx) {
                continue;
            }
            last_idx = Some(idx);
            let Some(header) = gpos.layout.lookup(idx) else {
                continue;
            };
            if header.lookup_type != GPOS_PAIR && header.lookup_type != GPOS_EXTENSION {
                continue;
            }
            match seen.binary_search(&idx) {
                Ok(_) => continue,
                Err(pos) => {
                    try_reserve(&mut seen, 1)?;
                    seen.insert(pos, idx);
                }
            }
            if let Some(lut) = build_lookup_lut(&header, lut_len, &mut used_bytes)? {
                try_reserve(&mut entries, 1)?;
                entries.push((idx, lut));
            }
        }
        if entries.is_empty() {
            return Ok(Self::default());
        }
        let Some(sig) = cached_sig.or_else(|| table_sig(tv, tags::GPOS, |d| d.gpos_sig)) else {
            return Ok(Self::default());
        };
        entries.sort_unstable_by_key(|e| e.0);
        Ok(Self {
            sig: Some(sig),
            entries,
        })
    }

    #[inline]
    pub(crate) fn for_view(&self, tv: TableView<'_>) -> Option<&Self> {
        match (self.sig, tv.data) {
            (Some(expected), Some(data)) if data.gpos_sig == Some(expected) => Some(self),
            _ => None,
        }
    }

    #[inline]
    pub(super) fn get(&self, lookup_idx: u16) -> Option<&PairLookupLut> {
        let pos = self.entries.binary_search_by_key(&lookup_idx, |e| e.0).ok()?;
        Some(&self.entries[pos].1)
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    pub(super) fn clear(&mut self) {
        self.sig = None;
        self.entries.clear();
    }

    #[cfg(test)]
    pub(super) fn heap_bytes(&self) -> usize {
        self.entries.iter().map(|(_, lut)| lut.heap_bytes()).sum()
    }
}

fn build_lookup_lut(
    header: &LookupHeader<'_>,
    lut_len: usize,
    used_bytes: &mut usize,
) -> Result<Option<PairLookupLut>, FontError> {
    let sub_count = usize::from(header.subtable_count);
    if sub_count == 0 || sub_count > MAX_PAIR_SUBTABLES {
        return Ok(None);
    }
    let mut subs: Vec<Option<PairSubtableLut>> = Vec::new();
    let mut any = false;
    let start_bytes = *used_bytes;
    for s in 0..sub_count {
        let Some((kind, raw)) = header.subtable(s, GPOS_EXTENSION) else {
            *used_bytes = start_bytes;
            return Ok(None);
        };
        if kind != GPOS_PAIR {
            *used_bytes = start_bytes;
            return Ok(None);
        }
        let Some(parsed) = ParsedPairSubtable::parse(raw) else {
            *used_bytes = start_bytes;
            return Ok(None);
        };
        if subs.is_empty() {
            try_reserve(&mut subs, sub_count)?;
        }
        let sub_lut = build_subtable_lut(parsed, lut_len, used_bytes)?;
        any |= sub_lut.is_some();
        subs.push(sub_lut);
    }
    if !any {
        *used_bytes = start_bytes;
        return Ok(None);
    }
    Ok(Some(PairLookupLut {
        subtables: subs.into_boxed_slice(),
    }))
}

fn build_subtable_lut(
    parsed: ParsedPairSubtable<'_>,
    lut_len: usize,
    used_bytes: &mut usize,
) -> Result<Option<PairSubtableLut>, FontError> {
    match parsed.kind {
        PairSubtableKind::Format1 { .. } => {
            if usize::from(u16_at(parsed.cov, 2).unwrap_or(0)) < MIN_PAIR_F1_COV_ENTRIES {
                return Ok(None);
            }
            let need = lut_len.saturating_mul(2);
            if used_bytes.saturating_add(need) > MAX_PAIR_LUT_BYTES {
                return Ok(None);
            }
            let mut cov_idx = Vec::new();
            try_resize_fill(&mut cov_idx, lut_len, COV_UNCOVERED)?;
            fill_coverage_idx(parsed.cov, &mut cov_idx);
            *used_bytes += need;
            Ok(Some(PairSubtableLut::Format1 {
                cov_idx: cov_idx.into_boxed_slice(),
            }))
        }
        PairSubtableKind::Format2 {
            cd1,
            cd2,
            c1_count,
            c2_count,
            ..
        } => {
            if c1_count > usize::from(u8::MAX) || c2_count > usize::from(u8::MAX) {
                return Ok(None);
            }
            let words = lut_len.div_ceil(64);
            let need = words.saturating_mul(8).saturating_add(lut_len.saturating_mul(2));
            if used_bytes.saturating_add(need) > MAX_PAIR_LUT_BYTES {
                return Ok(None);
            }
            let mut cov_bits = Vec::new();
            let mut lut_cd1 = Vec::new();
            let mut lut_cd2 = Vec::new();
            try_resize_fill(&mut cov_bits, words, 0u64)?;
            try_resize_fill(&mut lut_cd1, lut_len, 0u8)?;
            try_resize_fill(&mut lut_cd2, lut_len, 0u8)?;
            fill_coverage_bits(parsed.cov, lut_len, &mut cov_bits);
            fill_class_def(cd1, &mut lut_cd1);
            fill_class_def(cd2, &mut lut_cd2);
            *used_bytes += need;
            Ok(Some(PairSubtableLut::Format2 {
                cov_bits: cov_bits.into_boxed_slice(),
                cd1: lut_cd1.into_boxed_slice(),
                cd2: lut_cd2.into_boxed_slice(),
            }))
        }
    }
}

fn try_visit_coverage(
    cov: &[u8],
    lut_len: usize,
    mut on_range: impl FnMut(usize, usize, usize),
) -> bool {
    let rd = |s: &[u8]| usize::from(u16::from_be_bytes([s[0], s[1]]));
    let (Some(format), Some(count)) = (u16_at(cov, 0), u16_at(cov, 2).map(usize::from)) else {
        return true;
    };
    let mut min_next = 0usize;
    match format {
        1 => {
            let Some(glyphs) = count.checked_mul(2).and_then(|n| slice_at(cov, 4, n)) else { return true };
            for (i, pair) in glyphs.chunks_exact(2).enumerate() {
                let g = rd(pair);
                if g < min_next { return false; }
                min_next = g + 1;
                if g < lut_len { on_range(g, g, i); }
            }
        }
        2 => {
            let Some(ranges) = count.checked_mul(6).and_then(|n| slice_at(cov, 4, n)) else { return true };
            for rec in ranges.chunks_exact(6) {
                let (start, end) = (rd(&rec[0..2]), rd(&rec[2..4]));
                if start > end || start < min_next { return false; }
                min_next = end + 1;
                if start < lut_len { on_range(start, end.min(lut_len - 1), rd(&rec[4..6])); }
            }
        }
        _ => {}
    }
    true
}

/// Populates a pre-filled (`COV_UNCOVERED`) coverage-index LUT; falls back to binary search if malformed.
pub(super) fn fill_coverage_idx(cov: &[u8], out: &mut [u16]) {
    let ok = try_visit_coverage(cov, out.len(), |start, hi, start_idx| {
        for (off, slot) in out[start..=hi].iter_mut().enumerate() {
            *slot = (start_idx + off).min(usize::from(COV_FALLBACK)) as u16;
        }
    });
    if !ok {
        out.fill(COV_UNCOVERED);
        for (g, slot) in out.iter_mut().enumerate() {
            if let Some(ci) = coverage_index(cov, GlyphId(g as u16)) {
                *slot = ci.min(usize::from(COV_FALLBACK)) as u16;
            }
        }
    }
}

/// Populates a zeroed coverage bitset LUT; falls back to binary search on malformed orderings.
pub(super) fn fill_coverage_bits(cov: &[u8], lut_len: usize, out: &mut [u64]) {
    let ok = try_visit_coverage(cov, lut_len, |start, hi, _| {
        for g in start..=hi { out[g >> 6] |= 1u64 << (g & 63); }
    });
    if !ok {
        out.fill(0);
        for g in 0..lut_len {
            if coverage_index(cov, GlyphId(g as u16)).is_some() { out[g >> 6] |= 1u64 << (g & 63); }
        }
    }
}

/// Populates a zeroed `ClassDef` LUT (clamped to `u8::MAX`), matching `class_def` on malformed tables.
pub(super) fn fill_class_def(cd: &[u8], out: &mut [u8]) {
    let rd = |s: &[u8]| u16::from_be_bytes([s[0], s[1]]);
    let lut_len = out.len();
    let Some(format) = u16_at(cd, 0) else { return };
    let mut ok = true;
    match format {
        1 => {
            let (Some(start), Some(count)) = (u16_at(cd, 2), u16_at(cd, 4)) else { return };
            let start = usize::from(start);
            if start >= lut_len || cd.len() < 8 { return; }
            let n = usize::from(count).min((cd.len() - 6) / 2).min(lut_len - start);
            for (slot, pair) in out[start..start + n].iter_mut().zip(cd[6..6 + n * 2].chunks_exact(2)) {
                *slot = rd(pair).min(u16::from(u8::MAX)) as u8;
            }
        }
        2 => {
            let Some(count) = u16_at(cd, 2).map(usize::from) else { return };
            let Some(ranges) = count.checked_mul(6).and_then(|n| slice_at(cd, 4, n)) else { return };
            let mut min_next = 0usize;
            for rec in ranges.chunks_exact(6) {
                let (start, end) = (usize::from(rd(&rec[0..2])), usize::from(rd(&rec[2..4])));
                if start > end || start < min_next { ok = false; break; }
                min_next = end + 1;
                if start < lut_len {
                    out[start..=end.min(lut_len - 1)].fill(rd(&rec[4..6]).min(u16::from(u8::MAX)) as u8);
                }
            }
        }
        _ => {}
    }
    if !ok {
        for (g, slot) in out.iter_mut().enumerate() {
            *slot = class_def(cd, GlyphId(g as u16)).min(u16::from(u8::MAX)) as u8;
        }
    }
}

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
        self.eval_with_lut(None, left_gid, right_gid, ivs, coords)
    }

    #[inline]
    fn eval_with_lut(
        &self,
        lut: Option<&PairSubtableLut>,
        left_gid: GlyphId,
        right_gid: GlyphId,
        ivs: Option<ItemVariationStore<'_>>,
        coords: &[F2Dot14],
    ) -> Option<(ValueDelta, ValueDelta, u16)> {
        match self.kind {
            PairSubtableKind::Format1 { sub, pair_set_count, stride } => {
                let cov_idx = if let Some(PairSubtableLut::Format1 { cov_idx }) = lut
                    && let Some(&raw) = cov_idx.get(left_gid.0 as usize)
                {
                    if raw == COV_UNCOVERED {
                        return None;
                    }
                    if raw == COV_FALLBACK {
                        coverage_index(self.cov, left_gid)?
                    } else {
                        usize::from(raw)
                    }
                } else {
                    coverage_index(self.cov, left_gid)?
                };
                self.eval_format1(sub, pair_set_count, stride, cov_idx, right_gid, ivs, coords)
            }
            PairSubtableKind::Format2 { sub, cd1, cd2, c1_count, c2_count, cell } => {
                let (c1, c2) = if let Some(PairSubtableLut::Format2 {
                    cov_bits,
                    cd1: lut_cd1,
                    cd2: lut_cd2,
                }) = lut
                {
                    let li = left_gid.0 as usize;
                    let c1 = if li < lut_cd1.len() {
                        if (cov_bits[li >> 6] & (1u64 << (li & 63))) == 0 {
                            return None;
                        }
                        usize::from(lut_cd1[li])
                    } else {
                        coverage_index(self.cov, left_gid)?;
                        class_def(cd1, left_gid) as usize
                    };
                    let c2 = lut_cd2
                        .get(right_gid.0 as usize)
                        .map_or_else(|| class_def(cd2, right_gid) as usize, |&c| usize::from(c));
                    (c1, c2)
                } else {
                    coverage_index(self.cov, left_gid)?;
                    (class_def(cd1, left_gid) as usize, class_def(cd2, right_gid) as usize)
                };
                self.eval_format2(sub, c1, c2, c1_count, c2_count, cell, ivs, coords)
            }
        }
    }

    #[inline]
    fn eval_format1(
        &self,
        sub: &[u8],
        pair_set_count: usize,
        stride: usize,
        cov_idx: usize,
        right_gid: GlyphId,
        ivs: Option<ItemVariationStore<'_>>,
        coords: &[F2Dot14],
    ) -> Option<(ValueDelta, ValueDelta, u16)> {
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
                    let d2 =
                        read_value_record(ps, records, base + 2 + self.sz1, self.vf2, ivs, coords);
                    return Some((d1, d2, self.vf2));
                }
            }
        }
        None
    }

    #[inline]
    fn eval_format2(
        &self,
        sub: &[u8],
        c1: usize,
        c2: usize,
        c1_count: usize,
        c2_count: usize,
        cell: usize,
        ivs: Option<ItemVariationStore<'_>>,
        coords: &[F2Dot14],
    ) -> Option<(ValueDelta, ValueDelta, u16)> {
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
    cached_marks: Option<bool>,
    pair_lut: Option<&PairLookupLut>,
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
    let subs = &subtables[..subtable_count];
    if glyphs.len() < PAIR_CACHE_MIN_GLYPHS {
        apply_pair_loop_direct(
            subs,
            header,
            lookup_mask,
            feat_mask,
            gdef,
            cached_marks,
            pair_lut,
            ivs,
            coords,
            glyphs,
            budget,
        );
    } else {
        apply_pair_loop_stack_cached(
            subs,
            header,
            lookup_mask,
            feat_mask,
            gdef,
            cached_marks,
            pair_lut,
            ivs,
            coords,
            glyphs,
            budget,
        );
    }
    true
}

fn apply_pair_loop_direct(
    subtables: &[Option<ParsedPairSubtable<'_>>],
    header: &LookupHeader<'_>,
    lookup_mask: u32,
    feat_mask: u64,
    gdef: Option<&Gdef<'_>>,
    cached_marks: Option<bool>,
    pair_lut: Option<&PairLookupLut>,
    ivs: Option<ItemVariationStore<'_>>,
    coords: &[F2Dot14],
    glyphs: &mut [GlyphInfo],
    budget: &mut usize,
) {
    let subtable_count = subtables.len();
    let limit = glyphs.len();
    let mut pos = 0usize;
    while pos < limit && *budget > 0 {
        let left = glyphs[pos];
        if (lookup_mask != 0 && (left.mask & lookup_mask) == 0)
            || (feat_mask != 0 && (left.feat_mask & feat_mask) == 0)
            || should_skip_opt(header, gdef, &left, cached_marks)
        {
            pos += 1;
            continue;
        }
        let Some(second) = next_glyph_opt(glyphs, pos, limit, gdef, header, cached_marks) else {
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
        let mut next_pos = pos + 1;
        for (s, maybe_sub) in subtables.iter().enumerate() {
            if *budget == 0 {
                return;
            }
            *budget -= 1;
            let Some(parsed) = maybe_sub else {
                continue;
            };
            let sub_lut = pair_lut.and_then(|l| l.subtable(s));
            if let Some((d1, d2, vf2)) =
                parsed.eval_with_lut(sub_lut, left.gid, right.gid, ivs, coords)
            {
                d1.apply(&mut glyphs[pos]);
                d2.apply(&mut glyphs[second]);
                if vf2 != 0 {
                    next_pos = second + 1;
                }
                break;
            }
        }
        pos = next_pos;
    }
}

#[inline(never)]
fn apply_pair_loop_stack_cached(
    subtables: &[Option<ParsedPairSubtable<'_>>],
    header: &LookupHeader<'_>,
    lookup_mask: u32,
    feat_mask: u64,
    gdef: Option<&Gdef<'_>>,
    cached_marks: Option<bool>,
    pair_lut: Option<&PairLookupLut>,
    ivs: Option<ItemVariationStore<'_>>,
    coords: &[F2Dot14],
    glyphs: &mut [GlyphInfo],
    budget: &mut usize,
) {
    let subtable_count = subtables.len();
    let mut cache = [PairCacheSlot::default(); PAIR_CACHE_SLOTS];
    let limit = glyphs.len();
    let mut pos = 0usize;
    while pos < limit && *budget > 0 {
        let left = glyphs[pos];
        if (lookup_mask != 0 && (left.mask & lookup_mask) == 0)
            || (feat_mask != 0 && (left.feat_mask & feat_mask) == 0)
            || should_skip_opt(header, gdef, &left, cached_marks)
        {
            pos += 1;
            continue;
        }
        let Some(second) = next_glyph_opt(glyphs, pos, limit, gdef, header, cached_marks) else {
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
                return;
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
        for (s, maybe_sub) in subtables.iter().enumerate() {
            if *budget == 0 {
                completed = false;
                break;
            }
            *budget -= 1;
            let Some(parsed) = maybe_sub else {
                continue;
            };
            let sub_lut = pair_lut.and_then(|l| l.subtable(s));
            if let Some((d1, d2, vf2)) =
                parsed.eval_with_lut(sub_lut, left.gid, right.gid, ivs, coords)
            {
                matched_entry = Some((d1, d2, vf2 != 0, (s + 1) as u8));
                break;
            }
        }
        if !completed {
            return;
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
}
