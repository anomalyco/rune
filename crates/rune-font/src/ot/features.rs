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
const MAX_INLINE_TAGS: usize = u64::BITS as usize;
const MONOTONIC_SCAN_THRESHOLD: usize = 8;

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

/// Sorted per-tag slice bounds into [`RangedPlan::slots`] and combined clear mask.
///
/// `slots.len()` is capped at `MAX_DYNAMIC_BITS - FIRST_DYNAMIC_BITS` (61), so `u8` offsets cover
/// every possible slot index while handling `ranged_tags.len() > 64` without losing tail slots.
#[derive(Clone, Copy, Debug)]
struct RangedTagMeta {
    clear_mask: u64,
    tag: Tag,
    slot_start: u8,
    slot_end: u8,
}

#[derive(Clone, Copy)]
enum ClusterOrder {
    Ascending,
    Descending,
    Unsorted,
}

/// Compiled ranged-feature bit assignment plus automatic `U+2044` fraction flag.
#[derive(Clone, Debug, Default)]
pub(crate) struct RangedPlan {
    pub slots: Vec<RangedSlot>,
    pub ranged_tags: Vec<Tag>,
    pub auto_frac: bool,
    tag_meta: Vec<RangedTagMeta>,
    default_mask_ltr: u64,
    default_mask_rtl: u64,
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
        let mut tag_meta: Vec<RangedTagMeta> = Vec::new();
        try_reserve(&mut tag_meta, ranged_tags.len())?;
        let mut next_bit = FIRST_DYNAMIC_BIT;
        let mut default_mask_ltr = 0u64;
        let mut default_mask_rtl = 0u64;
        for &tag in &ranged_tags {
            let slot_start_idx = slots.len();
            let slot_start = u8::try_from(slot_start_idx).map_err(|_| FontError::Overflow)?;
            let mut clear_mask = 0u64;
            let mut add_value = |val: u32| -> Result<(), FontError> {
                if val == 0 || next_bit >= MAX_DYNAMIC_BITS {
                    return Ok(());
                }
                if slots[slot_start_idx..].iter().any(|s| s.value == val) {
                    return Ok(());
                }
                try_reserve(&mut slots, 1)?;
                let bit = 1u64 << next_bit;
                slots.push(RangedSlot {
                    tag,
                    value: val,
                    bit,
                });
                clear_mask |= bit;
                next_bit += 1;
                Ok(())
            };
            add_value(resolve_feature_value(tag, false, is_rtl, &[]))?;
            for f in features {
                if f.tag == tag {
                    add_value(f.value)?;
                }
            }
            let slot_end_idx = slots.len();
            let slot_end = u8::try_from(slot_end_idx).map_err(|_| FontError::Overflow)?;
            let group = &slots[slot_start_idx..slot_end_idx];
            if !group.is_empty() {
                let ltr_val = resolve_feature_value(tag, false, false, &[]);
                if ltr_val != 0
                    && let Some(slot) = group.iter().find(|s| s.value == ltr_val)
                {
                    default_mask_ltr |= slot.bit;
                }
                let rtl_val = resolve_feature_value(tag, false, true, &[]);
                if rtl_val != 0
                    && let Some(slot) = group.iter().find(|s| s.value == rtl_val)
                {
                    default_mask_rtl |= slot.bit;
                }
            }
            tag_meta.push(RangedTagMeta {
                clear_mask,
                tag,
                slot_start,
                slot_end,
            });
        }
        if !tag_meta.is_sorted_by_key(|m| m.tag) {
            tag_meta.sort_unstable_by_key(|m| m.tag);
        }
        let explicit_frac = features
            .iter()
            .any(|f| matches!(f.tag, TAG_FRAC | TAG_NUMR | TAG_DNOM));
        Ok(Self {
            slots,
            ranged_tags,
            auto_frac: enable_auto_frac && !explicit_frac,
            tag_meta,
            default_mask_ltr,
            default_mask_rtl,
        })
    }

    #[inline]
    fn find_tag_index(&self, tag: Tag) -> Option<(usize, RangedTagMeta)> {
        let idx = self.tag_meta.binary_search_by_key(&tag, |m| m.tag).ok()?;
        Some((idx, self.tag_meta[idx]))
    }

    #[inline]
    fn tag_slots(&self, meta: RangedTagMeta) -> &[RangedSlot] {
        &self.slots[meta.slot_start as usize..meta.slot_end as usize]
    }

    #[inline]
    fn slot_bit(&self, meta: RangedTagMeta, value: u32) -> u64 {
        if value == 0 || meta.clear_mask == 0 {
            return 0;
        }
        self.tag_slots(meta)
            .iter()
            .find(|s| s.value == value)
            .map_or(0, |s| s.bit)
    }

    #[inline]
    pub fn is_ranged_tag(&self, tag: Tag) -> bool {
        self.find_tag_index(tag).is_some()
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
        if let Some((_, meta)) = self.find_tag_index(tag) {
            for slot in self.tag_slots(meta) {
                emit(slot.value, slot.bit)?;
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
        let mut seen = 0u64;
        for f in features {
            if let Some((mi, meta)) = self.find_tag_index(f.tag) {
                if !f.is_global() && mi < MAX_INLINE_TAGS {
                    seen |= 1u64 << mi;
                }
                if f.value != 0 && self.slot_bit(meta, f.value) == 0 {
                    return false;
                }
            } else if !f.is_global() {
                return false;
            }
        }
        if self.tag_meta.len() <= MAX_INLINE_TAGS {
            seen.count_ones() as usize == self.tag_meta.len()
        } else {
            seen == u64::MAX
                && self.tag_meta[MAX_INLINE_TAGS..]
                    .iter()
                    .all(|m| features.iter().any(|f| !f.is_global() && f.tag == m.tag))
        }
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
        if glyphs.is_empty() {
            return false;
        }
        let mut base_mask = if target_rtl {
            self.default_mask_rtl
        } else {
            self.default_mask_ltr
        };
        if self.slots.is_empty() || features.is_empty() {
            for g in glyphs.iter_mut() {
                g.feat_mask = base_mask;
            }
            return self.auto_frac && apply_fraction_masks(glyphs, shaping_rtl);
        }
        // Track the 1-based index of the last global override per inline tag so earlier global and
        // ranged entries for that tag fold into the single initial `base_mask` fill.
        let mut last_global = [0usize; MAX_INLINE_TAGS];
        let mut has_remaining = false;
        for (i, f) in features.iter().enumerate() {
            let Some((mi, meta)) = self.find_tag_index(f.tag) else {
                continue;
            };
            if meta.clear_mask == 0 {
                continue;
            }
            if f.is_global() && mi < MAX_INLINE_TAGS {
                last_global[mi] = i + 1;
                base_mask = (base_mask & !meta.clear_mask) | self.slot_bit(meta, f.value);
            } else if f.is_global() || f.start < f.end {
                has_remaining = true;
            }
        }
        for g in glyphs.iter_mut() {
            g.feat_mask = base_mask;
        }
        if has_remaining {
            let mut order: Option<ClusterOrder> = None;
            for (i, f) in features.iter().enumerate() {
                if !f.is_global() && f.start >= f.end {
                    continue;
                }
                let Some((mi, meta)) = self.find_tag_index(f.tag) else {
                    continue;
                };
                if meta.clear_mask == 0 {
                    continue;
                }
                if mi < MAX_INLINE_TAGS && (f.is_global() || i < last_global[mi]) {
                    continue;
                }
                let keep = !meta.clear_mask;
                let set_bit = self.slot_bit(meta, f.value);
                if f.is_global() {
                    for g in glyphs.iter_mut() {
                        g.feat_mask = (g.feat_mask & keep) | set_bit;
                    }
                    continue;
                }
                let cluster_order = *order.get_or_insert_with(|| classify_clusters(glyphs));
                apply_feature_range(glyphs, cluster_order, f.start, f.end, keep, set_bit);
            }
        }
        self.auto_frac && apply_fraction_masks(glyphs, shaping_rtl)
    }
}

#[inline]
fn classify_clusters(glyphs: &[GlyphInfo]) -> ClusterOrder {
    if glyphs.len() <= MONOTONIC_SCAN_THRESHOLD {
        return ClusterOrder::Unsorted;
    }
    if glyphs.is_sorted_by_key(|g| g.cluster) {
        ClusterOrder::Ascending
    } else if glyphs.is_sorted_by(|a, b| a.cluster >= b.cluster) {
        ClusterOrder::Descending
    } else {
        ClusterOrder::Unsorted
    }
}

#[inline]
fn apply_feature_range(
    glyphs: &mut [GlyphInfo],
    order: ClusterOrder,
    start: usize,
    end: usize,
    keep: u64,
    set_bit: u64,
) {
    let slice = match order {
        ClusterOrder::Ascending => {
            let lo = glyphs.partition_point(|g| (g.cluster as usize) < start);
            let hi = lo + glyphs[lo..].partition_point(|g| (g.cluster as usize) < end);
            &mut glyphs[lo..hi]
        }
        ClusterOrder::Descending => {
            let lo = glyphs.partition_point(|g| (g.cluster as usize) >= end);
            let hi = lo + glyphs[lo..].partition_point(|g| (g.cluster as usize) >= start);
            &mut glyphs[lo..hi]
        }
        ClusterOrder::Unsorted => {
            for g in glyphs.iter_mut() {
                let cluster = g.cluster as usize;
                if start <= cluster && cluster < end {
                    g.feat_mask = (g.feat_mask & keep) | set_bit;
                }
            }
            return;
        }
    };
    for g in slice {
        g.feat_mask = (g.feat_mask & keep) | set_bit;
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
