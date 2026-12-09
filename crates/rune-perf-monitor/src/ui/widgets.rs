//! Shared whisper-ghost controls, recessed chart trays, status LEDs, and pure-vector [`Shape`]
//! icons for [`super::PerfPanel`] (requires no SVG/resvg feature).

use std::collections::hash_map::DefaultHasher;
use std::f32::consts::{FRAC_PI_2, PI};
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use rune::{Color, Direction, El, LineCap, LiveRegion, Shape, Tx, col, el, row, text};

use crate::ui::charts::{ChartOpts, PerfChartKind, StageMode, build_shape};
use crate::ui::dock::PerfLayout;
use crate::ui::observer::PerfObserverHandle;
use crate::ui::snapshot::{PanelSnapshot, VerdictKind};
use crate::ui::theme::{self, PerfTheme};
use crate::ui::{PerfAction, PerfAttribution, PerfByteGauge, PerfSpanEntry};
use crate::{Activity, Capture, Control};

type ActionCallback<S> = Rc<dyn Fn(&mut S, PerfAction, &mut Tx)>;

pub(crate) struct PanelViewCtx<'a, S: 'static> {
    pub title: &'a str,
    pub theme: PerfTheme,
    pub pub_rev: u64,
    pub snapshot: Rc<PanelSnapshot>,
    pub observer: PerfObserverHandle,
    pub budget_ms: f32,
    pub live_bars: bool,
    pub stage_mode: StageMode,
    pub attribution: PerfAttribution<'a>,
    pub export_enabled: bool,
    pub export_busy: bool,
    pub viewport: [f32; 2],
    pub avail_height: Option<f32>,
    pub forced_compact: bool,
    pub close_shortcut_hint: Option<&'a str>,
    pub on_action: ActionCallback<S>,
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
        base.shape_with(move |size, scale| build_shape(kind, &snap, &theme, size, scale, &opts))
    }
}

pub(crate) fn chart_tray(key: &str, theme: &PerfTheme, radius: f32, pad: f32, child: El) -> El {
    let inner_r = (radius - pad).max(1.0);
    col()
        .key(key)
        .fill(theme.surface_1)
        .border(0.5, theme.border_weak)
        .radius(radius)
        .px(pad)
        .py(pad)
        .clip_rounded(radius)
        .child(
            col()
                .w_full()
                .h_full()
                .grow(1.0)
                .min_w(0.0)
                .min_h(0.0)
                .radius(inner_r)
                .clip_rounded(inner_r)
                .child(child),
        )
}

pub(crate) fn led_dot(
    key: &str,
    theme: &PerfTheme,
    verdict: VerdictKind,
    activity: Activity,
) -> El {
    let (fill, status_lbl) = if verdict == VerdictKind::Breach {
        (theme.vermilion, "Budget breach")
    } else if matches!(activity, Activity::PhantomWake { .. }) {
        (theme.amber, "Phantom wake detected")
    } else if verdict == VerdictKind::Warming {
        (theme.led_neutral, "Warming up")
    } else {
        (theme.led_neutral, "Within budget")
    };
    el().key(key)
        .role("status")
        .live_region(LiveRegion::Off)
        .label_static(status_lbl)
        .size(5.0, 5.0)
        .radius(2.5)
        .fill(fill)
        .shrink_by(0.0)
}

#[inline]
pub(crate) fn f32_canon_bits(v: f32) -> u32 {
    (if v == 0.0 { 0.0 } else { v }).to_bits()
}

