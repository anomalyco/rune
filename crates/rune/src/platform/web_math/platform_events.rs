//! Parsing and state-change checks for browser platform events (`init`, `viewport`, `motion`,
//! `transparency`, `languages`, `primary_pointer`, `contrast`, `focus`, `visibility`). Kept out of
//! `platform/web/input.rs`, which only compiles on `wasm32`, so the change-detection and startup
//! snapshot rules run in headless Rust tests.
#![cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]

use crate::app::SharedCore;
use crate::runtime::{AppDriver, RuntimeCore};

pub(crate) use crate::runtime::PrimaryPointer;

pub(crate) fn parse_primary_pointer(event: &rune_json::Value) -> PrimaryPointer {
    match (event["hover"].as_bool(), event["coarse"].as_bool()) {
        (Some(false), Some(true)) => PrimaryPointer::Touch,
        (Some(false), _) => PrimaryPointer::NoHover,
        _ => PrimaryPointer::Hover,
    }
}

pub(crate) fn parse_visual_viewport(value: &rune_json::Value) -> Option<[f32; 3]> {
    let v = value.as_array()?;
    let (top, bottom, layout_h) = (
        v.first()?.as_f64()? as f32,
        v.get(1)?.as_f64()? as f32,
        v.get(2)?.as_f64()? as f32,
    );
    (top.is_finite() && bottom.is_finite() && layout_h.is_finite() && layout_h > 0.0 && bottom > top).then_some([top, bottom, layout_h])
}

/// Parses the 8 browser `forced-colors` system colour RGB triples:
/// Canvas, CanvasText, Highlight, HighlightText, GrayText, ButtonFace, ButtonText, LinkText.
pub(crate) fn parse_contrast(value: &rune_json::Value) -> Option<crate::SystemContrast> {
    let list = value.as_array()?;
    if list.len() != 8 {
        return None;
    }
    let color = |c: &rune_json::Value| {
        let d = |i: usize| crate::color::srgb_decode(c[i].as_f64().unwrap_or(0.0) as f32 / 255.0);
        crate::Color { r: d(0), g: d(1), b: d(2), a: 1.0 }
    };
    Some(crate::SystemContrast {
        window: color(&list[0]),
        text: color(&list[1]),
        highlight: color(&list[2]),
        highlight_text: color(&list[3]),
        disabled: color(&list[4]),
        button: color(&list[5]),
        button_text: color(&list[6]),
        link: color(&list[7]),
    })
}

pub(crate) fn parse_languages(value: &rune_json::Value) -> Vec<String> {
    value
        .as_array()
        .map(|list| list.iter().filter_map(|v| v.as_str()).map(str::to_owned).collect())
        .unwrap_or_default()
}

pub(crate) fn apply_motion(rt: &mut RuntimeCore, event: &rune_json::Value) -> bool {
    rt.set_system_reduced_motion(event["reduced"].as_bool().unwrap_or(false))
}

pub(crate) fn apply_transparency(rt: &mut RuntimeCore, event: &rune_json::Value) -> bool {
    rt.set_system_reduced_transparency(event["reduced"].as_bool().unwrap_or(false))
}

pub(crate) fn apply_fullscreen(rt: &mut RuntimeCore, event: &rune_json::Value) -> bool {
    let active = event["active"].as_bool().unwrap_or(false);
    if rt.is_full_screen() == active {
        return false;
    }
    rt.set_full_screen(active);
    true
}

pub(crate) fn parse_shortcuts_inhibit_status(event: &rune_json::Value) -> crate::ShortcutsInhibitStatus {
    match event["status"].as_str() {
        Some("active") => crate::ShortcutsInhibitStatus::Active,
        Some("permission_required") => crate::ShortcutsInhibitStatus::PermissionRequired,
        Some("unsupported") => crate::ShortcutsInhibitStatus::Unsupported,
        _ => crate::ShortcutsInhibitStatus::Inactive,
    }
}

pub(crate) fn apply_shortcuts_inhibit(rt: &mut RuntimeCore, event: &rune_json::Value) -> bool {
    rt.sync_shortcuts_inhibit_status(parse_shortcuts_inhibit_status(event))
}

pub(crate) fn apply_contrast(rt: &mut RuntimeCore, event: &rune_json::Value) -> bool {
    let colors = parse_contrast(&event["colors"]);
    let increased = event["increased"].as_bool().unwrap_or(false) || colors.is_some();
    let colors_changed = rt.set_system_contrast(colors);
    let increased_changed = rt.set_system_increased_contrast(increased);
    colors_changed || increased_changed
}

