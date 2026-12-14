//! Short-lived per-[`Damage`] scroll-hint continuity and pre/post-diff scroll planning helpers so
//! `Damage::plan_inline_inner` preserves hinted `ScrollBlit` fast acceptance and previous-frame
//! delta seeding when `st.scrolling()` transiently clears mid-glide.

use std::cell::RefCell;

use super::super::{
    DirtyAtlasRect, InlineArea, Instance, area_u64, images, occlude, scroll, trim,
};

/// Consecutive non-scroll frames before scroll-hint continuity expires.
const CONTINUITY_TTL: u8 = 3;
/// Number of tracked `Damage` instances in the thread-local ring (zero heap allocations).
const SLOTS: usize = 4;

#[derive(Clone, Copy, Default)]
struct Slot {
    damage_addr: usize,
    swap: u64,
    size: (u32, u32),
    last_delta: (i32, i32),
    remaining: u8,
}

thread_local! {
    static RING: RefCell<[Slot; SLOTS]> = const {
        RefCell::new([Slot {
            damage_addr: 0,
            swap: 0,
            size: (0, 0),
            last_delta: (0, 0),
            remaining: 0,
        }; SLOTS])
    };
}

/// Active scroll continuity snapshot for one `Damage` instance on `(swap, size)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ActiveScrollHint {
    pub(super) last_delta: Option<(i32, i32)>,
}

/// Returns active scroll continuity for `(damage_addr, swap, size)`, if still live.
#[inline]
pub(super) fn peek(damage_addr: usize, swap: u64, size: (u32, u32)) -> Option<ActiveScrollHint> {
    RING.with(|ring| {
        let slots = ring.borrow();
        slots.iter().find_map(|s| {
            (s.remaining > 0 && s.damage_addr == damage_addr && s.swap == swap && s.size == size)
                .then_some(ActiveScrollHint {
                    last_delta: (s.last_delta != (0, 0)).then_some(s.last_delta),
                })
        })
    })
}

/// Records an active scroll frame (`ScrollBlit` or `scrolling_hint == true`) for `damage_addr`.
#[inline]
pub(super) fn note_scroll(
    damage_addr: usize,
    swap: u64,
    size: (u32, u32),
    delta: (i32, i32),
) {
    RING.with(|ring| {
        let mut slots = ring.borrow_mut();
        if let Some(s) = slots.iter_mut().find(|s| s.damage_addr == damage_addr) {
            let same_surface = s.swap == swap && s.size == size;
            s.swap = swap;
            s.size = size;
            if delta != (0, 0) {
                s.last_delta = delta;
            } else if !same_surface {
                s.last_delta = (0, 0);
            }
            s.remaining = CONTINUITY_TTL;
            return;
        }
        let next = Slot {
            damage_addr,
            swap,
            size,
            last_delta: delta,
            remaining: CONTINUITY_TTL,
        };
        if let Some(empty) = slots.iter_mut().find(|s| s.remaining == 0) {
            *empty = next;
        } else {
            slots.rotate_right(1);
            slots[0] = next;
        }
    });
}

/// Decays scroll continuity after a non-scroll frame without `scrolling_hint`.
#[inline]
pub(super) fn note_non_scroll(damage_addr: usize, swap: u64, size: (u32, u32)) {
    RING.with(|ring| {
        let mut slots = ring.borrow_mut();
        for s in slots.iter_mut() {
            if s.damage_addr == damage_addr {
                if s.swap != swap || s.size != size || s.remaining <= 1 {
                    *s = Slot::default();
                } else {
                    s.remaining -= 1;
                }
            }
        }
    });
}

/// Clears any continuity state associated with `damage_addr` (new swapchain, resize, or reset).
#[inline]
pub(super) fn clear(damage_addr: usize) {
    RING.with(|ring| {
        let mut slots = ring.borrow_mut();
        for s in slots.iter_mut() {
            if s.damage_addr == damage_addr {
                *s = Slot::default();
            }
        }
    });
}

/// Rejects a `ScrollBlit` whose redraw strip area is not strictly smaller than `InlineArea::Rects`
/// (e.g., when a static opaque overlay already narrows partial damage more tightly than scrolling).
#[inline]
pub(super) fn scroll_beats_area(
    now: &InlineArea,
    sp: &scroll::ScrollPlan,
    size: (u32, u32),
) -> bool {
    if !scroll::prefer_scroll_over_area(now, sp, size) {
        return false;
    }
    match now {
        InlineArea::All | InlineArea::Many => true,
        InlineArea::Rects(existing) => {
            let existing_area: u64 = existing.iter().map(|&r| area_u64(r)).sum();
            let sp_dirty_area: u64 = sp
                .draw
                .iter()
                .map(|&[_, _, w, h]| u64::from(w).saturating_mul(u64::from(h)))
                .sum();
            sp_dirty_area < existing_area
        }
    }
}

