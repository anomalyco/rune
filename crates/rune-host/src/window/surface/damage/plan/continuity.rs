//! Per-[`Damage`] scroll-hint continuity state machine and pre/post-diff scroll planning helpers
//! so `Damage::plan_inline_inner` preserves hinted `ScrollBlit` fast acceptance and previous-frame
//! delta seeding when `st.scrolling()` transiently clears mid-glide.

use super::super::{
    Damage, DirtyAtlasRect, GlyphAtlas, InlineArea, InlineImagePlan, InlinePlan, Instance, Shape,
    area_u64, images, occlude, scroll,
};

/// Consecutive localized non-scroll partial frames before scroll-hint continuity expires.
const CONTINUITY_TTL: u8 = 3;

/// Active scroll continuity snapshot for one `Damage` instance on `(swap, size)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct ActiveScrollHint {
    #[doc(hidden)] pub last_delta: Option<(i32, i32)>,
}

/// Explicit per-[`Damage`] scroll-hint continuity state machine stored directly on `Damage`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum ScrollContinuity {
    #[default]
    Idle,
    Active {
        swap: u64,
        size: (u32, u32),
        last_delta: (i32, i32),
        remaining: u8,
    },
}

impl ScrollContinuity {
    /// Returns active scroll continuity for `(swap, size)`, if still live.
    #[inline]
    #[doc(hidden)] pub fn peek(self, swap: u64, size: (u32, u32)) -> Option<ActiveScrollHint> {
        match self {
            Self::Active {
                swap: s,
                size: sz,
                last_delta,
                remaining,
            } if remaining > 0 && s == swap && sz == size => Some(ActiveScrollHint {
                last_delta: (last_delta != (0, 0)).then_some(last_delta),
            }),
            _ => None,
        }
    }

    /// Records an active scroll frame (`ScrollBlit` or `scrolling_hint == true`).
    #[inline]
    #[doc(hidden)] pub fn note_scroll(&mut self, swap: u64, size: (u32, u32), delta: (i32, i32)) {
        let next_delta = if delta != (0, 0) {
            delta
        } else {
            match *self {
                Self::Active {
                    swap: s,
                    size: sz,
                    last_delta,
                    ..
                } if s == swap && sz == size => last_delta,
                _ => (0, 0),
            }
        };
        *self = Self::Active {
            swap,
            size,
            last_delta: next_delta,
            remaining: CONTINUITY_TTL,
        };
    }

    /// Decays scroll continuity after a localized non-scroll partial frame without `scrolling_hint`.
    #[inline]
    #[doc(hidden)] pub fn note_non_scroll(&mut self, swap: u64, size: (u32, u32)) {
        match self {
            Self::Active {
                swap: s,
                size: sz,
                remaining,
                ..
            } if *s == swap && *sz == size && *remaining > 1 => {
                *remaining -= 1;
            }
            _ => *self = Self::Idle,
        }
    }

    /// Immediately clears scroll continuity (reset, whole-frame redraw/content switch, or settled scroll).
    #[inline]
    #[doc(hidden)] pub fn clear(&mut self) {
        *self = Self::Idle;
    }
}

/// Rejects a `ScrollBlit` whose redraw strip area is not strictly smaller than `InlineArea::Rects`
/// (e.g., when a static opaque overlay already narrows partial damage more tightly than scrolling).
#[inline]
fn scroll_beats_area(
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

/// Pre-diff scroll state carried from [`preplan_scroll_for_frame`] into [`postplan_scroll_for_frame`]
/// so post-diff planning can reuse a deferred plan and skip re-running `plan_scroll_for_delta` on
/// any `(dx, dy)` already evaluated and rejected in pre-diff planning.
#[doc(hidden)] pub struct PreplanState {
    prev_delta: Option<(i32, i32)>,
    effective_scrolling_hint: bool,
    hint_detected: bool,
    deferred: Option<(scroll::ScrollPlan, Option<usize>)>,
    ctx: scroll::ScrollPlanContext,
}

/// Outcome of the pre-diff hinted scroll probe.
#[doc(hidden)] pub enum PreplanScroll {
    /// No preplanned scroll; the `bool` is `true` when a candidate delta was detected and probed
    /// (`NoCandidate` or `RejectedAfterDelta`) so post-diff `vote_axis` may still widen it.
    None(scroll::ScrollPlanContext, bool),
    /// Provably cheaper than partial damage with zero suffix occluders: return immediately.
    FastAccept(scroll::ScrollPlan, Option<usize>),
    /// Valid scroll plan saved to compare against `classify_changed_from_inline` if needed.
    Deferred(scroll::ScrollPlan, Option<usize>),
}

#[inline]
fn scroll_image_damage_slice(
    dmg: &images::ImageDamage,
) -> Option<(&[[u32; 4]], Option<usize>)> {
    match dmg {
        images::ImageDamage::Whole => None,
        images::ImageDamage::None => Some((&[], None)),
        images::ImageDamage::Rects { rects, first_idx } => Some((rects.as_slice(), Some(*first_idx))),
    }
}