pub(crate) fn parse_text_scale(value: &rune_json::Value) -> f32 {
    value
        .as_f64()
        .and_then(crate::platform::text_scale::from_f64)
        .unwrap_or(crate::platform::text_scale::DEFAULT)
}

pub(crate) fn apply_text_scale(rt: &mut RuntimeCore, event: &rune_json::Value) -> bool {
    rt.set_system_text_scale(parse_text_scale(&event["scale"]))
}

pub(crate) fn apply_languages(rt: &mut RuntimeCore, event: &rune_json::Value) -> bool {
    rt.set_languages(parse_languages(&event["languages"]))
}

#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) fn parse_clock_change(event: &rune_json::Value) -> Option<crate::ClockChangeKind> {
    match event["change"].as_str()? {
        "time_zone" => Some(crate::ClockChangeKind::TimeZoneChanged),
        "system_clock" => Some(crate::ClockChangeKind::SystemClockAdjusted),
        "significant_time" => Some(crate::ClockChangeKind::SignificantTimeChange),
        _ => None,
    }
}

#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) fn apply_clock_change(
    rt: &mut RuntimeCore,
    app: &mut dyn AppDriver,
    event: &rune_json::Value,
) -> bool {
    let Some(kind) = parse_clock_change(event) else {
        return false;
    };
    rt.notify_clock_change_with_driver(app, kind);
    true
}

pub(crate) fn parse_hour_cycle(value: &rune_json::Value) -> Option<crate::HourCycle> {
    value.as_str().and_then(rune_core::hour_cycle::from_intl_hour_cycle)
}

pub(crate) fn apply_hour_cycle(rt: &mut RuntimeCore, event: &rune_json::Value) -> bool {
    let Some(cycle) = parse_hour_cycle(&event["hourCycle"]) else { return false };
    let changed = rt.apply_os_hour_cycle_event(cycle);
    #[cfg(target_arch = "wasm32")]
    crate::platform::hour_cycle::store_web_cached(cycle);
    changed
}

/// Parses a normalized browser host-page caret blink payload (`{ mode: "system" | "off" | "period",
/// onMs?, offMs? }`) emitted by `platform.js`.
pub(crate) fn parse_caret_blink(value: &rune_json::Value) -> Option<crate::CaretBlinkRate> {
    use crate::platform::caret_blink::CaretBlinkTiming;
    use std::time::Duration;
    match value["mode"].as_str()? {
        "system" => Some(crate::CaretBlinkRate::System),
        "off" => Some(crate::CaretBlinkRate::Off),
        "period" => {
            let on_ms = value["onMs"].as_f64()?;
            let off_ms = value["offMs"].as_f64().unwrap_or(on_ms);
            match CaretBlinkTiming::from_millis(on_ms, off_ms) {
                Some(t) => Some(crate::CaretBlinkRate::Period {
                    on: Duration::from_secs_f64(t.on),
                    off: Duration::from_secs_f64(t.off),
                }),
                None => Some(crate::CaretBlinkRate::Off),
            }
        }
        _ => None,
    }
}

/// Applies a browser host-page caret blink payload, preserving any process-wide Rust
/// [`crate::set_caret_blink_rate`] override.
pub(crate) fn apply_caret_blink(rt: &mut RuntimeCore, value: &rune_json::Value) -> bool {
    use crate::platform::caret_blink::CaretBlinkTiming;
    let Some(rate) = parse_caret_blink(value) else { return false };
    let host_override = rate.override_timing();
    #[cfg(target_arch = "wasm32")]
    crate::platform::caret_blink::store_web_cached(host_override);
    let host_timing = host_override.unwrap_or(Some(CaretBlinkTiming::DEFAULT));
    let effective = rune_core::runtime_pods::caret_blink::resolve_caret_blink(host_timing);
    rt.set_system_caret_blink(effective)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FocusChange {
    pub focused: bool,
    pub changed: bool,
}

pub(crate) fn apply_focus(
    rt: &mut RuntimeCore,
    app: &mut dyn AppDriver,
    event: &rune_json::Value,
) -> FocusChange {
    let focused = event["focused"].as_bool().unwrap_or(false);
    let changed = rt.window_focus(app, focused);
    FocusChange { focused, changed }
}

/// What the web host must do after applying a `visibility` (or `init`) visibility payload.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum VisibilityAction {
    /// Visibility and focus already matched runtime state: skip frame and redraw.
    NoOp,
    /// Window stayed visible, and focus transitioned to true: request redraw.
    Redraw,
    /// Window transitioned from visible to hidden: reset input, commit one frame, and rest.
    Hide,
    /// Window transitioned from hidden to visible: settle animations and request redraw.
    Show,
}

