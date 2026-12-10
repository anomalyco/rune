//! Expanded instrument deck layouts (`BottomFull` and `RightFull`) for [`super::PerfPanel`].
//!
//! - [`PerfLayout::BottomFull`]: responsive 3-column bottom card (`224 pt` height).
//! - [`PerfLayout::RightFull`]: responsive stacked vertical column (`300..340 pt` width).

use rune::{El, col, el, row};

use crate::ui::dock::PerfLayout;
use crate::ui::layout_tape::{
    BOTTOM_CTL_ICON, BOTTOM_CTL_PAIR_W, BOTTOM_CTL_RIGHT, BOTTOM_CTL_SIZE, RIGHT_CTL_ICON,
    RIGHT_CTL_PAIR_W, RIGHT_CTL_RIGHT, RIGHT_CTL_SIZE, RIGHT_CTL_TOP,
};
use crate::ui::memory_section::render_memory_section;
use crate::ui::sections::render_frame_section;
use crate::ui::stage_section::render_stage_section;
use crate::ui::theme::CARD_CORNER_RADIUS;
use crate::ui::{PanelViewCtx, h_rule, pinned_card_controls, slot_action_link, v_rule};

/// Default card height (logical points) for [`PerfLayout::BottomFull`].
pub const BOTTOM_FULL_HEIGHT: f32 = 224.0;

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
/// window height with a `156 pt` floor, or [`BOTTOM_FULL_HEIGHT`] (`224 pt`) when unspecified.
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

/// Renders [`PerfLayout::BottomFull`]: a responsive 3-column instrument deck (`156..=224 pt`).
pub(crate) fn render_bottom_full<S: 'static>(ctx: &PanelViewCtx<'_, S>) -> El {
    let theme = &ctx.theme;
    let card_w = (ctx.viewport[0] - 16.0).max(240.0);
    let card_h = bottom_full_height(ctx.avail_height);
    let inner_h = card_h - 20.0;
    let alloc_h = 14.0f32;
    // Fixed siblings + gaps + tray pads with inline alloc label: 61 + alloc_h = 75 (unstacked), + 23 = 98 (stacked).
    let unstacked_plot_h = (inner_h - 75.0).max(34.0);
    let stacked_plot_h = (inner_h - 98.0).max(34.0);
    let spark_h = (inner_h - 89.0).max(40.0);
    let full_reserve = BOTTOM_CTL_RIGHT + BOTTOM_CTL_PAIR_W - 14.0;
    let show_mem = card_w >= 720.0;
    let show_stages = card_w >= 540.0;

    let mut deck = row()
        .key("perf-bottom-full")
        .w_full()
        .h_full()
        .px(14.0)
        .py(10.0)
        .gap(14.0)
        .items_stretch();

    if show_mem && show_stages {
        let avail = (card_w - 85.0).max(240.0);
        let stage_w = (avail * 0.27).floor().clamp(210.0, 340.0);
        let mem_w = (avail * 0.24).floor().clamp(200.0, 340.0);
        let frame_w = (avail - stage_w - mem_w).max(180.0);
        let ring_size = (inner_h - 56.0)
            .min(stage_w * 0.31)
            .floor()
            .clamp(54.0, 86.0);
        let stacked = ctx.export_enabled && frame_w < 268.0;
        let tight_act = mem_w < 280.0;
        let dock_link = slot_action_link("bf", ctx, PerfLayout::RightFull, tight_act, full_reserve);

        deck = deck
            .child(
                col()
                    .key("bf-c1")
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0)
                    .h_full()
                    .child(render_frame_section(
                        ctx,
                        "bf",
                        frame_w - 32.0,
                        if stacked {
                            stacked_plot_h
                        } else {
                            unstacked_plot_h
                        },
                        alloc_h,
                        stacked,
                        None,
                    )),
            )
            .child(v_rule("bf-div-1", theme))
            .child(col().key("bf-c2").w(stage_w).shrink_by(0.0).h_full().child(
                render_stage_section(
                    ctx,
                    "bf",
                    ring_size,
                    stage_w >= 245.0 && inner_h >= 170.0 && ctx.attribution.spans.is_empty(),
                    0.0,
                    stage_w,
                    3,
                ),
            ))
            .child(v_rule("bf-div-2", theme))
            .child(col().key("bf-c3").w(mem_w).shrink_by(0.0).h_full().child(
                render_memory_section(ctx, "bf", mem_w - 10.0, spark_h, Some(dock_link), 3),
            ));
    } else if show_stages {
        let avail = (card_w - 57.0).max(200.0);
        let stage_w = (avail * 0.40).floor().clamp(200.0, 270.0);
        let frame_w = (avail - stage_w).max(160.0);
        let ring_size = (inner_h - 56.0)
            .min(stage_w * 0.30)
            .floor()
            .clamp(54.0, 74.0);
        let stacked = frame_w < if ctx.export_enabled { 364.0 } else { 340.0 };
        let dock_link = slot_action_link("bf", ctx, PerfLayout::RightFull, true, 0.0);

        deck = deck
            .child(
                col()
                    .key("bf-c1")
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0)
                    .h_full()
                    .child(render_frame_section(
                        ctx,
                        "bf",
                        frame_w - 32.0,
                        if stacked {
                            stacked_plot_h
                        } else {
                            unstacked_plot_h
                        },
                        alloc_h,
                        stacked,
                        Some(dock_link),
                    )),
            )
            .child(v_rule("bf-div-1", theme))
            .child(col().key("bf-c2").w(stage_w).shrink_by(0.0).h_full().child(
                render_stage_section(ctx, "bf", ring_size, false, full_reserve + 2.0, stage_w, 2),
            ));
    } else {
        let frame_w = (card_w - 28.0).max(160.0);
        let stacked = frame_w < if ctx.export_enabled { 444.0 } else { 420.0 };
        let dock_link = slot_action_link("bf", ctx, PerfLayout::RightFull, true, full_reserve);
        deck = deck.child(
            col()
                .key("bf-c1")
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .h_full()
                .child(render_frame_section(
                    ctx,
                    "bf",
                    frame_w - 32.0,
                    if stacked {
                        stacked_plot_h
                    } else {
                        unstacked_plot_h
                    },
                    alloc_h,
                    stacked,
                    Some(dock_link),
                )),
        );
    }

    let pinned = pinned_card_controls(
        "perf-bottom",
        ctx,
        PerfLayout::BottomFull,
        (None, Some(9.0), Some(BOTTOM_CTL_RIGHT), None),
        BOTTOM_CTL_SIZE,
        BOTTOM_CTL_ICON,
    );

    el().key("perf-bottom-card")
        .role("region")
        .label(ctx.title)
        .w_full()
        .h(card_h)
        .fill(theme.bg_base)
        .border(0.5, theme.border_base)
        .radius(CARD_CORNER_RADIUS)
        .clip_rounded(CARD_CORNER_RADIUS)
        .shrink_by(0.0)
        .child(deck)
        .child(pinned)
}

