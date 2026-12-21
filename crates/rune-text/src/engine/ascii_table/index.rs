//! Compact per-audit glyph and class lookup indices for [`super::audit`] and [`super::punct`].
//!
//! Precomputing sorted `(gid, token_mask)` tables and `class -> token_mask` maps replaces
//! repeated full-slot `Coverage::get`, `ClassDef::get`, and linear `GlyphId` scans inside
//! OpenType contextual, ligature, and `PairPos` loops without changing audit semantics.

#![forbid(unsafe_code)]

use rune_core::SmallVec;
use rune_font::GlyphId;
use rune_font::audit::{ClassDef, Coverage};

/// Per-slot reachable `GlyphId` set stored inline for up to 4 glyphs before spilling to the heap.
pub(super) type SlotReach = SmallVec<GlyphId, 4>;

const INLINE_CLASSES: usize = 64;

/// Sorted, deduplicated map from `GlyphId` to the bitmask of audited slot tokens containing it.
pub(super) struct GlyphIndex {
    entries: Vec<(u16, u128)>,
    min_gid: u16,
    max_gid: u16,
}

impl GlyphIndex {
    pub(super) fn from_sets<S: AsRef<[GlyphId]>>(sets: &[S], tok: fn(usize) -> u8) -> Self {
        let mut raw: Vec<(u16, u128)> = Vec::with_capacity(sets.len().saturating_add(8));
        for (slot, gids) in sets.iter().enumerate() {
            let bit = 1_u128 << tok(slot);
            for &g in gids.as_ref() {
                raw.push((g.0, bit));
            }
        }
        if raw.is_empty() {
            return Self { entries: raw, min_gid: u16::MAX, max_gid: 0 };
        }
        raw.sort_unstable_by_key(|&(g, _)| g);
        let mut w = 0usize;
        for r in 1..raw.len() {
            if raw[r].0 == raw[w].0 {
                raw[w].1 |= raw[r].1;
            } else {
                w += 1;
                raw[w] = raw[r];
            }
        }
        raw.truncate(w + 1);
        let min_gid = raw[0].0;
        let max_gid = raw[w].0;
        Self { entries: raw, min_gid, max_gid }
    }

    #[inline]
    pub(super) fn glyph_mask(&self, gid: GlyphId, elig: u128) -> u128 {
        if elig == 0 || gid.0 < self.min_gid || gid.0 > self.max_gid {
            return 0;
        }
        self.entries
            .binary_search_by_key(&gid.0, |&(g, _)| g)
            .map_or(0, |i| self.entries[i].1 & elig)
    }