/// Outcome of the pre-diff hinted scroll probe.
pub(super) enum PreplanScroll {
    None,
    /// Provably cheaper than partial damage with zero suffix occluders: return immediately.
    FastAccept(scroll::ScrollPlan, Option<usize>),
    /// Valid scroll plan saved to compare against `classify_changed_from_inline` if needed.
    Deferred(scroll::ScrollPlan, Option<usize>),
}

#[inline]
pub(super) fn scroll_image_damage_slice(
    dmg: &images::ImageDamage,
) -> Option<(&[[u32; 4]], Option<usize>)> {
    match dmg {
        images::ImageDamage::Whole => None,
        images::ImageDamage::None => Some((&[], None)),
        images::ImageDamage::Rects { rects, first_idx } => Some((rects.as_slice(), Some(*first_idx))),
    }
}

/// Attempts the pre-diff hinted `ScrollBlit` probe using fast delta detection or previous-frame
/// scroll continuity (`prev_delta`), caching `ImageDamage` across subsequent damage stages.
#[allow(clippy::too_many_arguments)]
pub(super) fn try_preplan_scroll(
    last: &[Instance],
    instances: &[Instance],
    dirty_images: &[DirtyAtlasRect],
    size: (u32, u32),
    skip_prefix: usize,
    prev_delta: Option<(i32, i32)>,
    effective_scrolling_hint: bool,
    image_damage_cache: &mut Option<images::ImageDamage>,
    clip_stack: &mut Vec<[u32; 4]>,
    suffix_occluders: &mut Vec<[u32; 4]>,
    scroll_scratch: &mut scroll::ScrollScratch,
) -> PreplanScroll {
    let (start, end) = trim::trim_common_edges(last, instances, skip_prefix);
    if last.len() - start - end < 64 || instances.len() - start - end < 64 {
        return PreplanScroll::None;
    }
    let Some((hdx, hdy)) =
        scroll::detect_fast_scroll_delta(last, instances, start, end, size).or(prev_delta)
    else {
        return PreplanScroll::None;
    };
    let dmg = super::cached_image_damage(
        image_damage_cache,
        instances,
        dirty_images,
        size,
        clip_stack,
    );
    let Some((extra_dirty, img_first_idx)) = scroll_image_damage_slice(dmg) else {
        return PreplanScroll::None;
    };
    let Some(sp) = scroll::plan_scroll_hinted(
        last,
        instances,
        start,
        end,
        hdx,
        hdy,
        size,
        extra_dirty,
        scroll_scratch,
    ) else {
        return PreplanScroll::None;
    };
    let suffix_occluded = if end > 0 {
        occlude::collect_suffix_occluders(last, instances, start, end, size, suffix_occluders);
        !suffix_occluders.is_empty()
    } else {
        false
    };
    if !suffix_occluded
        && scroll::should_fast_accept_scroll(
            &sp,
            &instances[start..instances.len() - end],
            hdx,
            hdy,
            size,
            effective_scrolling_hint,
        )
    {
        PreplanScroll::FastAccept(sp, img_first_idx)
    } else {
        PreplanScroll::Deferred(sp, img_first_idx)
    }
}

/// Evaluates post-diff scroll planning (reusing `preplanned_scroll` or seeding `scroll::plan_scroll`
/// with `prev_delta` before falling back to `vote_axis`).
#[allow(clippy::too_many_arguments)]
pub(super) fn try_postplan_scroll(
    preplanned: Option<(scroll::ScrollPlan, Option<usize>)>,
    now: &InlineArea,
    last: &[Instance],
    instances: &[Instance],
    dirty_images: &[DirtyAtlasRect],
    size: (u32, u32),
    skip_prefix: usize,
    prev_delta: Option<(i32, i32)>,
    image_damage_cache: &mut Option<images::ImageDamage>,
    clip_stack: &mut Vec<[u32; 4]>,
    scroll_scratch: &mut scroll::ScrollScratch,
) -> Option<(scroll::ScrollPlan, Option<usize>)> {
    if let Some((sp, img_first_idx)) = preplanned {
        return scroll_beats_area(now, &sp, size).then_some((sp, img_first_idx));
    }
    let dmg = super::cached_image_damage(
        image_damage_cache,
        instances,
        dirty_images,
        size,
        clip_stack,
    );
    let (extra_dirty, img_first_idx) = scroll_image_damage_slice(dmg)?;
    let sp = scroll::plan_scroll(
        last,
        instances,
        size,
        extra_dirty,
        skip_prefix,
        prev_delta,
        scroll_scratch,
    )?;
    scroll_beats_area(now, &sp, size).then_some((sp, img_first_idx))
}