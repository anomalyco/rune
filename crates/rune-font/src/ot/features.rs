//! Ranged OpenType feature descriptors, per-glyph feature mask assignment, and automatic `U+2044`
//! fraction-slash masking.

use alloc::vec::Vec;
use core::ops::{Bound, RangeBounds};

use rune_unicode::GeneralCategory;

use crate::be::{Tag, tags, try_reserve};
use crate::error::FontError;
use crate::ot::layout::{GlyphInfo, resolve_feature_value};
use crate::ot::shape::FeatureSetting;

pub(crate) const TAG_LTRA: Tag = Tag::new(*b"ltra");
pub(crate) const TAG_LTRM: Tag = Tag::new(*b"ltrm");
pub(crate) const TAG_RAND: Tag = Tag::new(*b"rand");
pub(crate) const TAG_RVRN: Tag = Tag::new(*b"rvrn");
pub(crate) const TAG_FRAC: Tag = Tag::new(*b"frac");
pub(crate) const TAG_NUMR: Tag = Tag::new(*b"numr");
pub(crate) const TAG_DNOM: Tag = Tag::new(*b"dnom");
#[cfg(feature = "aat")]
pub(crate) const TAG_TRAK: Tag = Tag::new(*b"trak");

pub(crate) const MASK_FRAC: u64 = 1 << 0;
pub(crate) const MASK_NUMR: u64 = 1 << 1;
pub(crate) const MASK_DNOM: u64 = 1 << 2;
pub(crate) const MASK_FRAC_ALL: u64 = MASK_FRAC | MASK_NUMR | MASK_DNOM;
const FIRST_DYNAMIC_BIT: u32 = 3;
const MAX_DYNAMIC_BITS: u32 = 64;

/// Ranged OpenType feature setting spanning caller-assigned clusters `start..end`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Feature {
    /// Four-byte OpenType feature tag (e.g. `Tag::new(*b"liga")`).
    pub tag: Tag,
    /// `0` disables the feature; `1` enables it; values `>= 1` select 1-based alternates.
    pub value: u32,
    /// Inclusive lower cluster bound (`0` for global features).
    pub start: usize,
    /// Exclusive upper cluster bound (`usize::MAX` for global features).
    pub end: usize,
}

impl Feature {
    /// Creates a global feature covering the full cluster range `0..usize::MAX`.
    #[inline]
    pub const fn new(tag: Tag, value: u32) -> Self {
        Self {
            tag,
            value,
            start: 0,
            end: usize::MAX,
        }
    }

    /// Creates a feature restricted to clusters in `start..end`.
    #[inline]
    pub const fn with_range(tag: Tag, value: u32, start: usize, end: usize) -> Self {
        Self {
            tag,
            value,
            start,
            end,
        }
    }

    /// Creates a feature spanning an arbitrary Rust range expression (e.g. `..`, `2..5`, `..=4`).
    #[inline]
    pub fn from_range(tag: Tag, value: u32, range: impl RangeBounds<usize>) -> Self {
        let start = match range.start_bound() {
            Bound::Included(&n) => n,
            Bound::Excluded(&n) => n.saturating_add(1),
            Bound::Unbounded => 0,
        };
        let end = match range.end_bound() {
            Bound::Included(&n) => n.saturating_add(1),
            Bound::Excluded(&n) => n,
            Bound::Unbounded => usize::MAX,
        };
        Self {
            tag,
            value,
            start,
            end,
        }
    }

    /// Enables `tag` globally (`value = 1`).
    #[inline]
    pub const fn on(tag: Tag) -> Self {
        Self::new(tag, 1)
    }

    /// Disables `tag` globally (`value = 0`).
    #[inline]
    pub const fn off(tag: Tag) -> Self {
        Self::new(tag, 0)
    }

    /// Returns `true` when this feature spans the full `0..usize::MAX` range.
    #[inline]
    pub const fn is_global(&self) -> bool {
        self.start == 0 && self.end == usize::MAX
    }

    /// Returns `true` when `cluster` lies within this feature's range.
    #[inline]
    pub const fn contains_cluster(&self, cluster: usize) -> bool {
        self.is_global() || (self.start <= cluster && cluster < self.end)
    }

    /// Drops the cluster range, yielding an unconditional [`FeatureSetting`].
    #[inline]
    pub const fn to_setting(self) -> FeatureSetting {
        FeatureSetting::new(self.tag, self.value)
    }
}

impl From<FeatureSetting> for Feature {
    #[inline]
    fn from(setting: FeatureSetting) -> Self {
        Self::new(setting.tag, setting.value)
    }
}

/// Allocated per-glyph mask bit for a single `(tag, value)` pair used by a ranged feature.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RangedSlot {
    pub tag: Tag,
    pub value: u32,
    pub bit: u64,
}