    #[inline]
    pub(super) fn covered_mask(&self, cov: &Coverage<'_>, elig: u128) -> u128 {
        if elig == 0 || self.entries.is_empty() || cov.is_empty() {
            return 0;
        }
        let rcount = cov.record_count();
        match cov.format() {
            1 if rcount <= 24 => {
                // Verify strict ascending order as we scan so malformed unsorted format 1 tables
                // fall back to `cov.get` and preserve exact binary-search semantics.
                let mut out = 0_u128;
                let mut prev: Option<u16> = None;
                for ri in 0..rcount {
                    let Some(g) = cov.format1_glyph(ri) else { break };
                    if prev.is_some_and(|p| g <= p) {
                        return self.covered_mask_scan(cov, &self.entries, elig);
                    }
                    prev = Some(g);
                    if g >= self.min_gid && g <= self.max_gid {
                        out |= self.glyph_mask(GlyphId::new(g), elig);
                    }
                }
                return out;
            }
            1 if rcount <= self.entries.len().saturating_mul(2) => {
                // Keep scanning even after `ei == self.entries.len()` so a late out-of-order entry
                // still triggers fallback to `cov.get` (preserving exact binary-search semantics).
                let mut out = 0_u128;
                let mut prev: Option<u16> = None;
                let mut ei = 0_usize;
                for ri in 0..rcount {
                    let Some(g) = cov.format1_glyph(ri) else { break };
                    if prev.is_some_and(|p| g <= p) {
                        return self.covered_mask_scan(cov, &self.entries, elig);
                    }
                    prev = Some(g);
                    while ei < self.entries.len() && self.entries[ei].0 < g {
                        ei += 1;
                    }
                    if ei < self.entries.len() && self.entries[ei].0 == g {
                        out |= self.entries[ei].1 & elig;
                        ei += 1;
                    }
                }
                return out;
            }
            2 => {
                let Some((lo, hi)) = cov.sorted_bounds() else { return 0 };
                if hi < self.min_gid || lo > self.max_gid {
                    return 0;
                }
                let a = self.entries.partition_point(|&(g, _)| g < lo);
                let b = self.entries[a..].partition_point(|&(g, _)| g <= hi);
                let slice = &self.entries[a..a + b];
                if slice.is_empty() {
                    return 0;
                }
                if rcount <= slice.len().saturating_mul(2) {
                    let mut out = 0_u128;
                    let mut ei = 0_usize;
                    let last_g = slice[slice.len() - 1].0;
                    for ri in 0..rcount {
                        let Some((r_lo, r_hi)) = cov.format2_range(ri) else { break };
                        if r_lo > last_g {
                            break;
                        }
                        if r_hi < slice[ei].0 {
                            continue;
                        }
                        while ei < slice.len() && slice[ei].0 < r_lo {
                            ei += 1;
                        }
                        while ei < slice.len() && slice[ei].0 <= r_hi {
                            out |= slice[ei].1 & elig;
                            ei += 1;
                        }
                        if ei >= slice.len() {
                            break;
                        }
                    }
                    return out;
                }
                return self.covered_mask_scan(cov, slice, elig);
            }
            _ => {}
        }
        self.covered_mask_scan(cov, &self.entries, elig)
    }

    #[inline]
    fn covered_mask_scan(&self, cov: &Coverage<'_>, slice: &[(u16, u128)], elig: u128) -> u128 {
        let mut out = 0_u128;
        for &(g, m) in slice {
            let hit = m & elig;
            if hit != 0 && cov.get(GlyphId::new(g)).is_some() {
                out |= hit;
            }
        }
        out
    }
}

/// Precomputed `class_id -> token_mask` map for a single OpenType `ClassDef` subtable.
pub(super) struct ClassMasks {
    inline: [u128; INLINE_CLASSES],
    overflow: Vec<(u16, u128)>,
}

impl ClassMasks {
    pub(super) fn build(index: &GlyphIndex, cd: &ClassDef<'_>, domain: u128) -> Self {
        let mut inline = [0_u128; INLINE_CLASSES];
        let mut overflow: Vec<(u16, u128)> = Vec::new();
        let mut add = |cls: u16, bits: u128| {
            if let Some(slot) = inline.get_mut(usize::from(cls)) {
                *slot |= bits;
            } else if let Some(entry) = overflow.iter_mut().find(|e| e.0 == cls) {
                entry.1 |= bits;
            } else {
                overflow.push((cls, bits));
            }
        };
        if let Some((lo, hi)) = cd.format1_bounds() {
            for &(g, m) in &index.entries {
                let bits = m & domain;
                if bits == 0 {
                    continue;
                }
                if g >= lo && g <= hi {
                    add(cd.format1_at(usize::from(g - lo)), bits);
                } else {
                    add(0, bits);
                }
            }
        } else if let Some(rcount) = cd.format2_count() {
            let mut ri = 0_usize;
            let mut cur = (rcount > 0).then(|| cd.format2_range(0)).flatten();
            for &(g, m) in &index.entries {
                let bits = m & domain;
                if bits == 0 {
                    continue;
                }
                while let Some((_, r_hi, _)) = cur && r_hi < g {
                    ri += 1;
                    cur = (ri < rcount).then(|| cd.format2_range(ri)).flatten();
                }
                match cur {
                    Some((r_lo, _, cls)) if g >= r_lo => add(cls, bits),
                    _ => add(0, bits),
                }
            }
        } else {
            for &(g, m) in &index.entries {
                let bits = m & domain;
                if bits != 0 {
                    add(cd.get(GlyphId::new(g)), bits);
                }
            }
        }
        if overflow.len() > 8 {
            overflow.sort_unstable_by_key(|e| e.0);
        }
        Self { inline, overflow }
    }

