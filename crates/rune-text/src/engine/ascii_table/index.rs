//! Compact per-audit glyph and class lookup indices for [`super::audit`] and [`super::punct`].
//!
//! Precomputing sorted `(gid, token_mask)` tables and `class -> token_mask` maps replaces
//! repeated full-slot `Coverage::get`, `ClassDef::get`, and linear `GlyphId` scans inside
//! OpenType contextual, ligature, and `PairPos` loops without changing audit semantics.

#![forbid(unsafe_code)]

use rune_font::GlyphId;
use rune_font::audit::{ClassDef, Coverage};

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
        let slice = match cov.sorted_bounds() {
            Some((lo, hi)) => {
                if hi < self.min_gid || lo > self.max_gid {
                    return 0;
                }
                let a = self.entries.partition_point(|&(g, _)| g < lo);
                let b = self.entries[a..].partition_point(|&(g, _)| g <= hi);
                &self.entries[a..a + b]
            }
            None => &self.entries,
        };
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
        for &(g, m) in &index.entries {
            let bits = m & domain;
            if bits == 0 {
                continue;
            }
            let cls = cd.get(GlyphId::new(g));
            if let Some(slot) = inline.get_mut(usize::from(cls)) {
                *slot |= bits;
            } else if let Some(entry) = overflow.iter_mut().find(|e| e.0 == cls) {
                entry.1 |= bits;
            } else {
                overflow.push((cls, bits));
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
}
