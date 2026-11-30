//! Reachable per-position glyph state and glyph matchers for tabular run verification.

use skrifa::raw::tables::layout::{ClassDef, CoverageTable};
use skrifa::raw::FontRef;
use skrifa::{GlyphId, GlyphId16, MetadataProvider};

/// Per-position reachable glyph sets inside one shaped run.
pub(super) struct RunState {
    /// For each byte position in the run: `Some(slot_idx)` if a digit slot, else `None`.
    pub(super) digit_slot: Vec<Option<usize>>,
    /// For each position in the run: all glyph IDs reachable so far (over-approximation used to
    /// detect whether any ligature or contextual rule can possibly match).
    pub(super) pos_glyphs: Vec<Vec<GlyphId16>>,
    /// Current glyph ID for each digit slot `s` and digit `d in 0..10` at the current stage of
    /// the ascending GSUB lookup walk.
    pub(super) cur_digit: Vec<[GlyphId16; 10]>,
    /// Final observed glyph IDs from Parley's 10 uniform fills, for soundness verification.
    pub(super) observed_digits: Vec<[GlyphId16; 10]>,
    /// Final observed non-digit glyph IDs from Parley's uniform fills.
    observed_fixed: Vec<(usize, GlyphId16)>,
}

impl RunState {
    pub(super) fn new(
        font: &FontRef<'_>,
        run_mask: &[u8],
        observed_digits: &[[u32; 10]],
        observed_fixed: &[(usize, u32)],
    ) -> Option<Self> {
        let charmap = font.charmap();
        let mut digit_slot = Vec::with_capacity(run_mask.len());
        let mut pos_glyphs = Vec::with_capacity(run_mask.len());
        let mut cur_digit = Vec::with_capacity(observed_digits.len());
        let mut obs_digits = Vec::with_capacity(observed_digits.len());
        let mut ds_idx = 0usize;

        for &b in run_mask {
            if b.is_ascii_digit() {
                let mut base = [GlyphId16::NOTDEF; 10];
                let mut obs = [GlyphId16::NOTDEF; 10];
                let mut union = Vec::with_capacity(10);
                let raw_obs = observed_digits.get(ds_idx)?;
                for d in 0..10usize {
                    let ch = (b'0' + d as u8) as char;
                    let g = to_gid16(charmap.map(ch)?)?;
                    base[d] = g;
                    obs[d] = u32_to_gid16(raw_obs[d])?;
                    push_unique(&mut union, g);
                }
                digit_slot.push(Some(ds_idx));
                cur_digit.push(base);
                obs_digits.push(obs);
                pos_glyphs.push(union);
                ds_idx += 1;
            } else {
                let base = to_gid16(charmap.map(b as char)?)?;
                digit_slot.push(None);
                pos_glyphs.push(vec![base]);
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

    pub(super) fn add_glyph_at(&mut self, pos: usize, g: GlyphId16) {
        push_unique(&mut self.pos_glyphs[pos], g);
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
    fn matches(&self, g: GlyphId16) -> bool;
}

impl GlyphMatcher for GlyphId16 {
    fn matches(&self, g: GlyphId16) -> bool {
        *self == g
    }
}

impl GlyphMatcher for CoverageTable<'_> {
    fn matches(&self, g: GlyphId16) -> bool {
        self.get(g).is_some()
    }
}

pub(super) struct ClassMatcher<'a> {
    pub(super) class_def: &'a ClassDef<'a>,
    pub(super) class: u16,
}

impl GlyphMatcher for ClassMatcher<'_> {
    fn matches(&self, g: GlyphId16) -> bool {
        self.class_def.get(g) == self.class
    }
}

/// First input glyph of a Format-2 Context/ChainingContext rule must satisfy both the outer
/// coverage table AND the rule set's class.
pub(super) struct CoveredClassMatcher<'a> {
    pub(super) coverage: &'a CoverageTable<'a>,
    pub(super) class_def: &'a ClassDef<'a>,
    pub(super) class: u16,
}

impl GlyphMatcher for CoveredClassMatcher<'_> {
    fn matches(&self, g: GlyphId16) -> bool {
        self.coverage.get(g).is_some() && self.class_def.get(g) == self.class
    }
}

fn u32_to_gid16(g: u32) -> Option<GlyphId16> {
    u16::try_from(g).ok().map(GlyphId16::new)
}

fn to_gid16(g: GlyphId) -> Option<GlyphId16> {
    u32_to_gid16(g.to_u32())
}

fn push_unique(v: &mut Vec<GlyphId16>, g: GlyphId16) {
    if !v.contains(&g) {
        v.push(g);
    }
}