    #[inline]
    pub(super) fn mask(&self, cls: u16, elig: u128) -> u128 {
        let raw = if let Some(&m) = self.inline.get(usize::from(cls)) {
            m
        } else if self.overflow.len() > 8 {
            self.overflow
                .binary_search_by_key(&cls, |e| e.0)
                .map_or(0, |i| self.overflow[i].1)
        } else {
            self.overflow.iter().find_map(|&(c, m)| (c == cls).then_some(m)).unwrap_or(0)
        };
        raw & elig
    }
}

/// Sorted `(gid, slot_index)` lookup table for `PairPos::Format1` second-glyph matching.
///
/// Ties on `gid` are ordered by ascending `slot_index` so iteration matches a linear slot scan.
pub(super) struct SlotByGid {
    entries: Vec<(u16, u8)>,
    min_gid: u16,
    max_gid: u16,
}

impl SlotByGid {
    pub(super) fn from_slice(gids: &[GlyphId]) -> Self {
        assert!(gids.len() <= u8::MAX as usize, "slot table exceeds u8 index");
        let mut entries: Vec<(u16, u8)> = gids
            .iter()
            .enumerate()
            .map(|(s, &g)| (g.0, s as u8))
            .collect();
        if entries.is_empty() {
            return Self { entries, min_gid: u16::MAX, max_gid: 0 };
        }
        entries.sort_unstable();
        let min_gid = entries[0].0;
        let max_gid = entries[entries.len() - 1].0;
        Self { entries, min_gid, max_gid }
    }

