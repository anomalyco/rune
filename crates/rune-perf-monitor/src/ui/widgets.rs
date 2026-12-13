//! Shared whisper-ghost controls, recessed chart trays, pixel-locked docks, and pure-vector
//! [`Shape`] icons for [`super::PerfPanel`] (requires no SVG/resvg feature).

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::marker::PhantomData;
use std::rc::Rc;

mod icons;

use icons::{
    ChevronDir, bolt_shape, chevron_rtl_pair_shape, chevron_shape, close_shape, copy_shape,
    dock_bottom_shape, dock_right_shape, download_shape, pause_shape, play_shape, reset_shape,
};
use rune::{Color, Direction, El, Shape, Side, Tx, col, el, row, text};

use crate::ui::charts::{ChartOpts, PerfChartKind, StageMode, build_shape_with_budget};
use crate::ui::dock::PerfLayout;
use crate::ui::layout_tape::{
    BOTTOM_CTL_ICON, BOTTOM_CTL_RIGHT, BOTTOM_CTL_SIZE, RIGHT_CTL_ICON, RIGHT_CTL_RIGHT,
    RIGHT_CTL_SIZE, RIGHT_CTL_TOP,
};
use crate::ui::observer::PerfObserverHandle;
use crate::ui::pace::DisplayPace;
use crate::ui::snapshot::PanelSnapshot;
use crate::ui::state::ActionSink;
use crate::ui::theme::{PerfTheme, typo};
use crate::ui::{PerfAction, PerfAttribution, PerfByteGauge, PerfSpanEntry};
use crate::{Capture, Control};

pub(crate) struct PanelViewCtx<'a, S: 'static> {
    pub title: &'a str,
    pub theme: PerfTheme,
    pub pub_rev: u64,
    pub snapshot: Rc<PanelSnapshot>,
    pub observer: PerfObserverHandle,
    pub budget_ms: f32,
    pub live_bars: bool,
    pub stage_mode: StageMode,
    pub renderer_kind: rune::RendererKind,
    pub pace: DisplayPace,
    pub attribution: PerfAttribution<'a>,
    pub resolved_spans: &'a [PerfSpanEntry<'a>],
    pub host_spans_top_system: Option<(&'static str, u32)>,
    pub has_host_span_table: bool,
    pub export_enabled: bool,
    pub export_busy: bool,
    pub viewport: [f32; 2],
    pub avail_height: Option<f32>,
    pub saved_layout: PerfLayout,
    pub forced_compact: bool,
    pub close_shortcut_hint: Option<&'a str>,
    pub on_action: ActionSink,
    pub _state: PhantomData<fn(&mut S)>,
}

pub(crate) fn chart_el<S: 'static>(
    key: &str,
    ctx: &PanelViewCtx<'_, S>,
    kind: PerfChartKind,
    opts: ChartOpts,
) -> El {
    let theme = ctx.theme;
    let base = el()
        .key(key)
        .role("img")
        .label_static(kind.accessible_label())
        .w_full()
        .h_full();
    if ctx.live_bars && kind.is_live_bar() {
        let observer = ctx.observer.clone();
        let budget_ms = ctx.budget_ms;
        let rev = observer.drawn_gen();
        base.paint_contained_self()
            .shape_with_rev(rev, move |size, scale, shape| {
                observer.build_live_chart(kind, budget_ms, &theme, size, scale, &opts, shape)
            })
    } else {
        let snap = Rc::clone(&ctx.snapshot);
        let budget_ms = ctx.budget_ms;
        base.shape_with(move |size, scale| {
            build_shape_with_budget(kind, &snap, Some(budget_ms), &theme, size, scale, &opts)
        })
    }
}

pub(crate) fn chart_tray(key: &str, theme: &PerfTheme, radius: f32, pad: f32, child: El) -> El {
    col()
        .key(key)
        .fill(theme.surface_1)
        .border(0.5, theme.border_weak)
        .radius(radius)
        .px(pad)
        .py(pad)
        .child(
            col()
                .w_full()
                .h_full()
                .grow(1.0)
                .min_w(0.0)
                .min_h(0.0)
                .child(child),
        )
}

#[inline]
pub(crate) fn f32_canon_bits(v: f32) -> u32 {
    (if v == 0.0 { 0.0 } else { v }).to_bits()
}

#[inline]
pub(crate) fn f64_canon_bits(v: f64) -> u64 {
    (if v == 0.0 { 0.0 } else { v }).to_bits()
}

