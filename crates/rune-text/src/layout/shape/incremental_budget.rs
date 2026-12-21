//! Pooled byte-budget policy for [`super::IncrementalEditCache`].
//!
//! Keeps total retained `String::len()` across the `INCR_SLOTS` slots at or below
//! [`MAX_INCR_TEXT_BYTES`] (`512 KiB`) and total retained `String::capacity()` at or below
//! [`MAX_INCR_TEXT_CAPACITY`] (`512 KiB + 1 KiB`) — the same worst-case memory as two fixed
//! `256 KiB` slots — while allowing a single field to borrow unused capacity past
//! [`INCR_SLOT_FAIR_BYTES`] without a hard cliff at `256 KiB`.
//!
//! A field borrowing past [`INCR_SLOT_FAIR_BYTES`] needs its own matching slot or a free one, and
//! yields whenever a sibling within its fair share needs the pooled space (preventing starvation
//! and ping-pong thrashing between competing fields).

#![forbid(unsafe_code)]

use crate::engine::{FamilyStack, Feature, LineHeight, SpanInput, Variation, VerticalAlign};
use crate::fonts::locale::{FontStyle, FontWeight, Language};

use super::IncrementalEditCache;

pub(super) const INCR_SLOTS: usize = 2;
/// Minimum UTF-8 byte length eligible for incremental shaping/retention (below this floor,
/// windowed shaping covers nearly the whole string and full shaping + reuse is cheaper).
pub(crate) const MIN_INCR_TEXT_BYTES: usize = 256;
/// Per-slot baseline allowance (`256 KiB`): two fields up to this size always fit together, and
/// a field borrowing above it yields to one within it when the pooled budget is exhausted.
pub(crate) const INCR_SLOT_FAIR_BYTES: usize = 256 * 1024;
/// Maximum UTF-8 byte length eligible for retention in [`IncrementalEditCache`] (`512 KiB`,
/// pooled across [`INCR_SLOTS`] active slots).
pub(crate) const MAX_INCR_TEXT_BYTES: usize = INCR_SLOTS * INCR_SLOT_FAIR_BYTES;
pub(super) const TEXT_GROWTH_HEADROOM: usize = 512;
/// Hard cap on the sum of retained `String::capacity()` across all slots (`512 KiB + 1 KiB`).
pub(super) const MAX_INCR_TEXT_CAPACITY: usize =
    INCR_SLOTS * (INCR_SLOT_FAIR_BYTES + TEXT_GROWTH_HEADROOM);