    #[inline]
    pub(super) fn slots(&self, gid: GlyphId) -> &[(u16, u8)] {
        if gid.0 < self.min_gid || gid.0 > self.max_gid {
            return &[];
        }
        let a = self.entries.partition_point(|&(g, _)| g < gid.0);
        let mut b = a;
        while b < self.entries.len() && self.entries[b].0 == gid.0 {
            b += 1;
        }
        &self.entries[a..b]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id_tok(slot: usize) -> u8 {
        slot as u8
    }

    #[test]
    fn glyph_index_merges_duplicate_gids_and_respects_bounds() {
        let sets: [&[GlyphId]; 4] = [
            &[GlyphId::new(10), GlyphId::new(30)],
            &[GlyphId::new(20)],
            &[GlyphId::new(10)],
            &[],
        ];
        let idx = GlyphIndex::from_sets(&sets, id_tok);
        let all = 0b1111_u128;
        assert_eq!(idx.glyph_mask(GlyphId::new(9), all), 0);
        assert_eq!(idx.glyph_mask(GlyphId::new(10), all), 0b0101);
        assert_eq!(idx.glyph_mask(GlyphId::new(10), 0b0010), 0);
        assert_eq!(idx.glyph_mask(GlyphId::new(20), all), 0b0010);
        assert_eq!(idx.glyph_mask(GlyphId::new(30), all), 0b0001);
        assert_eq!(idx.glyph_mask(GlyphId::new(31), all), 0);
    }

    #[test]
    fn slot_by_gid_preserves_ascending_slot_order() {
        let gids = [GlyphId::new(50), GlyphId::new(12), GlyphId::new(50), GlyphId::new(50)];
        let sbg = SlotByGid::from_slice(&gids);
        let slots: Vec<u8> = sbg.slots(GlyphId::new(50)).iter().map(|&(_, s)| s).collect();
        assert_eq!(slots, vec![0, 2, 3]);
        assert!(sbg.slots(GlyphId::new(11)).is_empty());
        assert!(sbg.slots(GlyphId::new(51)).is_empty());
    }

    #[test]
    fn covered_mask_matches_naive_across_formats_and_unsorted_fmt1() {
        let sets: [[GlyphId; 1]; 4] = [
            [GlyphId::new(5)],
            [GlyphId::new(10)],
            [GlyphId::new(20)],
            [GlyphId::new(25)],
        ];
        let idx = GlyphIndex::from_sets(&sets, id_tok);
        // Empty format 1
        let empty = Coverage::parse(&[0, 1, 0, 0]).unwrap();
        assert!(empty.is_empty());
        assert_eq!(empty.sorted_bounds(), None);
        assert_eq!(idx.covered_mask(&empty, 0b1111), 0);
        // Single-entry format 1
        let single = Coverage::parse(&[0, 1, 0, 1, 0, 10]).unwrap();
        assert_eq!(single.sorted_bounds(), Some((10, 10)));
        assert_eq!(idx.covered_mask(&single, 0b1111), 0b0010);
        // Multi-entry format 1 (sorted_bounds returns None; matches naive even if unsorted)
        let unsorted = Coverage::parse(&[0, 1, 0, 3, 0, 10, 0, 5, 0, 25]).unwrap();
        assert_eq!(unsorted.sorted_bounds(), None);
        let naive = (0..4).fold(0_u128, |m, s| {
            if unsorted.get(sets[s][0]).is_some() { m | (1_u128 << s) } else { m }
        });
        assert_eq!(idx.covered_mask(&unsorted, 0b1111), naive);
        // Format 2 disjoint and overlapping
        let fmt2 = Coverage::parse(&[0, 2, 0, 1, 0, 10, 0, 20, 0, 0]).unwrap();
        assert_eq!(fmt2.sorted_bounds(), Some((10, 20)));
        assert_eq!(idx.covered_mask(&fmt2, 0b1111), 0b0110);
        let fmt2_hi = Coverage::parse(&[0, 2, 0, 1, 0, 100, 0, 200, 0, 0]).unwrap();
        assert_eq!(idx.covered_mask(&fmt2_hi, 0b1111), 0);
    }

    #[test]
    fn class_masks_handles_inline_and_overflow_classes() {
        let mut gids = Vec::new();
        for i in 0..12u16 {
            gids.push([GlyphId::new(10 + i)]);
        }
        let idx = GlyphIndex::from_sets(&gids, id_tok);
        // ClassDef Format 1: start=10, count=12, classes 0, 5, 63, 64, 100..108
        let classes = [0u16, 5, 63, 64, 100, 101, 102, 103, 104, 105, 106, 107];
        let mut raw = vec![0, 1, 0, 10, 0, 12];
        for c in classes {
            raw.extend_from_slice(&c.to_be_bytes());
        }
        let cd = ClassDef::parse(&raw).unwrap();
        let domain = (1_u128 << 12) - 1;
        let cm = ClassMasks::build(&idx, &cd, domain);
        for (slot, c) in classes.iter().copied().enumerate() {
            assert_eq!(cm.mask(c, domain), 1_u128 << slot, "class {c}");
        }
        assert_eq!(cm.mask(999, domain), 0);
        assert_eq!(cm.mask(64, 0), 0);
    }

    #[test]
    fn covered_mask_matches_naive_on_large_fmt1_late_unsorted_and_dup() {
        let sets: Vec<[GlyphId; 1]> = (0..40_u16).map(|k| [GlyphId::new(10 + k * 3)]).collect();
        let idx = GlyphIndex::from_sets(&sets, |s| s as u8);
        let naive = |cov: &Coverage<'_>, elig: u128| -> u128 {
            let mut m = 0_u128;
            for (s, &[g]) in sets.iter().enumerate() {
                if (elig & (1_u128 << s)) != 0 && cov.get(g).is_some() {
                    m |= 1_u128 << s;
                }
            }
            m
        };
        let make_fmt1 = |gids: &[u16]| -> Vec<u8> {
            let mut b = vec![0, 1];
            b.extend_from_slice(&(gids.len() as u16).to_be_bytes());
            for &g in gids { b.extend_from_slice(&g.to_be_bytes()); }
            b
        };
        let sorted50: Vec<u16> = (0..50_u16).map(|k| 5 + k * 4).collect();
        let b50 = make_fmt1(&sorted50);
        let c50 = Coverage::parse(&b50).unwrap();
        assert_eq!(idx.covered_mask(&c50, u128::MAX), naive(&c50, u128::MAX));
        assert_eq!(idx.covered_mask(&c50, 0xAAAA_5555_u128), naive(&c50, 0xAAAA_5555_u128));

        let mut late_unsorted = sorted50;
        late_unsorted[49] = 1;
        let blu = make_fmt1(&late_unsorted);
        let clu = Coverage::parse(&blu).unwrap();
        assert_eq!(idx.covered_mask(&clu, u128::MAX), naive(&clu, u128::MAX));

        let dup = make_fmt1(&[10, 13, 13, 16, 19]);
        let cdup = Coverage::parse(&dup).unwrap();
        assert_eq!(idx.covered_mask(&cdup, u128::MAX), naive(&cdup, u128::MAX));
    }