pub(crate) fn hash_spans(spans: &[PerfSpanEntry<'_>]) -> u64 {
    let mut h = DefaultHasher::new();
    spans.len().hash(&mut h);
    for sp in spans {
        let share = sp.share_pct.map(f32_canon_bits);
        (&sp.name, &sp.stage, &sp.duration_us, share).hash(&mut h);
    }
    h.finish()
}

pub(crate) fn hash_gauges(gauges: &[PerfByteGauge<'_>]) -> u64 {
    let mut h = DefaultHasher::new();
    gauges.len().hash(&mut h);
    for g in gauges {
        (&g.name, &g.bytes, &g.detail).hash(&mut h);
    }
    h.finish()
}

pub(crate) fn sep_dot(key: &str, theme: &PerfTheme) -> El {
    row()
        .key(key)
        .size(3.0, 12.0)
        .center()
        .shrink_by(0.0)
        .child(el().size(1.5, 1.5).radius(0.75).fill(theme.icon_weak))
}

pub(crate) fn h_rule(key: &str, theme: &PerfTheme) -> El {
    el().key(key)
        .w_full()
        .h(0.5)
        .fill(theme.border_weak)
        .shrink_by(0.0)
}

pub(crate) fn v_rule(key: &str, theme: &PerfTheme) -> El {
    el().key(key)
        .w(0.5)
        .h_full()
        .fill(theme.border_weak)
        .shrink_by(0.0)
}

pub(crate) fn v_rule_h(key: &str, h: f32, theme: &PerfTheme) -> El {
    el().key(key)
        .w(0.5)
        .h(h)
        .fill(theme.border_weak)
        .shrink_by(0.0)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn ghost_button<S: 'static>(
    key: &str,
    ctx: &PanelViewCtx<'_, S>,
    label: &'static str,
    a11y_label: &'static str,
    help: &'static str,
    toggle: Option<bool>,
    active_color: Option<Color>,
    action: PerfAction,
) -> El {
    let theme = &ctx.theme;
    let sink = ctx.on_action.clone();
    let active = toggle == Some(true);
    let fg = if active {
        active_color.unwrap_or(theme.text_chrome)
    } else {
        theme.text_faint
    };
    let mut btn = row()
        .key(key)
        .role("button")
        .label_static(a11y_label)
        .help(help)
        .help_delay(0.0)
        .help_side(Side::Top);
    if let Some(checked) = toggle {
        btn = btn.checked(checked);
    }
    btn.focusable(true)
        .press_on_return()
        .focus_ring(1.5, 1.0, theme.focus_ring)
        .h(19.0)
        .px(5.0)
        .radius(4.0)
        .items_center()
        .hover(theme.surface_hover)
        .press(theme.surface_press)
        .hover_motion(rune::tok::motion::INSTANT, rune::tok::motion::INSTANT_EXIT)
        .shrink_by(0.0)
        .on_press(move |s: &mut S, tx: &mut Tx| sink.dispatch(s, action, tx))
        .child(
            text(label)
                .font(if active { typo::MICRO_MED } else { typo::MICRO })
                .color(fg)
                .nowrap()
                .dir(Direction::Ltr),
        )
}

#[allow(clippy::too_many_arguments)]
fn icon_button<S: 'static>(
    key: &str,
    ctx: &PanelViewCtx<'_, S>,
    a11y_label: &'static str,
    help: impl Into<String>,
    size: f32,
    radius: f32,
    disabled: bool,
    glyph: El,
    action: PerfAction,
) -> El {
    let theme = &ctx.theme;
    let mut btn = row()
        .key(key)
        .role("button")
        .label_static(a11y_label)
        .help(help)
        .help_delay(0.0)
        .help_side(Side::Top)
        .size(size, size)
        .radius(radius)
        .center()
        .shrink_by(0.0)
        .disabled(disabled)
        .focusable(!disabled)
        .focus_ring(1.5, 1.0, theme.focus_ring);
    if !disabled {
        let sink = ctx.on_action.clone();
        btn = btn
            .press_on_return()
            .hover(theme.surface_hover)
            .press(theme.surface_press)
            .hover_motion(rune::tok::motion::INSTANT, rune::tok::motion::INSTANT_EXIT)
            .on_press(move |s: &mut S, tx: &mut Tx| sink.dispatch(s, action, tx));
    }
    btn.child(glyph)
}

fn freeze_strings(frozen: bool) -> (&'static str, &'static str, Control) {
    if frozen {
        (
            "Resume live capture",
            "Resume live capture",
            Control::Resume,
        )
    } else {
        ("Freeze capture", "Pause live capture", Control::Freeze)
    }
}

pub(crate) fn freeze_icon_button<S: 'static>(
    key: &str,
    ctx: &PanelViewCtx<'_, S>,
    capture: Capture,
    size: f32,
    icon_size: f32,
) -> El {
    let frozen = capture == Capture::Frozen;
    let (a11y, help, control) = freeze_strings(frozen);
    let (color, shape): (Color, fn(f32, Color) -> Shape) = if frozen {
        (ctx.theme.text_chrome, play_shape)
    } else {
        (ctx.theme.icon_weak, pause_shape)
    };
    let glyph = el()
        .size(icon_size, icon_size)
        .shape(shape(icon_size, color));
    let mut btn = icon_button(
        key,
        ctx,
        a11y,
        help,
        size,
        4.0,
        false,
        glyph,
        PerfAction::Control(control),
    )
    .checked(frozen);
    if frozen {
        btn = btn.fill(ctx.theme.surface_2());
    }
    btn
}

