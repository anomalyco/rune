//! Expanded Budget Waterfall layouts (`BottomFull` and `RightFull`) for [`super::PerfPanel`].
//!
//! - [`PerfLayout::BottomFull`]: responsive 3-column bottom deck (`166 pt` height; 40% Frame · 32%
//!   Budget Waterfall + `↳` top host span · 28% domain-pure Memory).
//! - [`PerfLayout::RightFull`]: responsive stacked vertical inspector (`300..340 pt` width).

use rune::{El, col, el, row};

use crate::ui::dock::PerfLayout;
use crate::ui::layout_tape::{BOTTOM_CTL_RIGHT, BOTTOM_CTL_SIZE, RIGHT_CTL_RIGHT};
use crate::ui::memory_section::render_memory_section;
use crate::ui::sections::render_frame_section;
use crate::ui::stage_section::{render_stage_section, required_stages_h};
use crate::ui::theme::CARD_CORNER_RADIUS;
use crate::ui::{
    PanelViewCtx, bottom_dock_width, h_rule, pinned_bottom_dock, pinned_right_dock,
    right_full_dock_width, v_rule,
};

/// Default card height (logical points) for [`PerfLayout::BottomFull`].
pub const BOTTOM_FULL_HEIGHT: f32 = 166.0;

/// Minimum clamped card height (logical points) for [`PerfLayout::BottomFull`] when viewport
/// height caps it via [`bottom_full_height`].
pub const BOTTOM_FULL_MIN_HEIGHT: f32 = 156.0;

/// Maximum fraction of available window height occupied by [`PerfLayout::BottomFull`].
pub const BOTTOM_FULL_MAX_FRACTION: f32 = 0.48;

/// Available window height threshold (logical points) below which [`PerfLayout::BottomFull`]
/// auto-collapses to [`PerfLayout::BottomTape`] for rendering.
pub const BOTTOM_AUTO_TAPE_HEIGHT: f32 = 340.0;

/// Computed right-card width threshold (logical points) below which [`PerfLayout::RightFull`]
/// auto-collapses to [`PerfLayout::RightTape`] for rendering.
pub const RIGHT_AUTO_TAPE_WIDTH: f32 = 220.0;

/// Minimum preferred width (logical points) for [`PerfLayout::RightFull`].
pub const RIGHT_FULL_MIN_WIDTH: f32 = 300.0;

/// Maximum clamped width (logical points) for [`PerfLayout::RightFull`].
pub const RIGHT_FULL_MAX_WIDTH: f32 = 340.0;

const MAIN_MIN_WIDTH: f32 = 280.0;

/// Computes the responsive card height of [`PerfLayout::BottomFull`] capped to `48%` of available
/// window height with a `156 pt` floor, or [`BOTTOM_FULL_HEIGHT`] (`166 pt`) when unspecified.
pub fn bottom_full_height(avail_window_h: Option<f32>) -> f32 {
    match avail_window_h {
        Some(h) if h.is_finite() && h > 0.0 => (h * BOTTOM_FULL_MAX_FRACTION)
            .floor()
            .clamp(BOTTOM_FULL_MIN_HEIGHT, BOTTOM_FULL_HEIGHT),
        _ => BOTTOM_FULL_HEIGHT,
    }
}

/// Computes the clamped width of [`PerfLayout::RightFull`] while preserving usable main space.
pub fn right_full_width(avail_window_w: f32) -> f32 {
    let max_for_main = (avail_window_w - MAIN_MIN_WIDTH - 8.0).floor().max(120.0);
    let preferred = if avail_window_w >= 1_200.0 {
        RIGHT_FULL_MAX_WIDTH
    } else {
        RIGHT_FULL_MIN_WIDTH
    };
    preferred.min(max_for_main)
}