    #[test]
    fn class_masks_matches_naive_on_fmt1_fmt2_and_trailing_bytes() {
        let sets: Vec<[GlyphId; 1]> = [2, 5, 6, 7, 15, 20, 21, 50, 65535_u16]
            .into_iter()
            .map(|g| [GlyphId::new(g)])
            .collect();
        let idx = GlyphIndex::from_sets(&sets, |s| s as u8);
        let check = |cd: &ClassDef<'_>, domain: u128| {
            let cm = ClassMasks::build(&idx, cd, domain);
            for cls in [0_u16, 1, 2, 3, 70, 999] {
                let mut expected = 0_u128;
                for (s, &[g]) in sets.iter().enumerate() {
                    let bit = 1_u128 << s;
                    if (domain & bit) != 0 && cd.get(g) == cls {
                        expected |= bit;
                    }
                }
                assert_eq!(cm.mask(cls, u128::MAX), expected, "cls={cls}");
            }
        };
        let mut f1 = vec![0, 1];
        f1.extend_from_slice(&65530_u16.to_be_bytes());
        f1.extend_from_slice(&10_u16.to_be_bytes());
        for c in [1_u16, 2, 0, 70, 3, 70, 1, 1, 1, 1] { f1.extend_from_slice(&c.to_be_bytes()); }
        f1.extend_from_slice(&[0xFF; 12]);
        let cd1 = ClassDef::parse(&f1).unwrap();
        assert_eq!(cd1.format1_at(10), 0);
        check(&cd1, u128::MAX);

        let mut f2_empty = vec![0, 2, 0, 0];
        f2_empty.extend_from_slice(&[0, 0, 0xFF, 0xFF, 0, 5]);
        let cd_empty = ClassDef::parse(&f2_empty).unwrap();
        assert_eq!(cd_empty.format2_range(0), None);
        check(&cd_empty, u128::MAX);

        let mut f2 = vec![0, 2, 0, 2];
        for v in [5_u16, 7, 2, 20, 25, 70] { f2.extend_from_slice(&v.to_be_bytes()); }
        f2.extend_from_slice(&[0xAA; 12]);
        check(&ClassDef::parse(&f2).unwrap(), 0b1_0111_1101);
    }

    #[test]
    fn slot_reach_stays_inline_through_four_and_spills_cleanly() {
        let mut r = SlotReach::new();
        assert!(r.is_empty() && !r.spilled());
        for g in 1..=4_u16 {
            r.push(GlyphId::new(g));
            assert_eq!(r.len(), usize::from(g));
            assert!(!r.spilled());
        }
        assert!(r.contains(&GlyphId::new(3)));
        let inline_clone = r.clone();
        assert_eq!(inline_clone, r);
        assert!(!inline_clone.spilled());
        r.push(GlyphId::new(5));
        assert!(r.spilled());
        assert_eq!(r.as_slice(), [1, 2, 3, 4, 5].map(GlyphId::new).as_slice());
        assert_eq!(r.clone(), r);
        r.clear();
        assert!(r.is_empty());
        r.extend_from_slice(&[GlyphId::new(10), GlyphId::new(20)]);
        assert_eq!(r, SlotReach::from([GlyphId::new(10), GlyphId::new(20)].as_slice()));
        let sets = [r, inline_clone];
        let idx = GlyphIndex::from_sets(&sets, id_tok);
        assert_eq!(idx.glyph_mask(GlyphId::new(10), 0b11), 0b01);
        assert_eq!(idx.glyph_mask(GlyphId::new(4), 0b11), 0b10);
    }
}