/// Unused slack above `text.len()` at which a borrowing slot shrinks back toward
/// `text.len() + TEXT_GROWTH_HEADROOM` after delete edits.
const TEXT_SHRINK_SLACK: usize = 16 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct SlotUsage {
    pub(super) len: usize,
    pub(super) cap: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct BudgetPlan {
    pub(super) target: usize,
    pub(super) drop_other: bool,
    pub(super) shrink_other: Option<usize>,
    pub(super) advance_evict: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum InsertDecision {
    Allow(BudgetPlan),
    Reject { drop_owned: Option<usize> },
}

fn fit_with_other(
    target: usize,
    other: Option<SlotUsage>,
    new_len: usize,
    advance_evict: bool,
) -> Option<BudgetPlan> {
    let Some(o) = other else {
        return Some(BudgetPlan {
            target,
            drop_other: false,
            shrink_other: None,
            advance_evict,
        });
    };
    if o.len.saturating_add(new_len) > MAX_INCR_TEXT_BYTES {
        if new_len <= INCR_SLOT_FAIR_BYTES {
            return Some(BudgetPlan {
                target,
                drop_other: true,
                shrink_other: None,
                advance_evict,
            });
        }
        return None;
    }
    let want_new = new_len + TEXT_GROWTH_HEADROOM;
    let shrink_other = if o.cap.saturating_add(want_new) > MAX_INCR_TEXT_CAPACITY {
        let ideal = o.len + TEXT_GROWTH_HEADROOM;
        (o.cap > ideal).then_some(ideal)
    } else {
        None
    };
    Some(BudgetPlan {
        target,
        drop_other: false,
        shrink_other,
        advance_evict,
    })
}

pub(super) fn plan_insert(
    slots: [Option<SlotUsage>; INCR_SLOTS],
    owned_idx: Option<usize>,
    next_evict: usize,
    new_len: usize,
) -> InsertDecision {
    if !(MIN_INCR_TEXT_BYTES..=MAX_INCR_TEXT_BYTES).contains(&new_len) {
        return InsertDecision::Reject {
            drop_owned: owned_idx,
        };
    }
    if let Some(idx) = owned_idx {
        return match fit_with_other(idx, slots[1 - idx], new_len, false) {
            Some(plan) => InsertDecision::Allow(plan),
            None => InsertDecision::Reject {
                drop_owned: Some(idx),
            },
        };
    }
    if let Some(free) = slots.iter().position(Option::is_none) {
        return match fit_with_other(free, slots[1 - free], new_len, false) {
            Some(plan) => InsertDecision::Allow(plan),
            None => InsertDecision::Reject { drop_owned: None },
        };
    }
    if new_len > INCR_SLOT_FAIR_BYTES {
        return InsertDecision::Reject { drop_owned: None };
    }
    let len0 = slots[0].map_or(0, |s| s.len);
    let len1 = slots[1].map_or(0, |s| s.len);
    let (target, advance_evict) = if len0 != len1 {
        let smaller = usize::from(len1 < len0);
        let survivor = 1 - smaller;
        let survivor_len = slots[survivor].map_or(0, |s| s.len);
        // Always evict a borrower (> fair share) before a fair-share sibling so an idle borrower
        // cannot force two alternating fair-share fields to keep evicting each other.
        if survivor_len > INCR_SLOT_FAIR_BYTES
            || survivor_len.saturating_add(new_len) > MAX_INCR_TEXT_BYTES
        {
            (survivor, false)
        } else {
            (smaller, false)
        }
    } else {
        (next_evict % INCR_SLOTS, true)
    };
    match fit_with_other(target, slots[1 - target], new_len, advance_evict) {
        Some(plan) => InsertDecision::Allow(plan),
        None => InsertDecision::Reject { drop_owned: None },
    }
}

pub(super) fn plan_update(
    slots: [Option<SlotUsage>; INCR_SLOTS],
    slot_idx: usize,
    new_len: usize,
) -> Option<BudgetPlan> {
    if !(MIN_INCR_TEXT_BYTES..=MAX_INCR_TEXT_BYTES).contains(&new_len) {
        return None;
    }
    fit_with_other(slot_idx, slots[1 - slot_idx], new_len, false)
}

/// Applies `edit_start..old_edit_end -> inserted` in `buf` without exceeding `max_cap`, returning
/// `false` if the allocator leaves `buf.capacity() > max_cap`.
pub(super) fn update_slot_text(
    buf: &mut String,
    edit_start: usize,
    old_edit_end: usize,
    inserted: &str,
    new_len: usize,
    max_cap: usize,
) -> bool {
    let want_cap = new_len.saturating_add(TEXT_GROWTH_HEADROOM).min(max_cap);
    if new_len > buf.capacity() {
        buf.reserve_exact(want_cap - buf.len());
    }
    buf.replace_range(edit_start..old_edit_end, inserted);
    let cap = buf.capacity();
    let over_borrow_slack = cap > INCR_SLOT_FAIR_BYTES + TEXT_GROWTH_HEADROOM
        && cap.saturating_sub(new_len) >= TEXT_SHRINK_SLACK;
    if cap > max_cap || over_borrow_slack {
        buf.shrink_to(want_cap);
    }
    buf.capacity() <= max_cap
}

impl IncrementalEditCache {
    fn slot_usages(&self) -> [Option<SlotUsage>; INCR_SLOTS] {
        [
            self.slots[0].as_ref().map(|s| SlotUsage {
                len: s.text.len(),
                cap: s.text.capacity(),
            }),
            self.slots[1].as_ref().map(|s| SlotUsage {
                len: s.text.len(),
                cap: s.text.capacity(),
            }),
        ]
    }

    fn apply_plan(&mut self, plan: BudgetPlan, new_len: usize) -> Option<usize> {
        let other = 1 - plan.target;
        if plan.drop_other {
            self.slots[other] = None;
        } else if let Some(cap) = plan.shrink_other
            && let Some(slot) = self.slots[other].as_mut()
            && slot.text.capacity() > cap
        {
            slot.text.shrink_to(cap);
        }
        if plan.advance_evict {
            self.next_evict = (plan.target + 1) % INCR_SLOTS;
        }
        let other_cap = self.slots[other].as_ref().map_or(0, |s| s.text.capacity());
        let avail = MAX_INCR_TEXT_CAPACITY.checked_sub(other_cap)?;
        (avail >= new_len).then_some(avail)
    }

    pub(super) fn prepare_insert(
        &mut self,
        owned_idx: Option<usize>,
        new_len: usize,
    ) -> Option<(usize, usize)> {
        match plan_insert(self.slot_usages(), owned_idx, self.next_evict, new_len) {
            InsertDecision::Allow(plan) => match self.apply_plan(plan, new_len) {
                Some(avail) => Some((plan.target, avail)),
                None => {
                    if owned_idx == Some(plan.target) {
                        self.slots[plan.target] = None;
                    }
                    self.sync_gauge();
                    None
                }
            },
            InsertDecision::Reject { drop_owned } => {
                if let Some(idx) = drop_owned {
                    self.slots[idx] = None;
                    self.sync_gauge();
                }
                None
            }
        }
    }

    pub(super) fn prepare_update(&mut self, slot_idx: usize, new_len: usize) -> Option<usize> {
        let Some(plan) = plan_update(self.slot_usages(), slot_idx, new_len) else {
            self.slots[slot_idx] = None;
            return None;
        };
        let avail = self.apply_plan(plan, new_len);
        if avail.is_none() {
            self.slots[slot_idx] = None;
        }
        avail
    }

    /// Drops any slot owned by `model_id` or `prev_layout_id` and refreshes `rune.text.caches`.
    pub(super) fn release_owned(
        &mut self,
        model_id: Option<u64>,
        prev_layout_id: Option<super::LayoutId>,
    ) {
        if model_id.is_none() && prev_layout_id.is_none() {
            return;
        }
        let mut dropped = false;
        for slot in &mut self.slots {
            if slot.as_ref().is_some_and(|sl| {
                (model_id.is_some() && sl.model_id == model_id)
                    || prev_layout_id.is_some_and(|id| sl.layout_id == id)
            }) {
                *slot = None;
                dropped = true;
            }
        }
        if dropped {
            self.sync_gauge();
        }
    }
}

/// Owned snapshot of the verified default [`SpanInput`] (including macOS AAT `trak` spacing +
/// `liga`/`clig` features, Windows `synthetic_bold::ADVANCE` + weight/optical overrides, and
/// variations) stored inside an [`IncrementalSlot`](super::IncrementalSlot).
pub(crate) struct OwnedDefaultSpan {
    pub(crate) families: FamilyStack,
    pub(crate) font_size: f32,
    pub(crate) weight: FontWeight,
    pub(crate) font_style: FontStyle,
    pub(crate) line_height: LineHeight,
    pub(crate) vertical_align: VerticalAlign,
    pub(crate) letter_spacing: f32,
    pub(crate) synth_bold: bool,
    pub(crate) locale: Option<Language>,
    pub(crate) features: Box<[Feature]>,
    pub(crate) variations: Box<[Variation]>,
    pub(crate) overflow_wrap: bool,
    pub(crate) default_style_index: u32,
    pub(crate) ascii_font_hint: Option<crate::engine::shaper::AsciiFontHint>,
}

impl OwnedDefaultSpan {
    pub(crate) fn from_span_input(
        span: &SpanInput<'_>,
        default_style_index: u32,
        ascii_font_hint: Option<crate::engine::shaper::AsciiFontHint>,
    ) -> Self {
        Self {
            families: span.families.clone(),
            font_size: span.font_size,
            weight: span.weight,
            font_style: span.font_style,
            line_height: span.line_height,
            vertical_align: span.vertical_align,
            letter_spacing: span.letter_spacing,
            synth_bold: span.synth_bold,
            locale: span.locale,
            features: if span.features.is_empty() { Box::default() } else { Box::from(span.features) },
            variations: if span.variations.is_empty() { Box::default() } else { Box::from(span.variations) },
            overflow_wrap: span.overflow_wrap,
            default_style_index,
            ascii_font_hint,
        }
    }

    pub(super) fn as_span_input(&self) -> SpanInput<'_> {
        let mut s = SpanInput::plain(self.families.clone(), self.font_size);
        s.weight = self.weight;
        s.font_style = self.font_style;
        s.line_height = self.line_height;
        s.vertical_align = self.vertical_align;
        s.letter_spacing = self.letter_spacing;
        s.synth_bold = self.synth_bold;
        s.locale = self.locale;
        s.features = &self.features;
        s.variations = &self.variations;
        s.overflow_wrap = self.overflow_wrap;
        s
    }

    pub(super) fn heap_bytes(&self) -> usize {
        let fam_bytes = match &self.families {
            FamilyStack::Inline { .. } => 0,
            FamilyStack::Heap { items, .. } => items.capacity() * std::mem::size_of::<crate::FamilyId>(),
            FamilyStack::Shared { items, .. } => items.len() * std::mem::size_of::<crate::FamilyId>(),
        };
        fam_bytes + std::mem::size_of_val(&*self.features) + std::mem::size_of_val(&*self.variations)
    }
}