pub(crate) fn export_icon_button<S: 'static>(
    key: &str,
    ctx: &PanelViewCtx<'_, S>,
    has_frames: bool,
    size: f32,
    icon_size: f32,
) -> El {
    let disabled = ctx.export_busy || !has_frames;
    let help = if ctx.export_busy {
        "Exporting performance trace…"
    } else if !has_frames {
        "No frame samples captured yet"
    } else {
        "Export JSON performance trace"
    };
    let ink = if disabled {
        ctx.theme.icon_weak.alpha(ctx.theme.icon_weak.a * 0.4)
    } else {
        ctx.theme.icon_weak
    };
    let glyph = el()
        .size(icon_size, icon_size)
        .shape(download_shape(icon_size, ink));
    icon_button(
        key,
        ctx,
        "Export performance trace",
        help,
        size,
        4.0,
        disabled,
        glyph,
        PerfAction::ExportTrace,
    )
}

pub(crate) fn dock_icon_button<S: 'static>(
    key: &str,
    ctx: &PanelViewCtx<'_, S>,
    target: PerfLayout,
    size: f32,
    icon_size: f32,
) -> El {
    let (a11y, help, shape): (&'static str, &'static str, fn(f32, Color) -> Shape) =
        if target.is_right() {
            (
                "Dock performance monitor right",
                "Dock to right sidebar",
                dock_right_shape,
            )
        } else {
            (
                "Dock performance monitor bottom",
                "Dock to bottom edge",
                dock_bottom_shape,
            )
        };
    let glyph = el()
        .size(icon_size, icon_size)
        .shape(shape(icon_size, ctx.theme.icon_weak));
    icon_button(
        key,
        ctx,
        a11y,
        help,
        size,
        4.0,
        false,
        glyph,
        PerfAction::SetLayout(target),
    )
}

/// Three crisp `20×20 pt` footer icon buttons in Column 1 (`Frame`):
/// auto-freeze trigger (bolt), clear rolling window (reset), and copy plain-text summary.
pub(crate) fn frame_footer_controls<S: 'static>(ctx: &PanelViewCtx<'_, S>, capture: Capture) -> El {
    let theme = &ctx.theme;
    let armed = capture == Capture::ArmedTrigger;
    let bolt_color = if armed { theme.amber } else { theme.icon_weak };
    let trig = icon_button(
        "ctl-trig",
        ctx,
        if armed {
            "Disarm auto-freeze on slow frame"
        } else {
            "Auto-freeze on slow frame"
        },
        "Auto-freeze on slow frame",
        20.0,
        4.0,
        false,
        el().size(12.0, 12.0).shape(bolt_shape(12.0, bolt_color)),
        PerfAction::Control(if armed { Control::Resume } else { Control::Arm }),
    )
    .checked(armed);

    let reset = icon_button(
        "ctl-reset",
        ctx,
        "Clear rolling window",
        "Clear rolling window",
        20.0,
        4.0,
        false,
        el().size(12.0, 12.0)
            .shape(reset_shape(12.0, theme.icon_weak)),
        PerfAction::Control(Control::Clear),
    );

    let copy = icon_button(
        "ctl-copy",
        ctx,
        "Copy plain-text summary",
        "Copy plain-text summary",
        20.0,
        4.0,
        false,
        el().size(12.0, 12.0)
            .shape(copy_shape(12.0, theme.icon_weak)),
        PerfAction::CopySummary,
    );

    row()
        .key("perf-controls")
        .gap(2.0)
        .items_center()
        .shrink_by(0.0)
        .child(trig)
        .child(reset)
        .child(copy)
}

