//! Reachable per-position glyph state and glyph matchers for tabular run verification.

use rune_font::audit::{ClassDef, Coverage};
use rune_font::{FontRef, GlyphId};

const INLINE_POS_GLYPHS_CAP: usize = 12;

/// Stack-inline (`<= 12` entries) or heap reachable-glyph set for one run position, avoiding a
/// per-character `Vec<GlyphId>` allocation for fixed glyphs (1 entry) and digits (10 entries).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum PosGlyphs {
    Inline {
        buf: [GlyphId; INLINE_POS_GLYPHS_CAP],
        len: u8,
    },
    Heap(Vec<GlyphId>),
}

impl Default for PosGlyphs {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl PosGlyphs {
    #[inline]
    const fn new() -> Self {
        Self::Inline {
            buf: [GlyphId::NOTDEF; INLINE_POS_GLYPHS_CAP],
            len: 0,
        }
    }

    #[inline]
    const fn single(g: GlyphId) -> Self {
        let mut buf = [GlyphId::NOTDEF; INLINE_POS_GLYPHS_CAP];
        buf[0] = g;
        Self::Inline { buf, len: 1 }
    }

    #[inline]
    fn push_unique(&mut self, g: GlyphId) {
        if self.contains(&g) {
            return;
        }
        match self {
            Self::Inline { buf, len } if usize::from(*len) < INLINE_POS_GLYPHS_CAP => {
                buf[usize::from(*len)] = g;
                *len += 1;
            }
            Self::Inline { buf, len } => {
                let mut vec = Vec::with_capacity(INLINE_POS_GLYPHS_CAP * 2);
                vec.extend_from_slice(&buf[..usize::from(*len)]);
                vec.push(g);
                *self = Self::Heap(vec);
            }
            Self::Heap(vec) => vec.push(g),
        }
    }
}

impl std::ops::Deref for PosGlyphs {
    type Target = [GlyphId];

    #[inline]
    fn deref(&self) -> &[GlyphId] {
        match self {
            Self::Inline { buf, len } => &buf[..usize::from(*len)],
            Self::Heap(vec) => vec.as_slice(),
        }
    }
}

impl<'a> IntoIterator for &'a PosGlyphs {
    type Item = &'a GlyphId;
    type IntoIter = std::slice::Iter<'a, GlyphId>;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

pub(super) enum PosGlyphsIntoIter {
    Inline {
        buf: [GlyphId; INLINE_POS_GLYPHS_CAP],
        pos: u8,
        len: u8,
    },
    Heap(std::vec::IntoIter<GlyphId>),
}

impl Iterator for PosGlyphsIntoIter {
    type Item = GlyphId;

    #[inline]
    fn next(&mut self) -> Option<GlyphId> {
        match self {
            Self::Inline { buf, pos, len } => {
                if *pos < *len {
                    let g = buf[usize::from(*pos)];
                    *pos += 1;
                    Some(g)
                } else {
                    None
                }
            }
            Self::Heap(iter) => iter.next(),
        }
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        let rem = match self {
            Self::Inline { pos, len, .. } => usize::from(*len - *pos),
            Self::Heap(iter) => iter.len(),
        };
        (rem, Some(rem))
    }
}

impl IntoIterator for PosGlyphs {
    type Item = GlyphId;
    type IntoIter = PosGlyphsIntoIter;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        match self {
            Self::Inline { buf, len } => PosGlyphsIntoIter::Inline { buf, pos: 0, len },
            Self::Heap(vec) => PosGlyphsIntoIter::Heap(vec.into_iter()),
        }
    }
}

/// Per-position reachable glyph sets inside one shaped run.
pub(super) struct RunState {
    /// For each byte position in the run: `Some(slot_idx)` if a digit slot, else `None`.
    pub(super) digit_slot: Vec<Option<usize>>,
    /// For each position in the run: all glyph IDs reachable so far (over-approximation used to
    /// detect whether any ligature or contextual rule can possibly match).
    pub(super) pos_glyphs: Vec<PosGlyphs>,
    /// Current glyph ID for each digit slot `s` and digit `d in 0..10` at the current stage of
    /// the ascending GSUB lookup walk.
    pub(super) cur_digit: Vec<[GlyphId; 10]>,
    /// Final observed glyph IDs from Parley's 10 uniform fills, for soundness verification.
    pub(super) observed_digits: Vec<[GlyphId; 10]>,
    /// Final observed non-digit glyph IDs from Parley's uniform fills.
    observed_fixed: Vec<(usize, GlyphId)>,
}

impl RunState {
    pub(super) fn new(
        font: &FontRef<'_>,
        run_mask: &[u8],
        observed_digits: &[[u32; 10]],
        observed_fixed: &[(usize, u32)],
    ) -> Option<Self> {
        let charmap = font.cmap().ok()?;
        let mut digit_slot = Vec::with_capacity(run_mask.len());
        let mut pos_glyphs = Vec::with_capacity(run_mask.len());
        let mut cur_digit = Vec::with_capacity(observed_digits.len());
        let mut obs_digits = Vec::with_capacity(observed_digits.len());
        let mut ds_idx = 0usize;

        for &b in run_mask {
            if b.is_ascii_digit() {
                let mut base = [GlyphId::NOTDEF; 10];
                let mut obs = [GlyphId::NOTDEF; 10];
                let mut union = PosGlyphs::new();
                let raw_obs = observed_digits.get(ds_idx)?;
                for d in 0..10usize {
                    let ch = (b'0' + d as u8) as char;
                    let g = charmap.map(ch).filter(|&g| g != GlyphId::NOTDEF)?;
                    base[d] = g;
                    obs[d] = u32_to_gid16(raw_obs[d])?;
                    union.push_unique(g);
                }
                digit_slot.push(Some(ds_idx));
                cur_digit.push(base);
                obs_digits.push(obs);
                pos_glyphs.push(union);
                ds_idx += 1;
            } else {
                let base = charmap.map(b as char).filter(|&g| g != GlyphId::NOTDEF)?;
                digit_slot.push(None);
                pos_glyphs.push(PosGlyphs::single(base));
            }
        }
        if ds_idx != observed_digits.len() {
            return None;
        }
        let mut obs_fixed = Vec::with_capacity(observed_fixed.len());
        for &(pos, gid) in observed_fixed {
            if pos >= run_mask.len() {
                return None;
            }
            obs_fixed.push((pos, u32_to_gid16(gid)?));
        }
        Some(RunState {
            digit_slot,
            pos_glyphs,
            cur_digit,
            observed_digits: obs_digits,
            observed_fixed: obs_fixed,
        })
    }