/// Renders [`PerfLayout::BottomFull`]: a `166 pt` 3-column Budget Waterfall deck (40% | 32% | 28%).
pub(crate) fn render_bottom_full<S: 'static>(ctx: &PanelViewCtx<'_, S>) -> El {
    let theme = &ctx.theme;
    let card_w = (ctx.viewport[0] - 16.0).max(240.0);
    let card_h = bottom_full_height(ctx.avail_height);
    // Vertical budget inside card: 1 pt border + 3 pt top + 25 pt hdr + 0.5 pt rule + 24 pt foot + 7 pt body pad = 60.5 pt.
    let body_inner_h = (card_h - 60.5).max(80.0);
    let hist_tray_h = (body_inner_h - 1.5).clamp(72.0, 104.0);
    let spark_h = (body_inner_h - 51.5).clamp(36.0, 54.0);

    let dock_w = bottom_dock_width(ctx, true);
    let dock_reserve = (dock_w + BOTTOM_CTL_RIGHT - 12.0 + 4.0).max(0.0);
    let show_mem = card_w >= 720.0;
    let show_stages = card_w >= 540.0;

    let fixed = |key: &'static str, w: f32, section: El| {
        col().key(key).w(w).shrink_by(0.0).h_full().child(section)
    };

    let mut deck = row()
        .key("perf-bottom-full")
        .w_full()
        .h_full()
        .items_stretch();

    if show_mem && show_stages {
        let avail = (card_w - 1.0).max(240.0);
        let stage_w = (avail * 0.32).floor().clamp(220.0, 420.0);
        let mem_w = (avail * 0.28).floor().clamp(210.0, 360.0);
        let frame_w = (avail - stage_w - mem_w).max(200.0);
        let frame = col()
            .key("bf-c1")
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .h_full()
            .child(render_frame_section(
                ctx,
                PerfLayout::BottomFull,
                frame_w,
                hist_tray_h,
                0.0,
            ));
        let stages =
            render_stage_section(ctx, PerfLayout::BottomFull, stage_w, body_inner_h, 0.0, 1);
        let memory =
            render_memory_section(ctx, PerfLayout::BottomFull, mem_w, spark_h, dock_reserve);
        deck = deck
            .child(frame)
            .child(v_rule("bf-div-1", theme))
            .child(fixed("bf-c2", stage_w, stages))
            .child(v_rule("bf-div-2", theme))
            .child(fixed("bf-c3", mem_w, memory));
    } else if show_stages {
        let avail = (card_w - 0.5).max(200.0);
        // Reserve enough width for Stages title + Avg/Spike + right dock controls without clipping.
        let stage_w = (avail * 0.48)
            .floor()
            .clamp(264.0, 320.0)
            .min((avail - 160.0).max(210.0));
        let frame_w = (avail - stage_w).max(160.0);
        let frame = col()
            .key("bf-c1")
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .h_full()
            .child(render_frame_section(
                ctx,
                PerfLayout::BottomFull,
                frame_w,
                hist_tray_h,
                0.0,
            ));
        let stages = render_stage_section(
            ctx,
            PerfLayout::BottomFull,
            stage_w,
            body_inner_h,
            dock_reserve,
            1,
        );
        deck = deck
            .child(frame)
            .child(v_rule("bf-div-1", theme))
            .child(fixed("bf-c2", stage_w, stages));
    } else {
        let frame = col()
            .key("bf-c1")
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .h_full()
            .child(render_frame_section(
                ctx,
                PerfLayout::BottomFull,
                card_w,
                hist_tray_h,
                dock_reserve,
            ));
        deck = deck.child(frame);
    }

    let dock_top = 3.0 + (25.0 - BOTTOM_CTL_SIZE) * 0.5;
    let pinned = pinned_bottom_dock(ctx, PerfLayout::BottomFull, dock_top);
    let card = el().key("perf-bottom-card").w_full().h(card_h);
    full_card(ctx, card, deck, pinned)
}

/// Wraps `body` and its `pinned` dock controls in the bordered region card shared by both
/// expanded layouts; `card` carries the card's key and size.
fn full_card<S: 'static>(ctx: &PanelViewCtx<'_, S>, card: El, body: El, pinned: El) -> El {
    card.role("region")
        .label(ctx.title)
        .fill(ctx.theme.bg_base)
        .border(0.5, ctx.theme.border_base)
        .radius(CARD_CORNER_RADIUS)
        .clip_rounded(CARD_CORNER_RADIUS)
        .shrink_by(0.0)
        .child(body)
        .child(pinned)
}