fn toggle_and_close_buttons<S: 'static>(
    edge_key: &str,
    ctx: &PanelViewCtx<'_, S>,
    layout: PerfLayout,
    size: f32,
    icon_size: f32,
) -> (Option<El>, El) {
    let toggle = if ctx.forced_compact {
        None
    } else {
        let compact = layout.is_compact();
        let horizontal = layout.is_right();
        let next_layout = layout.toggle_compact();
        // Directional pure-vector chevron with zero `.rotate(...)` GPU layers:
        // - Bottom edge points up (expand) <-> down (collapse).
        // - Right edge points left (expand inward) <-> right (collapse outward) in LTR and
        //   mirrors automatically in RTL via a 2×-wide clipped strip (`Flow::Rtl` shifts
        //   `absolute(0, 0)` to `x = -icon_size`, exposing the mirrored half under `.clip_soft(0)`).
        let chev_glyph = if horizontal {
            let (ltr_dir, rtl_dir) = if compact {
                (ChevronDir::Left, ChevronDir::Right)
            } else {
                (ChevronDir::Right, ChevronDir::Left)
            };
            el().key([edge_key, "-toggle-glyph"].concat())
                .size(icon_size, icon_size)
                .clip_soft(0.0)
                .child(
                    el().absolute(0.0, 0.0)
                        .size(icon_size * 2.0, icon_size)
                        .shape(chevron_rtl_pair_shape(
                            icon_size,
                            ctx.theme.icon_weak,
                            ltr_dir,
                            rtl_dir,
                        )),
                )
        } else {
            let dir = if compact { ChevronDir::Up } else { ChevronDir::Down };
            el().key([edge_key, "-toggle-glyph"].concat())
                .size(icon_size, icon_size)
                .shape(chevron_shape(icon_size, ctx.theme.icon_weak, dir))
        };
        Some(
            icon_button(
                &[edge_key, "-toggle"].concat(),
                ctx,
                if compact {
                    "Expand performance panel"
                } else {
                    "Collapse performance panel to tape"
                },
                if compact {
                    "Expand full performance monitor"
                } else {
                    "Collapse to compact tape"
                },
                size,
                4.0,
                false,
                chev_glyph,
                PerfAction::SetLayout(next_layout),
            )
            .expanded(!compact),
        )
    };

    let close_glyph = el()
        .size(11.5, 11.5)
        .shape(close_shape(11.5, ctx.theme.icon_weak));
    let close_help = match ctx.close_shortcut_hint {
        Some(hint) => ["Hide performance monitor (", hint, ")"].concat(),
        None => "Hide performance monitor".to_owned(),
    };
    let close = icon_button(
        &[edge_key, "-close"].concat(),
        ctx,
        "Close performance monitor",
        close_help,
        size,
        4.0,
        false,
        close_glyph,
        PerfAction::Close,
    );
    (toggle, close)
}

/// Exact horizontal width of the pixel-locked bottom-edge dock (`[Dock?] [Pause] [Export?] [Toggle?] [Close]`).
pub(crate) fn bottom_dock_width<S: 'static>(ctx: &PanelViewCtx<'_, S>, include_dock: bool) -> f32 {
    let mut n = 2usize; // Pause + Close
    if include_dock {
        n += 1;
    }
    if ctx.export_enabled {
        n += 1;
    }
    if !ctx.forced_compact {
        n += 1;
    }
    (n as f32) * BOTTOM_CTL_SIZE + (n.saturating_sub(1) as f32) * 2.0
}

#[derive(Hash)]
struct DockMemoKey<'a> {
    layout: PerfLayout,
    saved_layout: PerfLayout,
    top_bits: u32,
    frozen: bool,
    export_enabled: bool,
    export_busy: bool,
    has_frames: bool,
    forced_compact: bool,
    close_hint: Option<&'a str>,
    action_sink_id: usize,
    theme: PerfTheme,
}

impl<'a> DockMemoKey<'a> {
    fn new<S: 'static>(ctx: &PanelViewCtx<'a, S>, layout: PerfLayout, top_bits: u32) -> Self {
        let w = &ctx.snapshot.window;
        Self {
            layout,
            saved_layout: ctx.saved_layout,
            top_bits,
            frozen: w.capture == Capture::Frozen,
            export_enabled: ctx.export_enabled,
            export_busy: ctx.export_busy,
            has_frames: w.has_frames(),
            forced_compact: ctx.forced_compact,
            close_hint: ctx.close_shortcut_hint,
            action_sink_id: ctx.on_action.identity(),
            theme: ctx.theme,
        }
    }
}