pub(crate) fn hash_spans(spans: &[PerfSpanEntry<'_>]) -> u64 {
    let mut h = DefaultHasher::new();
    spans.len().hash(&mut h);
    for sp in spans {
        sp.name.hash(&mut h);
        sp.stage.hash(&mut h);
        sp.duration_us.hash(&mut h);
        sp.share_pct.map(f32_canon_bits).hash(&mut h);
    }
    h.finish()
}

pub(crate) fn hash_gauges(gauges: &[PerfByteGauge<'_>]) -> u64 {
    let mut h = DefaultHasher::new();
    gauges.len().hash(&mut h);
    for g in gauges {
        g.name.hash(&mut h);
        g.bytes.hash(&mut h);
        g.detail.hash(&mut h);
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
    let cb = Rc::clone(&ctx.on_action);
    let active = toggle == Some(true);
    let fg = if active {
        active_color.unwrap_or(theme.text_chrome)
    } else {
        theme.text_muted
    };
    let mut btn = row()
        .key(key)
        .role("button")
        .label_static(a11y_label)
        .help(help);
    if let Some(checked) = toggle {
        btn = btn.checked(checked);
    }
    btn.focusable(true)
        .press_on_return()
        .focus_ring(1.5, 1.0, theme.focus_ring)
        .h(18.0)
        .px(4.0)
        .radius(3.0)
        .items_center()
        .hover(theme.surface_hover)
        .press(theme.surface_press)
        .hover_motion(rune::tok::motion::INSTANT, rune::tok::motion::INSTANT_EXIT)
        .shrink_by(0.0)
        .on_press_tx(move |s: &mut S, tx: &mut Tx| cb(s, action, tx))
        .child(
            text(label)
                .font(if active {
                    theme::typo::META_MED
                } else {
                    theme::typo::META
                })
                .color(fg)
                .opacity(if active { 0.98 } else { 0.82 })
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
        .size(size, size)
        .radius(radius)
        .center()
        .shrink_by(0.0)
        .disabled(disabled)
        .focusable(!disabled)
        .focus_ring(1.5, 1.0, theme.focus_ring);
    if disabled {
        btn = btn.opacity(0.4);
    } else {
        let cb = Rc::clone(&ctx.on_action);
        btn = btn
            .press_on_return()
            .hover(theme.surface_hover)
            .press(theme.surface_press)
            .hover_motion(rune::tok::motion::INSTANT, rune::tok::motion::INSTANT_EXIT)
            .on_press_tx(move |s: &mut S, tx: &mut Tx| cb(s, action, tx));
    }
    btn.child(glyph)
}

/// Pure-vector symmetric upward chevron drawn via [`Shape`] so the UI compiles and renders
/// cleanly without SVG/resvg. Rotating by `±FRAC_PI_2` with [`El::mirror_in_rtl`] gives crisp
/// left/right chevrons that automatically mirror under `Flow::Rtl`.
fn chevron_shape(size: f32, color: Color) -> Shape {
    // 7×3 span inside a 16×16 box (~99° obtuse angle, centered at (8, 8)).
    let s = size / 16.0;
    let pts = vec![[4.5 * s, 9.5 * s], [8.0 * s, 6.5 * s], [11.5 * s, 9.5 * s]];
    Shape::new().stroke_with(pts, false, 1.0, LineCap::Round, color)
}

fn close_shape(size: f32, color: Color) -> Shape {
    let m = size * 0.27;
    let hi = size - m;
    Shape::new()
        .line([m, m], [hi, hi], 1.0, LineCap::Round, color)
        .line([hi, m], [m, hi], 1.0, LineCap::Round, color)
}

fn download_shape(size: f32, color: Color) -> Shape {
    let c = size * 0.5;
    let top = size * 0.18;
    let tip = size * 0.64;
    let arm = size * 0.22;
    let base = size * 0.82;
    let edge = size * 0.2;
    Shape::new()
        .line([c, top], [c, tip], 1.2, LineCap::Round, color)
        .stroke_with(
            vec![[c - arm, tip - arm], [c, tip], [c + arm, tip - arm]],
            false,
            1.2,
            LineCap::Round,
            color,
        )
        .line(
            [edge, base],
            [size - edge, base],
            1.2,
            LineCap::Round,
            color,
        )
}

fn pause_shape(size: f32, color: Color) -> Shape {
    let top = size * 0.24;
    let bot = size * 0.76;
    let lx = size * 0.36;
    let rx = size * 0.64;
    Shape::new()
        .line([lx, top], [lx, bot], 1.4, LineCap::Round, color)
        .line([rx, top], [rx, bot], 1.4, LineCap::Round, color)
}

fn play_shape(size: f32, color: Color) -> Shape {
    let lx = size * 0.32;
    let rx = size * 0.76;
    let top = size * 0.24;
    let bot = size * 0.76;
    let mid = size * 0.5;
    Shape::new().fill(vec![[lx, top], [rx, mid], [lx, bot]], color)
}

pub(crate) fn freeze_icon_button<S: 'static>(
    key: &str,
    ctx: &PanelViewCtx<'_, S>,
    capture: Capture,
    size: f32,
    icon_size: f32,
) -> El {
    let frozen = capture == Capture::Frozen;
    let color = if frozen {
        ctx.theme.text_chrome
    } else {
        ctx.theme.icon_weak
    };
    let glyph = el().size(icon_size, icon_size).shape(if frozen {
        play_shape(icon_size, color)
    } else {
        pause_shape(icon_size, color)
    });
    icon_button(
        key,
        ctx,
        if frozen {
            "Resume live capture"
        } else {
            "Freeze capture"
        },
        if frozen {
            "Resume live capture"
        } else {
            "Freeze window capture and memory view"
        },
        size,
        4.0,
        false,
        glyph,
        PerfAction::Control(if frozen {
            Control::Resume
        } else {
            Control::Freeze
        }),
    )
    .checked(frozen)
}

pub(crate) fn export_icon_button<S: 'static>(
    key: &str,
    ctx: &PanelViewCtx<'_, S>,
    has_frames: bool,
    compact: bool,
    size: f32,
) -> El {
    let disabled = ctx.export_busy || !has_frames;
    let icon_size = if compact { 13.0 } else { 12.0 };
    let help = if ctx.export_busy {
        "Exporting performance trace…"
    } else if !has_frames {
        "No frame samples captured yet"
    } else {
        "Export JSON performance trace"
    };
    let glyph = el()
        .size(icon_size, icon_size)
        .shape(download_shape(icon_size, ctx.theme.icon_weak));
    icon_button(
        key,
        ctx,
        "Export performance trace",
        help,
        size,
        if compact { 4.0 } else { 3.0 },
        disabled,
        glyph,
        PerfAction::ExportTrace,
    )
}

pub(crate) fn pinned_card_controls<S: 'static>(
    edge_key: &str,
    ctx: &PanelViewCtx<'_, S>,
    layout: PerfLayout,
    pin: (Option<f32>, Option<f32>, Option<f32>, Option<f32>),
    size: f32,
    icon_size: f32,
) -> El {
    let mut controls = row()
        .key(format!("{edge_key}-controls"))
        .pin(pin.0, pin.1, pin.2, pin.3)
        .gap(2.0)
        .items_center()
        .shrink_by(0.0);

    if !ctx.forced_compact {
        let compact = layout.is_compact();
        let horizontal = layout.is_right();
        let next_layout = layout.toggle_compact();
        // Symmetric up-chevron base: bottom rotates 0 (up) <-> PI (down); right rotates
        // -PI/2 (left, inward) <-> +PI/2 (right, outward) and mirrors to +PI/2 <-> -PI/2 in RTL.
        let angle = match (horizontal, compact) {
            (false, true) => 0.0,
            (false, false) => PI,
            (true, true) => -FRAC_PI_2,
            (true, false) => FRAC_PI_2,
        };
        let mut chev_glyph = el()
            .key(format!("{edge_key}-toggle-glyph"))
            .size(icon_size, icon_size)
            .origin(0.5, 0.5)
            .rotate(angle)
            .motion(rune::tok::motion::SNAP)
            .shape(chevron_shape(icon_size, ctx.theme.icon_weak));
        if horizontal {
            chev_glyph = chev_glyph.mirror_in_rtl();
        }
        let toggle_btn = icon_button(
            &format!("{edge_key}-toggle"),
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
        .expanded(!compact);
        controls = controls.child(toggle_btn);
    }

    let close_glyph = el()
        .size(12.0, 12.0)
        .shape(close_shape(12.0, ctx.theme.icon_weak));
    let close_help = match ctx.close_shortcut_hint {
        Some(hint) => format!("Hide performance monitor ({hint})"),
        None => "Hide performance monitor".to_owned(),
    };
    let close_btn = icon_button(
        &format!("{edge_key}-close"),
        ctx,
        "Close performance monitor",
        close_help,
        size,
        4.0,
        false,
        close_glyph,
        PerfAction::Close,
    );

    controls.child(close_btn)
}

pub(crate) fn capture_controls<S: 'static>(
    ctx: &PanelViewCtx<'_, S>,
    capture: Capture,
    has_frames: bool,
    tight: bool,
) -> El {
    let theme = &ctx.theme;
    let armed = capture == Capture::ArmedTrigger;
    let frozen = capture == Capture::Frozen;
    let mut bar = row()
        .key("perf-controls")
        .gap(if tight { 1.0 } else { 2.0 })
        .items_center()
        .shrink_by(0.0)
        .child(ghost_button(
            "ctl-trig",
            ctx,
            if armed { "Armed" } else { "Trig" },
            if armed {
                "Disarm breach freeze trigger"
            } else {
                "Arm breach freeze trigger"
            },
            if armed {
                "Disarm breach freeze trigger"
            } else {
                "Arm freeze on next frame at or above budget"
            },
            Some(armed),
            armed.then_some(theme.amber),
            PerfAction::Control(if armed { Control::Resume } else { Control::Arm }),
        ));
    if !tight {
        bar = bar.child(sep_dot("ctl-sep-1", theme));
    }
    bar = bar.child(ghost_button(
        "ctl-pause",
        ctx,
        if frozen { "Resume" } else { "Pause" },
        if frozen {
            "Resume live capture"
        } else {
            "Freeze capture"
        },
        if frozen {
            "Resume live capture"
        } else {
            "Freeze window capture and memory view"
        },
        Some(frozen),
        None,
        PerfAction::Control(if frozen {
            Control::Resume
        } else {
            Control::Freeze
        }),
    ));
    if !tight {
        bar = bar.child(sep_dot("ctl-sep-2", theme));
    }
    bar = bar.child(ghost_button(
        "ctl-reset",
        ctx,
        "Reset",
        "Reset performance counters",
        "Clear rolling latency window and stage averages",
        None,
        None,
        PerfAction::Control(Control::Clear),
    ));
    if !tight {
        bar = bar.child(sep_dot("ctl-sep-3", theme));
    }
    bar = bar.child(ghost_button(
        "ctl-copy",
        ctx,
        "Copy",
        "Copy performance summary",
        "Copy plain-text performance summary",
        None,
        None,
        PerfAction::CopySummary,
    ));
    if ctx.export_enabled {
        bar = bar.child(export_icon_button(
            "ctl-export",
            ctx,
            has_frames,
            false,
            18.0,
        ));
    }
    bar
}

pub(crate) fn slot_action_link<S: 'static>(
    key_prefix: &str,
    ctx: &PanelViewCtx<'_, S>,
    target: PerfLayout,
    compact_label: bool,
    reserve_w: f32,
) -> El {
    let (label, a11y, help) = if target.is_right() {
        (
            if compact_label { "Right" } else { "Dock right" },
            "Dock performance monitor right",
            "Move performance monitor to trailing right edge",
        )
    } else {
        (
            "Bottom",
            "Dock performance monitor bottom",
            "Move performance monitor to bottom edge",
        )
    };
    let mut r = row()
        .key(format!("{key_prefix}-actions"))
        .gap(4.0)
        .items_center()
        .shrink_by(0.0)
        .child(ghost_button(
            &format!("{key_prefix}-flip"),
            ctx,
            label,
            a11y,
            help,
            None,
            None,
            PerfAction::SetLayout(target),
        ));
    if reserve_w > 0.0 {
        r = r.child(el().size(reserve_w, 1.0).shrink_by(0.0));
    }
    r
}