    pub(super) fn len(&self) -> usize {
        self.pos_glyphs.len()
    }

    pub(super) fn has_digit_in(&self, range: std::ops::Range<usize>) -> bool {
        self.digit_slot[range].iter().any(Option::is_some)
    }

    pub(super) fn add_glyph_at(&mut self, pos: usize, g: GlyphId) {
        self.pos_glyphs[pos].push_unique(g);
    }

    /// True if `matcher` matches at least one glyph currently reachable at `pos`.
    pub(super) fn pos_matches(&self, pos: usize, matcher: &impl GlyphMatcher) -> bool {
        self.pos_glyphs[pos].iter().any(|&g| matcher.matches(g))
    }

    /// True if at digit position `pos`, `matcher` treats all 10 digits symmetrically:
    /// all 10 current digit glyphs match `matcher`.
    pub(super) fn digit_symmetric_match(&self, pos: usize, matcher: &impl GlyphMatcher) -> bool {
        let Some(ds) = self.digit_slot[pos] else { return true };
        self.cur_digit[ds].iter().all(|&g| matcher.matches(g))
    }

    /// Soundness check after GSUB: every glyph ID Parley actually produced must be accounted for
    /// by our active GSUB walk.
    pub(super) fn observed_accounted_for(&self) -> bool {
        for (pos, &slot) in self.digit_slot.iter().enumerate() {
            if let Some(ds) = slot {
                for d in 0..10 {
                    let obs = self.observed_digits[ds][d];
                    if !self.pos_glyphs[pos].contains(&obs) {
                        return false;
                    }
                }
            }
        }
        self.observed_fixed.iter().all(|&(pos, gid)| self.pos_glyphs[pos].contains(&gid))
    }
}

pub(super) trait GlyphMatcher {
    fn matches(&self, g: GlyphId) -> bool;
}

impl GlyphMatcher for GlyphId {
    fn matches(&self, g: GlyphId) -> bool {
        *self == g
    }
}

impl GlyphMatcher for Coverage<'_> {
    fn matches(&self, g: GlyphId) -> bool {
        self.get(g).is_some()
    }
}

pub(super) struct ClassMatcher<'a> {
    pub(super) class_def: &'a ClassDef<'a>,
    pub(super) class: u16,
}

impl GlyphMatcher for ClassMatcher<'_> {
    fn matches(&self, g: GlyphId) -> bool {
        self.class_def.get(g) == self.class
    }
}

/// First input glyph of a Format-2 Context/ChainingContext rule must satisfy both the outer
/// coverage table AND the rule set's class.
pub(super) struct CoveredClassMatcher<'a> {
    pub(super) coverage: &'a Coverage<'a>,
    pub(super) class_def: &'a ClassDef<'a>,
    pub(super) class: u16,
}

impl GlyphMatcher for CoveredClassMatcher<'_> {
    fn matches(&self, g: GlyphId) -> bool {
        self.coverage.get(g).is_some() && self.class_def.get(g) == self.class
    }
}

fn u32_to_gid16(g: u32) -> Option<GlyphId> {
    u16::try_from(g).ok().map(GlyphId::new)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pos_glyphs_stays_inline_up_to_12_and_spills_on_13() {
        let mut pg = PosGlyphs::single(GlyphId::new(1));
        assert!(matches!(pg, PosGlyphs::Inline { len: 1, .. }));
        for id in 1..=12u16 {
            pg.push_unique(GlyphId::new(id));
        }
        assert!(matches!(pg, PosGlyphs::Inline { len: 12, .. }));
        // Duplicate at capacity must not spill.
        pg.push_unique(GlyphId::new(6));
        assert!(matches!(pg, PosGlyphs::Inline { len: 12, .. }));
        let expected_inline: Vec<GlyphId> = (1..=12).map(GlyphId::new).collect();
        assert_eq!(&*pg, expected_inline.as_slice());
        assert_eq!(pg.clone().into_iter().collect::<Vec<_>>(), expected_inline);

        pg.push_unique(GlyphId::new(13));
        pg.push_unique(GlyphId::new(13));
        assert!(matches!(pg, PosGlyphs::Heap(_)));
        let expected_heap: Vec<GlyphId> = (1..=13).map(GlyphId::new).collect();
        assert_eq!(&*pg, expected_heap.as_slice());
        let mut borrowed = Vec::new();
        for &g in &pg {
            borrowed.push(g);
        }
        assert_eq!(borrowed, expected_heap);
        assert_eq!(pg.into_iter().collect::<Vec<_>>(), expected_heap);
    }
}