/// Pixel-locked bottom-edge chrome dock pinned flush-right in both `BottomFull` and `BottomTape`
/// so `[Pause] [Export] [Collapse/Expand] [Close]` keep identical horizontal coordinates across toggle.
pub(crate) fn pinned_bottom_dock<S: 'static>(
    ctx: &PanelViewCtx<'_, S>,
    layout: PerfLayout,
    top: f32,
) -> El {
    let w = &ctx.snapshot.window;
    let dock_ver = DockMemoKey::new(ctx, layout, f32_canon_bits(top));
    rune::memo("perf-bottom-controls", dock_ver, || {
        let is_full = layout == PerfLayout::BottomFull;
        let (toggle, close) =
            toggle_and_close_buttons("perf-bottom", ctx, layout, BOTTOM_CTL_SIZE, BOTTOM_CTL_ICON);
        let mut controls = row()
            .key("perf-bottom-controls")
            .pin(None, Some(top), Some(BOTTOM_CTL_RIGHT), None)
            .gap(2.0)
            .items_center()
            .shrink_by(0.0);
        if is_full {
            controls = controls.child(dock_icon_button(
                "bf-flip",
                ctx,
                PerfLayout::RightFull,
                BOTTOM_CTL_SIZE,
                12.0,
            ));
        }
        controls = controls.child(freeze_icon_button(
            if is_full { "ctl-pause" } else { "bt-freeze" },
            ctx,
            w.capture,
            BOTTOM_CTL_SIZE,
            11.0,
        ));
        if ctx.export_enabled {
            controls = controls.child(export_icon_button(
                if is_full { "ctl-export" } else { "bt-export" },
                ctx,
                w.has_frames(),
                BOTTOM_CTL_SIZE,
                12.5,
            ));
        }
        if let Some(t) = toggle {
            controls = controls.child(t);
        }
        controls.child(close)
    })
}

/// Exact horizontal width of the right-edge dock in `RightFull`.
pub(crate) fn right_full_dock_width<S: 'static>(ctx: &PanelViewCtx<'_, S>) -> f32 {
    let mut n = 3usize; // Dock + Pause + Close
    if ctx.export_enabled {
        n += 1;
    }
    if !ctx.forced_compact {
        n += 1;
    }
    (n as f32) * RIGHT_CTL_SIZE + (n.saturating_sub(1) as f32) * 2.0
}

/// Pinned right-edge dock for `RightFull` (`[Dock] [Pause] [Export?] [Collapse?] [Close]`) and
/// `RightTape` (`[Expand] [Close]`, or `[Dock] [Close]` when narrow auto-compact hides expand).
pub(crate) fn pinned_right_dock<S: 'static>(ctx: &PanelViewCtx<'_, S>, layout: PerfLayout) -> El {
    let w = &ctx.snapshot.window;
    let dock_ver = DockMemoKey::new(ctx, layout, 0);
    rune::memo("perf-right-controls", dock_ver, || {
        let is_full = layout == PerfLayout::RightFull;
        let (toggle, close) =
            toggle_and_close_buttons("perf-right", ctx, layout, RIGHT_CTL_SIZE, RIGHT_CTL_ICON);
        let mut controls = row()
            .key("perf-right-controls")
            .pin(None, Some(RIGHT_CTL_TOP), Some(RIGHT_CTL_RIGHT), None)
            .gap(2.0)
            .items_center()
            .shrink_by(0.0);
        if is_full {
            controls = controls.child(dock_icon_button(
                "rf-flip",
                ctx,
                PerfLayout::BottomFull,
                RIGHT_CTL_SIZE,
                11.0,
            ));
            controls = controls.child(freeze_icon_button(
                "ctl-pause",
                ctx,
                w.capture,
                RIGHT_CTL_SIZE,
                10.5,
            ));
            if ctx.export_enabled {
                controls = controls.child(export_icon_button(
                    "ctl-export",
                    ctx,
                    w.has_frames(),
                    RIGHT_CTL_SIZE,
                    11.5,
                ));
            }
        } else if ctx.forced_compact {
            let bottom_target = if ctx.saved_layout.is_compact() {
                PerfLayout::BottomTape
            } else {
                PerfLayout::BottomFull
            };
            controls = controls.child(dock_icon_button(
                "rt-flip",
                ctx,
                bottom_target,
                RIGHT_CTL_SIZE,
                11.0,
            ));
        }
        if let Some(t) = toggle {
            controls = controls.child(t);
        }
        controls.child(close)
    })
}