/// Compiled ranged-feature bit assignment plus automatic `U+2044` fraction flag.
#[derive(Clone, Debug, Default)]
pub(crate) struct RangedPlan {
    pub slots: Vec<RangedSlot>,
    pub ranged_tags: Vec<Tag>,
    pub auto_frac: bool,
}

impl RangedPlan {
    /// Builds ranged-feature bit masks for `features` and decides whether automatic `U+2044`
    /// `frac`/`numr`/`dnom` masking is active.
    pub fn build(
        features: &[Feature],
        is_rtl: bool,
        enable_auto_frac: bool,
    ) -> Result<Self, FontError> {
        let mut ranged_tags: Vec<Tag> = Vec::new();
        for f in features {
            if !f.is_global() && !ranged_tags.contains(&f.tag) {
                try_reserve(&mut ranged_tags, 1)?;
                ranged_tags.push(f.tag);
            }
        }
        let mut slots: Vec<RangedSlot> = Vec::new();
        let mut next_bit = FIRST_DYNAMIC_BIT;
        for &tag in &ranged_tags {
            let mut add_value = |val: u32| -> Result<(), FontError> {
                if val == 0 || next_bit >= MAX_DYNAMIC_BITS {
                    return Ok(());
                }
                if slots.iter().any(|s| s.tag == tag && s.value == val) {
                    return Ok(());
                }
                try_reserve(&mut slots, 1)?;
                slots.push(RangedSlot {
                    tag,
                    value: val,
                    bit: 1u64 << next_bit,
                });
                next_bit += 1;
                Ok(())
            };
            add_value(resolve_feature_value(tag, false, is_rtl, &[]))?;
            for f in features {
                if f.tag == tag {
                    add_value(f.value)?;
                }
            }
        }
        let explicit_frac = features
            .iter()
            .any(|f| matches!(f.tag, TAG_FRAC | TAG_NUMR | TAG_DNOM));
        Ok(Self {
            slots,
            ranged_tags,
            auto_frac: enable_auto_frac && !explicit_frac,
        })
    }

    #[inline]
    pub fn is_ranged_tag(&self, tag: Tag) -> bool {
        self.ranged_tags.contains(&tag)
    }

    #[inline]
    pub fn has_ranged(&self) -> bool {
        !self.ranged_tags.is_empty()
    }

    /// Returns the reserved fraction mask bit for `tag` when automatic `U+2044` masking is on.
    #[inline]
    pub const fn auto_frac_mask(&self, tag: Tag) -> u64 {
        if !self.auto_frac {
            return 0;
        }
        if tag.to_u32() == TAG_FRAC.to_u32() {
            MASK_FRAC
        } else if tag.to_u32() == TAG_NUMR.to_u32() {
            MASK_NUMR
        } else if tag.to_u32() == TAG_DNOM.to_u32() {
            MASK_DNOM
        } else {
            0
        }
    }

    /// Invokes `emit(value, feat_mask)` for every active `(value, mask)` variant of `tag`.
    pub fn for_each_mode(
        &self,
        tag: Tag,
        required: bool,
        is_rtl: bool,
        features: &[FeatureSetting],
        mut emit: impl FnMut(u32, u64) -> Result<(), FontError>,
    ) -> Result<(), FontError> {
        if self.is_ranged_tag(tag) {
            for slot in &self.slots {
                if slot.tag == tag {
                    emit(slot.value, slot.bit)?;
                }
            }
            return Ok(());
        }
        let frac_mask = self.auto_frac_mask(tag);
        if frac_mask != 0 {
            return emit(1, frac_mask);
        }
        let value = resolve_feature_value(tag, required, is_rtl, features);
        if value != 0 {
            emit(value, 0)?;
        }
        Ok(())
    }

    /// Returns `true` when every non-global entry in `features` already has its `(tag, value)`
    /// slot recorded in this plan and no extra ranged tags exist.
    pub fn covers_ranged(&self, features: &[Feature]) -> bool {
        let mut count = 0usize;
        for f in features {
            if !f.is_global() {
                if !self.is_ranged_tag(f.tag) {
                    return false;
                }
                if f.value != 0
                    && !self
                        .slots
                        .iter()
                        .any(|s| s.tag == f.tag && s.value == f.value)
                {
                    return false;
                }
            } else if self.is_ranged_tag(f.tag)
                && f.value != 0
                && !self
                    .slots
                    .iter()
                    .any(|s| s.tag == f.tag && s.value == f.value)
            {
                return false;
            }
        }
        for &tag in &self.ranged_tags {
            if features.iter().any(|f| f.tag == tag && !f.is_global()) {
                count += 1;
            }
        }
        count == self.ranged_tags.len()
    }