/// Attempts the pre-diff hinted `ScrollBlit` probe using fast delta detection or previous-frame
/// scroll continuity (`prev_delta`), caching `ImageDamage` across subsequent damage stages and
/// recording `(hdx, hdy)` in `ScrollPlanContext` only when `plan_scroll_for_delta` actually ran
/// and rejected it.
#[allow(clippy::too_many_arguments)]
fn try_preplan_scroll(
    last: &[Instance],
    instances: &[Instance],
    dirty_images: &[DirtyAtlasRect],
    size: (u32, u32),
    edges: (usize, usize),
    prev_delta: Option<(i32, i32)>,
    effective_scrolling_hint: bool,
    image_damage_cache: &mut Option<images::ImageDamage>,
    clip_stack: &mut Vec<[u32; 4]>,
    suffix_occluders: &mut Vec<[u32; 4]>,
    scroll_scratch: &mut scroll::ScrollScratch,
) -> PreplanScroll {
    let mut ctx = scroll::ScrollPlanContext::default();
    let (start, end) = edges;
    if last.len() - start - end < 64 || instances.len() - start - end < 64 {
        return PreplanScroll::None(ctx, false);
    }
    let Some((hdx, hdy)) =
        scroll::detect_fast_scroll_delta(last, instances, start, end, size).or(prev_delta)
    else {
        return PreplanScroll::None(ctx, false);
    };
    let dmg = super::cached_image_damage(
        image_damage_cache,
        instances,
        dirty_images,
        size,
        clip_stack,
    );
    let Some((extra_dirty, img_first_idx)) = scroll_image_damage_slice(dmg) else {
        return PreplanScroll::None(ctx, false);
    };
    let sp = match scroll::plan_scroll_hinted(
        last,
        instances,
        start,
        end,
        hdx,
        hdy,
        size,
        extra_dirty,
        scroll_scratch,
    ) {
        scroll::HintedScrollOutcome::Planned(sp) => sp,
        scroll::HintedScrollOutcome::RejectedAfterDelta(vote_rect) => {
            ctx.record_tested((hdx, hdy), vote_rect);
            return PreplanScroll::None(ctx, true);
        }
        scroll::HintedScrollOutcome::NoCandidate => {
            return PreplanScroll::None(ctx, true);
        }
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

/// Evaluates post-diff scroll planning (reusing `preplanned` or forwarding `ctx` into
/// `scroll::plan_scroll_with_context` so already-rejected deltas never re-run `plan_scroll_for_delta`).
#[allow(clippy::too_many_arguments)]
fn try_postplan_scroll(
    preplanned: Option<(scroll::ScrollPlan, Option<usize>)>,
    mut ctx: scroll::ScrollPlanContext,
    now: &InlineArea,
    last: &[Instance],
    instances: &[Instance],
    dirty_images: &[DirtyAtlasRect],
    size: (u32, u32),
    edges: (usize, usize),
    prev_delta: Option<(i32, i32)>,
    effective_scrolling_hint: bool,
    hint_detected: bool,
    diff_escalated: bool,
    image_damage_cache: &mut Option<images::ImageDamage>,
    clip_stack: &mut Vec<[u32; 4]>,
    scroll_scratch: &mut scroll::ScrollScratch,
) -> Option<(scroll::ScrollPlan, Option<usize>)> {
    if let Some((sp, img_first_idx)) = preplanned {
        return scroll_beats_area(now, &sp, size).then_some((sp, img_first_idx));
    }
    if !effective_scrolling_hint && !hint_detected && !diff_escalated && matches!(now, InlineArea::Rects(_)) {
        let (start, end) = edges;
        // `try_preplan_scroll` already probed `detect_fast_scroll_delta` whenever both differing
        // middles had `>= 64` instances; skip unhinted two-axis `vote_axis` on exact `<= MANY`
        // bounded partial damage frames when no scroll delta was detected. For smaller middles,
        // run the O(1) fast-delta probe first and fall through only if a candidate delta is found.
        if last.len() - start - end >= 64 && instances.len() - start - end >= 64 {
            return None;
        }
        let (hdx, hdy) = scroll::detect_fast_scroll_delta(last, instances, start, end, size)?;
        let dmg = super::cached_image_damage(image_damage_cache, instances, dirty_images, size, clip_stack);
        let (extra_dirty, img_first_idx) = scroll_image_damage_slice(dmg)?;
        match scroll::plan_scroll_hinted(
            last, instances, start, end, hdx, hdy, size, extra_dirty, scroll_scratch,
        ) {
            scroll::HintedScrollOutcome::Planned(sp) => {
                return scroll_beats_area(now, &sp, size).then_some((sp, img_first_idx));
            }
            scroll::HintedScrollOutcome::RejectedAfterDelta(vote_rect) => {
                ctx.record_tested((hdx, hdy), vote_rect);
            }
            scroll::HintedScrollOutcome::NoCandidate => {}
        }
    }
    let dmg = super::cached_image_damage(
        image_damage_cache,
        instances,
        dirty_images,
        size,
        clip_stack,
    );
    let (extra_dirty, img_first_idx) = scroll_image_damage_slice(dmg)?;
    let sp = scroll::plan_scroll_with_context_and_edges(
        last,
        instances,
        size,
        extra_dirty,
        edges,
        prev_delta,
        ctx,
        scroll_scratch,
    )?;
    scroll_beats_area(now, &sp, size).then_some((sp, img_first_idx))
}

/// Runs pre-diff hinted scroll coordination for `Damage::plan_inline_inner`, returning either an
/// immediate `Ok(InlineImagePlan)` on fast-accepted `ScrollBlit` or `Err(PreplanState)` to feed
/// into [`postplan_scroll_for_frame`] after `classify_changed_from_inline`.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn preplan_scroll_for_frame(
    dmg: &mut Damage,
    last: &[Instance],
    instances: &[Instance],
    dirty_images: &[DirtyAtlasRect],
    surface_rects: &[[u32; 4]],
    size: (u32, u32),
    swap: u64,
    shape: Shape,
    atlas: GlyphAtlas,
    prev_rasterized: u64,
    edges: (usize, usize),
    allow_scroll: bool,
    scrolling_hint: bool,
    image_damage_cache: &mut Option<images::ImageDamage>,
) -> Result<InlineImagePlan, PreplanState> {
    let active_scroll = dmg.scroll_continuity.peek(swap, size);
    let effective_scrolling_hint = scrolling_hint || active_scroll.is_some();
    let prev_delta = active_scroll.and_then(|h| h.last_delta);
    let mut state = PreplanState {
        prev_delta,
        effective_scrolling_hint,
        hint_detected: false,
        deferred: None,
        ctx: scroll::ScrollPlanContext::default(),
    };
    if !allow_scroll
        || !surface_rects.is_empty()
        || (atlas.dirty_rows && atlas.rasterized == prev_rasterized)
    {
        return Err(state);
    }
    match try_preplan_scroll(
        last,
        instances,
        dirty_images,
        size,
        edges,
        prev_delta,
        effective_scrolling_hint,
        image_damage_cache,
        &mut dmg.scratch.clip_stack,
        &mut dmg.scratch.suffix_occluders,
        &mut dmg.scroll,
    ) {
        PreplanScroll::FastAccept(sp, img_first_idx) => {
            dmg.scroll_continuity.note_scroll(swap, size, sp.blit.delta());
            dmg.seen = Some([
                sp.blit.dst_x,
                sp.blit.dst_y,
                sp.blit.dst_x + sp.blit.width,
                sp.blit.dst_y + sp.blit.height,
            ]);
            dmg.shape = Some(shape);
            dmg.atlas_rasterized = atlas.rasterized;
            Ok(InlineImagePlan {
                plan: InlinePlan::ScrollBlit {
                    blit: sp.blit,
                    draw: sp.draw,
                    present: sp.present,
                },
                first_dirty_image: img_first_idx,
            })
        }
        PreplanScroll::Deferred(sp, img_first_idx) => {
            state.deferred = Some((sp, img_first_idx));
            Err(state)
        }
        PreplanScroll::None(ctx, hint_detected) => {
            state.ctx = ctx;
            state.hint_detected = hint_detected;
            Err(state)
        }
    }
}

/// Runs post-diff scroll coordination for `Damage::plan_inline_inner`, updating `first_dirty_image`,
/// `seen`, and `scroll_plan` when a validated `ScrollBlit` beats `now`.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn postplan_scroll_for_frame(
    dmg: &mut Damage,
    mut state: PreplanState,
    now: &InlineArea,
    why: &'static str,
    last: &[Instance],
    instances: &[Instance],
    dirty_images: &[DirtyAtlasRect],
    surface_rects: &[[u32; 4]],
    size: (u32, u32),
    atlas: GlyphAtlas,
    prev_rasterized: u64,
    edges: (usize, usize),
    allow_scroll: bool,
    image_damage_cache: &mut Option<images::ImageDamage>,
    first_dirty_image: &mut Option<usize>,
    seen: &mut Option<[u32; 4]>,
    scroll_plan: &mut Option<scroll::ScrollPlan>,
) {
    if allow_scroll
        && scroll::worth_trying_scroll(now, size)
        && surface_rects.is_empty()
        && !(atlas.dirty_rows && atlas.rasterized == prev_rasterized)
        && why != "glyph atlas"
        && why != "image"
        && let Some((sp, img_first_idx)) = try_postplan_scroll(
            state.deferred.take(),
            state.ctx,
            now,
            last,
            instances,
            dirty_images,
            size,
            edges,
            state.prev_delta,
            state.effective_scrolling_hint,
            state.hint_detected,
            dmg.scratch.diff_escalated,
            image_damage_cache,
            &mut dmg.scratch.clip_stack,
            &mut dmg.scroll,
        )
    {
        if img_first_idx.is_some() {
            *first_dirty_image = img_first_idx;
        }
        *seen = Some([
            sp.blit.dst_x,
            sp.blit.dst_y,
            sp.blit.dst_x + sp.blit.width,
            sp.blit.dst_y + sp.blit.height,
        ]);
        *scroll_plan = Some(sp);
    }
}