pub(crate) fn apply_visibility(
    rt: &mut RuntimeCore,
    app: &mut dyn AppDriver,
    shared: &SharedCore,
    event: &rune_json::Value,
) -> VisibilityAction {
    apply_visibility_scoped(rt, app, shared, None, event)
}

/// Like [`apply_visibility`], but when `own_visible` is `Some` (a canvas hosted in a separate
/// same-origin document such as a `window.open` popup), reads and updates `*own_visible` instead
/// of mutating the opener's `SharedCore::is_visible()`.
pub(crate) fn apply_visibility_scoped(
    rt: &mut RuntimeCore,
    app: &mut dyn AppDriver,
    shared: &SharedCore,
    own_visible: Option<&mut bool>,
    event: &rune_json::Value,
) -> VisibilityAction {
    let visible = event["visible"].as_bool().unwrap_or(false);
    let focused = event["focused"].as_bool().unwrap_or(false);
    let host_visible = own_visible.as_deref().copied().unwrap_or_else(|| shared.is_visible());
    let was_visible = if rt.stats.commits > 0 { rt.live_visible() } else { host_visible };
    if visible == was_visible {
        if let Some(slot) = own_visible {
            *slot = visible;
        }
        return if visible && focused && rt.window_focus(app, true) {
            VisibilityAction::Redraw
        } else {
            VisibilityAction::NoOp
        };
    }
    if let Some(slot) = own_visible {
        *slot = visible;
    } else {
        shared.set_visible(visible);
    }
    rt.set_live_visible(app, visible);
    if !visible {
        return VisibilityAction::Hide;
    }
    rt.settle_reveal();
    if focused {
        rt.window_focus(app, true);
    }
    VisibilityAction::Show
}

/// What the web host must do after applying a combined startup `init` snapshot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum InitAction {
    /// No startup field changed and the tab stayed visible: skip frame and redraw.
    NoOp,
    /// At least one startup field changed while visible: commit one frame and request a redraw.
    CommitFrame,
    /// The tab started hidden: reset input, commit one frame, and rest.
    CommitHidden,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct InitOutcome {
    pub action: InitAction,
    pub focus: FocusChange,
    pub clear_presented: bool,
}

/// Applies the runtime-side fields of a startup `init` snapshot (`motion`, `contrast`, `focus`,
/// `visibility`) alongside the host's `viewport_changed` and `pointer_changed` results, returning
/// the single host action to take.
pub(crate) fn apply_init(
    rt: &mut RuntimeCore,
    app: &mut dyn AppDriver,
    shared: &SharedCore,
    event: &rune_json::Value,
    viewport_changed: bool,
    pointer_changed: bool,
) -> InitOutcome {
    apply_init_scoped(rt, app, shared, None, event, viewport_changed, pointer_changed)
}

/// Like [`apply_init`], isolating document visibility into `own_visible` when provided.
pub(crate) fn apply_init_scoped(
    rt: &mut RuntimeCore,
    app: &mut dyn AppDriver,
    shared: &SharedCore,
    mut own_visible: Option<&mut bool>,
    event: &rune_json::Value,
    viewport_changed: bool,
    pointer_changed: bool,
) -> InitOutcome {
    let mut needs_frame = viewport_changed || pointer_changed;
    needs_frame |= apply_motion(rt, event);
    needs_frame |= rt.set_system_reduced_transparency(
        event["reducedTransparency"].as_bool().unwrap_or(false),
    );
    needs_frame |= apply_contrast(rt, event);
    needs_frame |= rt.set_system_text_scale(parse_text_scale(&event["textScale"]));
    needs_frame |= apply_caret_blink(rt, &event["caretBlink"]);
    let focus = apply_focus(rt, app, event);
    needs_frame |= focus.changed;
    let vis = apply_visibility_scoped(rt, app, shared, own_visible.as_deref_mut(), event);
    let is_visible = own_visible.as_deref().copied().unwrap_or_else(|| shared.is_visible());
    let (action, clear_presented) = match vis {
        VisibilityAction::Hide => (InitAction::CommitHidden, true),
        VisibilityAction::Show => (InitAction::CommitFrame, true),
        VisibilityAction::Redraw => (InitAction::CommitFrame, false),
        VisibilityAction::NoOp if !is_visible => {
            rt.set_live_visible(app, false);
            (InitAction::CommitHidden, true)
        }
        VisibilityAction::NoOp => (
            if needs_frame { InitAction::CommitFrame } else { InitAction::NoOp },
            false,
        ),
    };
    InitOutcome { action, focus, clear_presented }
}

#[cfg(test)]
#[path = "platform_events_tests.rs"]
mod tests;