/// Renders [`PerfLayout::RightFull`]: a responsive stacked vertical `300..340 pt` right panel.
pub(crate) fn render_right_full<S: 'static>(ctx: &PanelViewCtx<'_, S>) -> El {
    let theme = &ctx.theme;
    let card_w = right_full_width(ctx.viewport[0]);
    let card_h = (ctx.viewport[1] - 8.0).max(200.0);
    let inner_w = (card_w - 28.0).max(160.0);
    let inner_h = (card_h - 20.0).max(176.0);
    let full_reserve = RIGHT_CTL_RIGHT + RIGHT_CTL_PAIR_W - 14.0;

    let show_stages = inner_h >= 280.0;
    let show_mem = show_stages && inner_h >= 420.0;
    let has_lower = show_stages || show_mem;
    let frame_h = if show_mem {
        (inner_h * 0.37).floor().clamp(185.0, 285.0)
    } else if show_stages {
        (inner_h * 0.50).floor().max(150.0)
    } else {
        inner_h
    };
    let alloc_h = 15.0f32;
    // Fixed siblings + gaps + tray pads (stacked, inline alloc label): 61 + 15 + 23 = 99.
    let plot_h = (frame_h - 99.0).max(34.0);
    let ring_size: f32 = if inner_w >= 300.0 {
        84.0
    } else if inner_w >= 230.0 {
        68.0
    } else {
        54.0
    };
    let extra_span_h = if ctx.attribution.spans.is_empty() {
        0.0
    } else {
        (ctx.attribution.spans.len().min(4) as f32) * 14.5 + 6.0
    };
    let extra_fp_h = if inner_w >= 230.0 && ctx.fast_paths.is_some() {
        23.0
    } else {
        0.0
    };
    let stages_h = (ring_size + 68.0).max(6.0 * 16.0 + 72.0) + extra_span_h + extra_fp_h;
    let mem_avail_h = (inner_h - frame_h - stages_h - 49.0).max(120.0);
    let spark_h = (mem_avail_h - 89.0).max(40.0);

    let dock_link = slot_action_link("rf", ctx, PerfLayout::BottomFull, true, full_reserve);
    let mut s1 = col()
        .key("rf-s1")
        .w_full()
        .shrink_by(0.0)
        .child(render_frame_section(
            ctx,
            "rf",
            inner_w - 26.0,
            plot_h,
            alloc_h,
            true,
            Some(dock_link),
        ));
    s1 = if has_lower {
        s1.h(frame_h)
    } else {
        s1.grow(1.0).min_h(0.0)
    };

    let mut stack = col()
        .key("perf-right-full")
        .w_full()
        .h_full()
        .px(14.0)
        .py(RIGHT_CTL_TOP)
        .gap(12.0)
        .child(s1);

    if show_stages {
        let mut s2 = col()
            .key("rf-s2")
            .w_full()
            .shrink_by(0.0)
            .child(render_stage_section(
                ctx,
                "rf",
                ring_size,
                inner_w >= 230.0,
                0.0,
                inner_w,
                4,
            ));
        s2 = if show_mem {
            s2.h(stages_h)
        } else {
            s2.grow(1.0).min_h(0.0)
        };
        stack = stack.child(h_rule("rf-div-1", theme)).child(s2);
    }
    if show_mem {
        stack = stack.child(h_rule("rf-div-2", theme)).child(
            col()
                .key("rf-s3")
                .w_full()
                .grow(1.0)
                .min_h(120.0)
                .child(render_memory_section(
                    ctx,
                    "rf",
                    inner_w - 8.0,
                    spark_h,
                    None,
                    4,
                )),
        );
    }

    let pinned = pinned_card_controls(
        "perf-right",
        ctx,
        PerfLayout::RightFull,
        (None, Some(RIGHT_CTL_TOP), Some(RIGHT_CTL_RIGHT), None),
        RIGHT_CTL_SIZE,
        RIGHT_CTL_ICON,
    );

    el().key("perf-right-card")
        .role("region")
        .label(ctx.title)
        .w(card_w)
        .h_full()
        .fill(theme.bg_base)
        .border(0.5, theme.border_base)
        .radius(CARD_CORNER_RADIUS)
        .clip_rounded(CARD_CORNER_RADIUS)
        .shrink_by(0.0)
        .child(stack)
        .child(pinned)
}