    /// Applies ranged-feature and `U+2044` fraction bits to `glyphs`, returning `true` when at
    /// least one fraction slash received fraction masks.
    ///
    /// `target_rtl` selects default directional feature values (`ltra`/`ltrm` vs `rtla`/`rtlm`,
    /// matching [`RangedPlan::build`]), while `shaping_rtl` selects `numr`/`dnom` fraction-slash
    /// ordering in the active shaping direction (matching HarfRust `setup_masks_fraction`).
    pub fn apply_masks(
        &self,
        glyphs: &mut [GlyphInfo],
        features: &[Feature],
        target_rtl: bool,
        shaping_rtl: bool,
    ) -> bool {
        for g in glyphs.iter_mut() {
            g.feat_mask = 0;
        }
        if !self.ranged_tags.is_empty() {
            for &tag in &self.ranged_tags {
                let base_val = resolve_feature_value(tag, false, target_rtl, &[]);
                for g in glyphs.iter_mut() {
                    let cluster = g.cluster as usize;
                    let mut val = base_val;
                    for f in features {
                        if f.tag == tag && f.contains_cluster(cluster) {
                            val = f.value;
                        }
                    }
                    if val != 0
                        && let Some(slot) =
                            self.slots.iter().find(|s| s.tag == tag && s.value == val)
                    {
                        g.feat_mask |= slot.bit;
                    }
                }
            }
        }
        if self.auto_frac {
            apply_fraction_masks(glyphs, shaping_rtl)
        } else {
            false
        }
    }
}

/// Returns `true` when the last-occurrence-ordered global feature settings in `features` match
/// `stored` without heap allocation, preserving relative order across tags (required for mutually
/// exclusive AAT selectors such as `tnum` vs `pnum`).
pub(crate) fn globals_match(stored: &[FeatureSetting], features: &[Feature]) -> bool {
    let stored_eff = stored.iter().enumerate().filter_map(|(i, s)| {
        (!stored[i + 1..].iter().any(|later| later.tag == s.tag)).then_some((s.tag, s.value))
    });
    let feat_eff = features.iter().enumerate().filter_map(|(i, f)| {
        (f.is_global()
            && !features[i + 1..]
                .iter()
                .any(|later| later.is_global() && later.tag == f.tag))
        .then_some((f.tag, f.value))
    });
    stored_eff.eq(feat_eff)
}

/// Returns `true` when `tag` is enabled at `cluster` given default/global state `base`.
#[inline]
pub(crate) fn is_tag_enabled_at(
    base: bool,
    tag: Tag,
    features: &[Feature],
    cluster: usize,
) -> bool {
    features
        .iter()
        .rev()
        .find(|f| f.tag == tag && f.contains_cluster(cluster))
        .map_or(base, |f| f.value != 0)
}

/// Returns `true` when AAT `trak` is enabled at `cluster`.
#[cfg(feature = "aat")]
#[inline]
pub(crate) fn is_trak_enabled_at(base: bool, features: &[Feature], cluster: usize) -> bool {
    is_tag_enabled_at(base, TAG_TRAK, features, cluster)
}

/// Returns `true` when `kern` is enabled at `cluster`.
#[inline]
pub(crate) fn is_kern_enabled_at(base: bool, features: &[Feature], cluster: usize) -> bool {
    is_tag_enabled_at(base, tags::KERN, features, cluster)
}

/// Marks decimal digits flanking `U+2044` (FRACTION SLASH) on both sides with `numr`/`dnom`/`frac`
/// masks, swapping `numr` and `dnom` for backward/RTL runs (matching HarfBuzz).
pub(crate) fn apply_fraction_masks(glyphs: &mut [GlyphInfo], is_rtl: bool) -> bool {
    let (pre_mask, post_mask) = if is_rtl {
        (MASK_DNOM | MASK_FRAC, MASK_NUMR | MASK_FRAC)
    } else {
        (MASK_NUMR | MASK_FRAC, MASK_DNOM | MASK_FRAC)
    };
    let mut found = false;
    let n = glyphs.len();
    for i in 0..n {
        if glyphs[i].codepoint != '\u{2044}' {
            continue;
        }
        let mut start = i;
        while start > 0 && is_decimal_number(glyphs[start - 1].codepoint) {
            start -= 1;
        }
        let mut end = i + 1;
        while end < n && is_decimal_number(glyphs[end].codepoint) {
            end += 1;
        }
        if start == i || end == i + 1 {
            continue;
        }
        for g in &mut glyphs[start..i] {
            g.feat_mask |= pre_mask;
        }
        glyphs[i].feat_mask |= MASK_FRAC;
        for g in &mut glyphs[i + 1..end] {
            g.feat_mask |= post_mask;
        }
        found = true;
    }
    found
}

#[inline]
const fn is_decimal_number(ch: char) -> bool {
    matches!(
        rune_unicode::general_category(ch),
        GeneralCategory::DecimalNumber
    )
}