/// Renders [`PerfLayout::RightFull`]: a responsive stacked vertical `300..340 pt` inspector
/// reusing the exact Budget Waterfall (up to 3 `↳` host spans when tall) and domain-pure Memory.
pub(crate) fn render_right_full<S: 'static>(ctx: &PanelViewCtx<'_, S>) -> El {
    let theme = &ctx.theme;
    let card_w = right_full_width(ctx.viewport[0]);
    let card_h = (ctx.viewport[1] - 8.0).max(200.0);
    let inner_h = (card_h - 2.0).max(198.0);
    let dock_reserve = (right_full_dock_width(ctx) + RIGHT_CTL_RIGHT - 12.0 + 4.0).max(0.0);

    let stages_min_1 = required_stages_h(1);
    let stages_min_3 = required_stages_h(3);
    // Gate Stages & span count on exact remaining vertical budget so Stages never overlaps its footer.
    let show_stages = inner_h >= 124.0 + 0.5 + stages_min_1;
    let show_mem = show_stages && inner_h >= 132.0 + 1.0 + stages_min_1 + 144.0;
    let has_lower = show_stages || show_mem;
    let max_spans: usize = if show_mem {
        if inner_h >= 132.0 + 1.0 + stages_min_3 + 144.0 + 60.0 {
            3
        } else {
            1
        }
    } else if inner_h >= 124.0 + 0.5 + stages_min_3 {
        3
    } else {
        1
    };

    // Lock Stages height strictly to viewport max_spans so blame slot changes never shift Memory.
    let stages_h = required_stages_h(max_spans);
    let frame_h = if show_mem {
        132.0f32
    } else if show_stages {
        let max_frame = (inner_h - stages_h - 0.5).max(124.0);
        (inner_h * 0.42).floor().clamp(124.0, max_frame.min(180.0))
    } else {
        inner_h
    };
    let hist_tray_h = (frame_h - 60.5).clamp(52.0, 104.0);
    let stages_avail_h = if show_mem {
        stages_h
    } else {
        (inner_h - frame_h - 0.5).max(stages_h)
    };
    let stage_body_h = (stages_avail_h - 52.5).max(103.0);
    let mem_avail_h = (inner_h - frame_h - stages_h - 1.0).max(144.0);
    let spark_h = (mem_avail_h - 106.0).clamp(40.0, 96.0);

    let section = |key: &'static str, h: Option<f32>, body: El| {
        let s = col().key(key).w_full().shrink_by(0.0).child(body);
        match h {
            Some(h) => s.h(h),
            None => s.grow(1.0).min_h(0.0),
        }
    };

    let frame = render_frame_section(
        ctx,
        PerfLayout::RightFull,
        card_w,
        hist_tray_h,
        dock_reserve,
    );
    let mut stack = col()
        .key("perf-right-full")
        .w_full()
        .h_full()
        .child(section("rf-s1", has_lower.then_some(frame_h), frame));

    if show_stages {
        let stages = render_stage_section(
            ctx,
            PerfLayout::RightFull,
            card_w,
            stage_body_h,
            0.0,
            max_spans,
        );
        let stages = section("rf-s2", show_mem.then_some(stages_h), stages);
        stack = stack.child(h_rule("rf-div-1", theme)).child(stages);
    }
    if show_mem {
        let memory = render_memory_section(ctx, PerfLayout::RightFull, card_w, spark_h, 0.0);
        let memory = col()
            .key("rf-s3")
            .w_full()
            .grow(1.0)
            .min_h(144.0)
            .child(memory);
        stack = stack.child(h_rule("rf-div-2", theme)).child(memory);
    }

    let pinned = pinned_right_dock(ctx, PerfLayout::RightFull);
    let card = el().key("perf-right-card").w(card_w).h_full();
    full_card(ctx, card, stack, pinned)
}
