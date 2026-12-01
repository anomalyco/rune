//! Shared event translation used by desktop windows (`window::host`), window-backed overlays
//! (`overlay`) and the web host (`platform::web`), so input units, modifiers, gestures, IME and
//! keyboard routing stay identical across hosts. Host-neutral `*_core` functions operate on plain
//! Rune values so both winit and DOM-bridge callers share one translation and unit tests run
//! natively.

use std::ops::Range;

use winit::dpi::{LogicalPosition, LogicalSize};
use winit::event::{ElementState, Ime as WIme, MouseScrollDelta, TouchPhase};
use winit::keyboard::{ModifiersState, PhysicalKey};
use winit::window::Window;

use crate::edit::Ime;
use crate::runtime::{AppDriver, RuntimeCore, Unhandled};
use crate::window::{consumed_mods, key_base, map_key_event, map_mods, platform_text};

/// Host-neutral key input over plain Rune types.
pub(crate) struct KeyInput {
    pub physical: Option<crate::PhysicalKeyCode>,
    pub logical: Option<crate::KeyEvent>,
    pub base: Option<char>,
    pub mods: crate::Mods,
    pub pressed: bool,
    pub repeat: bool,
    pub unhandled: Option<Unhandled>,
    /// The platform text for the key (`PhysicalInput::Key::text`).
    pub text: Option<String>,
    /// The modifiers the platform spent producing `text`.
    pub consumed_mods: crate::Mods,
}

/// Host-neutral wheel input in window points (before dividing by `rt.zoom()`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct WheelInput {
    pub dx: f32,
    pub dy: f32,
    /// Vertical wheel ticks (notches) for line-delta wheels, independent of OS scroll-lines
    /// scaling; `None` for pixel-precise deltas or Shift-turned horizontal wheels.
    pub ticks: Option<f32>,
    pub mods: crate::Mods,
    pub phase: crate::GesturePhase,
    pub precise: bool,
    pub notch: bool,
    /// Whether Ctrl+wheel tries `pinch_wheel` before scrolling.
    pub pinch: bool,
}

/// How [`wheel_core`] handled a wheel input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WheelOutcome {
    /// Delivered to an `on_magnify` handler via Ctrl+wheel pinch.
    Pinched,
    /// Delivered as a `WheelEvent` (or pointer-less phase boundary notification).
    Scrolled,
    /// No pointer and no pointer-less phase boundary to report.
    Ignored,
}

/// Host-neutral mouse button input at view point `(x, y)`.
#[derive(Clone, Copy, Debug)]
#[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
pub(crate) struct MouseButtonInput {
    pub x: f32,
    pub y: f32,
    pub button: crate::PointerButton,
    pub pressed: bool,
    pub mods: crate::Mods,
    pub ctrl_click_is_secondary: bool,
    pub queue_mods_on_primary_down: bool,
}

/// Resolved mouse button action after macOS Ctrl+click mapping.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
pub(crate) enum ButtonAction {
    PrimaryDown,
    PrimaryUp,
    SecondaryDown,
    SecondaryUp,
    OtherDown(crate::PointerButton),
    OtherUp(crate::PointerButton),
}

/// Converts physical surface pixels into view points (dividing by `rt.input_scale()` = scale × zoom).
#[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
pub(crate) fn physical_point(rt: &RuntimeCore, x: f64, y: f64) -> (f32, f32) {
    let scale = rt.input_scale();
    (x as f32 / scale, y as f32 / scale)
}

/// Converts logical window points (CSS pixels on web) into view points (dividing by `rt.zoom()`).
#[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
pub(crate) fn window_point(rt: &RuntimeCore, x: f32, y: f32) -> (f32, f32) {
    let zoom = rt.zoom();
    (x / zoom, y / zoom)
}

/// Classifies a mouse button press/release, turning primary Ctrl+click into a secondary click
/// when `ctrl_click_is_secondary` is true (macOS) and pairing its release via `control_click`.
#[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
pub(crate) fn mouse_button_action(
    button: crate::PointerButton,
    pressed: bool,
    ctrl_held: bool,
    ctrl_click_is_secondary: bool,
    control_click: &mut bool,
) -> ButtonAction {
    match button {
        crate::PointerButton::Primary => {
            if pressed {
                *control_click = ctrl_click_is_secondary && ctrl_held;
            }
            let secondary = *control_click;
            if !pressed {
                *control_click = false;
            }
            match (pressed, secondary) {
                (true, true) => ButtonAction::SecondaryDown,
                (false, true) => ButtonAction::SecondaryUp,
                (true, false) => ButtonAction::PrimaryDown,
                (false, false) => ButtonAction::PrimaryUp,
            }
        }
        crate::PointerButton::Secondary => {
            if pressed { ButtonAction::SecondaryDown } else { ButtonAction::SecondaryUp }
        }
        other => {
            if pressed { ButtonAction::OtherDown(other) } else { ButtonAction::OtherUp(other) }
        }
    }
}

/// Dispatches a host-neutral mouse button event through the runtime, returning the resolved
/// [`ButtonAction`] so callers can run host-specific side effects.
#[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
pub(crate) fn mouse_button_core(
    rt: &mut RuntimeCore,
    app: &mut dyn AppDriver,
    input: MouseButtonInput,
    control_click: &mut bool,
) -> ButtonAction {
    let action = mouse_button_action(
        input.button,
        input.pressed,
        input.mods.ctrl,
        input.ctrl_click_is_secondary,
        control_click,
    );
    match action {
        ButtonAction::PrimaryDown => {
            rt.pointer_down(app, input.x, input.y);
            if input.queue_mods_on_primary_down {
                rt.physical_input(crate::PhysicalInput::Modifiers(input.mods));
            }
        }
        ButtonAction::PrimaryUp => rt.pointer_up(app, input.x, input.y),
        ButtonAction::SecondaryDown => rt.secondary_down(input.x, input.y),
        ButtonAction::SecondaryUp => rt.secondary_up(app, input.x, input.y),
        ButtonAction::OtherDown(b) => rt.button_down(app, input.x, input.y, b),
        ButtonAction::OtherUp(b) => rt.button_up(app, input.x, input.y, b),
    }
    action
}

/// When a web input event should activate the browser's editing proxy (`bridge.js::activate`)
/// after its immediate frame commits.
#[cfg(any(target_arch = "wasm32", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WebActivate {
    /// Leave DOM focus alone.
    Never,
    /// Activate the editing proxy (or the canvas outside document mode when no field is focused).
    Always,
    /// Activate only when the committed frame has an editable text field focused, so a mouse
    /// release handler that calls `Tx::focus` moves DOM focus to the proxy without disturbing
    /// DOM focus on ordinary releases.
    IfFieldFocused,
}

#[cfg(any(target_arch = "wasm32", test))]
impl WebActivate {
    /// Resolves whether `sync_input` should call `activate()` for the post-frame runtime state.
    /// Never steals DOM focus while a pop-up menu is open.
    pub(crate) fn should_activate(self, rt: &RuntimeCore) -> bool {
        if rt.popup_menu().is_some() {
            return false;
        }
        match self {
            Self::Never => false,
            Self::Always => true,
            Self::IfFieldFocused => rt.web_has_editable_focus(),
        }
    }
}

/// Returns how a web mouse button action should activate DOM focus after its immediate frame.
#[cfg(any(target_arch = "wasm32", test))]
pub(crate) fn web_mouse_activate(action: ButtonAction) -> WebActivate {
    match action {
        ButtonAction::PrimaryDown => WebActivate::Always,
        ButtonAction::PrimaryUp => WebActivate::IfFieldFocused,
        ButtonAction::SecondaryDown
        | ButtonAction::SecondaryUp
        | ButtonAction::OtherDown(_)
        | ButtonAction::OtherUp(_) => WebActivate::Never,
    }
}

/// Returns how a web touch release (`TouchPhase::Ended`) should activate DOM focus after its
/// immediate frame. Lifting a finger after a long press (`ended_in_menu`) or while a pop-up menu
/// is open leaves DOM focus alone so `[data-rune-menu]` keeps focus.
#[cfg(any(target_arch = "wasm32", test))]
pub(crate) fn web_touch_end_activate(rt: &RuntimeCore, document: bool, ended_in_menu: bool) -> WebActivate {
    if ended_in_menu || rt.popup_menu().is_some() {
        return WebActivate::Never;
    }
    if !document || rt.has_focus() {
        WebActivate::Always
    } else {
        // Focus now lands on tap-up rather than touch-down, so in document mode check after the
        // tap's frame commits whether it focused an editable field.
        WebActivate::IfFieldFocused
    }
}

/// Maps a winit touch/gesture phase to Rune's `GesturePhase`.
pub(crate) fn gesture_phase(phase: TouchPhase) -> crate::GesturePhase {
    match phase {
        TouchPhase::Started => crate::GesturePhase::Began,
        TouchPhase::Moved => crate::GesturePhase::Moved,
        TouchPhase::Ended | TouchPhase::Cancelled => crate::GesturePhase::Ended,
    }
}

/// Returns `(drop, dirty)` for a legacy mouse event: drops it while a finger is active or when
/// Windows promoted it from touch/pen (`MI_WP_SIGNATURE`). Pen promotion leaves touch mode when
/// `switch_on_pen` is true without double-firing the mouse event.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn drop_touch_promoted_mouse(rt: &mut RuntimeCore, switch_on_pen: bool) -> (bool, bool) {
    if rt.touching() { return (true, false); }
    #[cfg(target_os = "windows")]
    match crate::platform::win32::touch_input::current_promoted_source() {
        crate::platform::win32::touch_input::PromotedSource::Mouse => (false, false),
        crate::platform::win32::touch_input::PromotedSource::Touch => (true, false),
        crate::platform::win32::touch_input::PromotedSource::Pen => {
            (true, switch_on_pen && rt.sync_primary_pointer(crate::runtime::PrimaryPointer::Hover))
        }
    }
    #[cfg(not(target_os = "windows"))] { let _ = switch_on_pen; (false, false) }
}

/// Builds a `ModifiersState` from individual shift/ctrl/alt/meta flags.
#[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
pub(crate) fn modifiers_from_flags(shift: bool, ctrl: bool, alt: bool, meta: bool) -> ModifiersState {
    let mut state = ModifiersState::empty();
    if shift { state |= ModifiersState::SHIFT; }
    if ctrl { state |= ModifiersState::CONTROL; }
    if alt { state |= ModifiersState::ALT; }
    if meta { state |= ModifiersState::SUPER; }
    state
}

/// Notifies the runtime of the current modifier state; returns whether a redraw is needed.
pub(crate) fn modifiers_core(
    rt: &mut RuntimeCore,
    app: &mut dyn AppDriver,
    mods: crate::Mods,
) -> bool {
    rt.physical_observation(app, crate::PhysicalInput::Modifiers(mods))
}

/// Updates tracked modifiers and notifies the runtime; returns whether a redraw is needed.
pub(crate) fn modifiers(
    rt: &mut RuntimeCore,
    app: &mut dyn AppDriver,
    mods: &mut ModifiersState,
    next: ModifiersState,
) -> bool {
    *mods = next;
    modifiers_core(rt, app, map_mods(*mods))
}

/// Updates tracked modifiers and notifies the runtime only when `next` differs from `*mods`.
/// Used where both DOM capture refresh and winit's `ModifiersChanged` report the same transition.
#[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
pub(crate) fn sync_modifiers(
    rt: &mut RuntimeCore,
    app: &mut dyn AppDriver,
    mods: &mut ModifiersState,
    next: ModifiersState,
) -> bool {
    if *mods == next { return false; }
    modifiers(rt, app, mods, next)
}

/// Translates a host-neutral key input into runtime physical/logical key calls. Returns whether a
/// redraw is needed.
pub(crate) fn keyboard_core(
    rt: &mut RuntimeCore,
    app: &mut dyn AppDriver,
    input: KeyInput,
) -> bool {
    let logical = input.logical.filter(|ev| rt.media_keys() || !matches!(ev.key, crate::Key::Media(_)));
    if let Some(key) = input.physical {
        rt.physical_then(
            app,
            crate::PhysicalInput::Key {
                key,
                mods: input.mods,
                pressed: input.pressed,
                repeat: input.repeat,
                text: input.text,
                consumed_mods: input.consumed_mods,
            },
            logical,
            input.base,
            input.unhandled,
        )
    } else if let Some(ev) = logical {
        if !input.pressed {
            rt.key_up(app, ev)
        } else {
            if input.repeat {
                rt.repeat_key(ev);
            } else {
                rt.key(ev);
            }
            true
        }
    } else {
        false
    }
}

/// Translates a non-synthetic winit `KeyboardInput` into runtime physical/logical key calls.
/// Returns whether a redraw is needed.
pub(crate) fn keyboard(
    rt: &mut RuntimeCore,
    app: &mut dyn AppDriver,
    event: &winit::event::KeyEvent,
    mods: ModifiersState,
    unhandled: Option<Unhandled>,
    suppress_logical: bool,
) -> bool {
    let pressed = event.state == ElementState::Pressed;
    let logical = (!suppress_logical && (pressed || rt.wants_key_up()))
        .then(|| map_key_event(event, mods))
        .flatten()
        .filter(|ev| rt.media_keys() || !matches!(ev.key, crate::Key::Media(_)));
    let physical = match event.physical_key {
        PhysicalKey::Code(key) => Some(key),
        PhysicalKey::Unidentified(_) => None,
    };
    let text = (!suppress_logical).then(|| platform_text(event)).flatten();
    let consumed_mods = consumed_mods(event, text.as_deref(), map_mods(mods));
    keyboard_core(
        rt,
        app,
        KeyInput {
            physical,
            logical,
            base: key_base(event, mods),
            mods: map_mods(mods),
            pressed,
            repeat: event.repeat,
            unhandled: (!suppress_logical).then_some(unhandled).flatten(),
            text,
            consumed_mods,
        },
    )
}

/// Translates a host-neutral wheel input (window points) into runtime pinch-wheel, `WheelEvent`,
/// or pointer-less phase begin/end notifications, scaled into view points.
pub(crate) fn wheel_core(rt: &mut RuntimeCore, input: WheelInput) -> WheelOutcome {
    match rt.pointer() {
        // Off macOS a trackpad pinch is a Ctrl + wheel.
        Some((x, y)) if input.pinch && input.mods.ctrl && rt.pinch_wheel(x, y, input.dy, input.ticks) => WheelOutcome::Pinched,
        Some((x, y)) => {
            let zoom = rt.zoom();
            rt.wheel_event(
                crate::WheelEvent::new(input.dx / zoom, input.dy / zoom)
                    .at(x, y)
                    .mods(input.mods)
                    .phase(input.phase)
                    .precise(input.precise)
                    .notch(input.notch),
            );
            WheelOutcome::Scrolled
        }
        None if input.phase == crate::GesturePhase::Began => {
            rt.wheel_began();
            WheelOutcome::Scrolled
        }
        None if input.phase == crate::GesturePhase::Ended => {
            rt.wheel_ended();
            WheelOutcome::Scrolled
        }
        None => WheelOutcome::Ignored,
    }
}

/// Converts browser `WheelEvent.DOM_DELTA_PAGE` page counts (positive moving content right and
/// down) into window points, matching Chromium's 0.875 page fraction and Shift-axis turn.
#[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
pub(crate) fn wheel_page_delta(rt: &RuntimeCore, dx_pages: f32, dy_pages: f32, shift: bool) -> (f32, f32) {
    const PAGE_FRACTION: f32 = 0.875;
    let (w, h) = rt.window_viewport();
    if shift && dx_pages == 0.0 {
        (dy_pages * w * PAGE_FRACTION, 0.0)
    } else {
        (dx_pages * w * PAGE_FRACTION, dy_pages * h * PAGE_FRACTION)
    }
}

/// Whether a browser `gesturestart` (Safari/WebKit pinch or rotation) at view point `point`
/// (falling back to the current pointer when absent) is claimed by a Rune gesture handler.
/// Document mode and `fit_height` canvases always leave browser pinch-zoom alone.
#[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
pub(crate) fn web_gesture_start(
    rt: &RuntimeCore,
    point: Option<(f32, f32)>,
    document: bool,
    fit_height: bool,
) -> bool {
    if document || fit_height { return false; }
    point.or_else(|| rt.pointer()).is_some_and(|(x, y)| rt.has_magnify_or_rotate(x, y))
}

/// Translates a browser wheel delta in window points through [`wheel_core`], applying browser
/// policies: Ctrl+wheel only pinches outside document mode (unclaimed Ctrl+wheel stays with
/// browser zoom), and `fit_height` canvases leave vertical wheel to the page.
/// Returns `(redraw, sync_wheel_used)`.
#[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
pub(crate) fn web_wheel(
    rt: &mut RuntimeCore,
    input: WheelInput,
    document: bool,
    fit_height: bool,
) -> (bool, Option<bool>) {
    let Some((x, y)) = rt.pointer() else { return (false, None) };
    // A page's pinch is the browser's zoom; elsewhere unclaimed Ctrl+wheel stays with browser
    // zoom instead of falling through to scroll.
    if input.mods.ctrl {
        let used = !document && rt.pinch_wheel(x, y, input.dy, input.ticks);
        return (used, Some(used));
    }
    // On a content-sized embedded canvas, vertical wheel belongs to the page unless a
    // horizontal strip is being scrolled.
    if fit_height && input.dx.abs() <= input.dy.abs() {
        return (false, None);
    }
    let outcome = wheel_core(rt, WheelInput { pinch: false, ..input });
    (outcome != WheelOutcome::Ignored, None)
}

/// Returns whether a winit wheel delta comes from a discrete mouse-wheel notch on a platform
/// whose browsers ease notched wheels (including Firefox's `DOM_DELTA_LINE` on web).
///
/// On macOS, AppKit's `hasPreciseScrollingDeltas == false` (mapped by winit to `LineDelta`)
/// already isolates discrete physical mouse wheels from trackpads, Magic Mouse, Mighty Mouse,
/// and smooth-scroll utilities (`PixelDelta`), while OS scroll acceleration makes those line
/// deltas fractional; matching Chromium (`components/input/web_input_event_builders_mac.mm`
/// and `cc/input/input_handler.cc::ShouldAnimateScroll`), every macOS `LineDelta` is a notch.
/// On Windows and Linux, whole lines are a notched wheel while a free-spinning wheel or a
/// precision touchpad sends fractions (the run decides, `WheelLock::notched`).
pub(crate) fn line_delta_is_notch(delta: MouseScrollDelta, is_macos: bool, is_win_or_linux: bool) -> bool {
    match delta {
        MouseScrollDelta::LineDelta(_, _) if is_macos => true,
        MouseScrollDelta::LineDelta(x, y) if is_win_or_linux => x.fract() == 0.0 && y.fract() == 0.0,
        _ => false,
    }
}

/// Translates a `MouseScrollDelta` with host-neutral `Mods` into runtime pinch-wheel,
/// `WheelEvent`, or pointer-less phase begin/end notifications, scaled into view points.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn wheel_from_delta(
    rt: &mut RuntimeCore,
    delta: MouseScrollDelta,
    phase: crate::GesturePhase,
    scale: f32,
    mods: crate::Mods,
) -> WheelOutcome {
    let shift = crate::runtime::SHIFT_TURNS_WHEEL && mods.shift && !mods.ctrl;
    // In window points: a wheel turns as far on screen at any zoom, as Chromium's does,
    // and a pinch is the same gesture whatever the zoom.
    #[cfg(target_os = "windows")]
    let points = rt.wheel_line().unwrap_or_else(|| rt.windows_wheel_points(delta, shift));
    #[cfg(not(target_os = "windows"))]
    let points = rt.wheel_line().unwrap_or(crate::runtime::LINE_POINTS);
    let (dx, dy) = crate::runtime::wheel_delta(delta, scale, shift, points);
    let precise = matches!(delta, MouseScrollDelta::PixelDelta(_));
    let ticks = match delta {
        MouseScrollDelta::LineDelta(_, y) if !shift => Some(y),
        _ => None,
    };
    let notch = line_delta_is_notch(
        delta,
        cfg!(target_os = "macos"),
        cfg!(any(target_os = "windows", target_os = "linux")),
    );
    wheel_core(
        rt,
        WheelInput {
            dx,
            dy,
            ticks,
            mods,
            phase,
            precise,
            notch,
            // On macOS too: Chromium hands a page Ctrl + wheel and a trackpad pinch alike, as a
            // wheel with `ctrlKey`, so a zoom handler hears both (`MagnifyEvent::wheel` tells them
            // apart); a real pinch still arrives as its own gesture.
            pinch: true,
        },
    )
}

/// Translates a winit `MouseWheel` event into runtime pinch-wheel, `WheelEvent`, or
/// pointer-less phase begin/end notifications, scaled into view points.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn wheel(
    rt: &mut RuntimeCore,
    delta: MouseScrollDelta,
    phase: crate::GesturePhase,
    scale: f32,
    mods: ModifiersState,
) {
    let _ = wheel_from_delta(rt, delta, phase, scale, map_mods(mods));
}

/// Translates a winit `PinchGesture` at the current pointer; returns true when delivered.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn magnify(rt: &mut RuntimeCore, delta: f64, phase: crate::GesturePhase) -> bool {
    let Some((x, y)) = rt.pointer() else { return false };
    rt.magnify_event(crate::MagnifyEvent::new(delta as f32).at(x, y).phase(phase));
    true
}

/// Translates a winit `RotationGesture` at the current pointer; returns true when delivered.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn rotate(rt: &mut RuntimeCore, delta: f32, phase: crate::GesturePhase) -> bool {
    let Some((x, y)) = rt.pointer() else { return false };
    rt.rotate_event(crate::RotateEvent::new(delta).at(x, y).phase(phase));
    true
}

/// Translates a winit `DoubleTapGesture` at the current pointer; returns true when delivered.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn smart_magnify(rt: &mut RuntimeCore) -> bool {
    let Some((x, y)) = rt.pointer() else { return false };
    rt.smart_magnify(x, y);
    true
}

/// Translates a host-neutral IME event (with any reconversion selection range) into the runtime.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn ime_core(rt: &mut RuntimeCore, select: Option<Range<usize>>, ime: Ime) {
    // A reconversion the input method confirmed comes first: the composition it starts replaces
    // that range.
    if let Some(range) = select {
        rt.ime(Ime::Select(range));
    }
    rt.ime(ime);
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
enum ImeAllowed {
    #[default]
    Disabled,
    Enabled { sent: Option<([f32; 4], f32)> },
}

/// Host-side IME sync state (avoiding redundant Wayland `zwp_text_input_v3` commits) and
/// pending dead-key tracking for one window or overlay.
#[derive(Clone, Copy, Debug, PartialEq)]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) struct ImeSync {
    allowed: ImeAllowed,
    /// Last IME purpose published to the host window, or `None` when unknown after `clear()`.
    purpose: Option<crate::ImePurpose>,
    dead_key: super::dead_key::State,
}

impl Default for ImeSync {
    fn default() -> Self {
        Self { allowed: ImeAllowed::Disabled, purpose: Some(crate::ImePurpose::Normal), dead_key: Default::default() }
    }
}

/// Native window IME calls needed for one frame or focus sync.
#[derive(Clone, Copy, Debug, PartialEq)]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) struct ImeStep {
    pub(crate) cancel: bool,
    pub(crate) set_allowed: Option<bool>,
    pub(crate) set_purpose: Option<crate::ImePurpose>,
    pub(crate) cursor_area: Option<[f32; 4]>,
}

impl ImeSync {
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn is_enabled(self) -> bool { matches!(self.allowed, ImeAllowed::Enabled { .. }) }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn clear(&mut self) {
        let purpose = (self.purpose == Some(crate::ImePurpose::Normal)).then_some(crate::ImePurpose::Normal);
        *self = Self { allowed: ImeAllowed::Disabled, purpose, dead_key: Default::default() };
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn step_dead_key(&mut self, event: &winit::event::KeyEvent) -> bool {
        self.dead_key.step_winit(event)
    }

    #[cfg(test)]
    pub(crate) fn step_dead_key_parts(&mut self, logical: &winit::keyboard::Key, text: Option<&str>, pressed: bool, repeat: bool) -> bool {
        let has_printable = text.is_some_and(|t| !t.is_empty() && !t.chars().any(char::is_control));
        let ev = super::dead_key::classify(logical, has_printable, pressed, repeat);
        super::dead_key::step(&mut self.dead_key, ev).into_iter().any(|e| e == super::dead_key::Effect::SwallowEscape)
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn reset_dead_key(&mut self) { self.dead_key.reset(); }

    /// Drops the last-sent cursor area while keeping the current enabled state.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn invalidate_area(&mut self) {
        if let ImeAllowed::Enabled { sent } = &mut self.allowed { *sent = None; }
    }

    /// Advances host IME state for one sync and returns the window calls to issue.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn step(&mut self, reset: bool, area: Option<[f32; 4]>, purpose: crate::ImePurpose, secure_focus: bool, focused: bool, scale: f32) -> ImeStep {
        let allowed = area.is_some() && !secure_focus && focused;
        let changed = reset || allowed != self.is_enabled();
        if changed || !focused { self.dead_key.reset(); }
        let set_allowed = changed.then(|| {
            self.allowed = if allowed { ImeAllowed::Enabled { sent: None } } else { ImeAllowed::Disabled };
            allowed
        });
        let set_purpose = (allowed && self.purpose != Some(purpose)).then(|| { self.purpose = Some(purpose); purpose });
        let cursor_area = match (&mut self.allowed, area) {
            (ImeAllowed::Enabled { sent }, Some(a)) if *sent != Some((a, scale)) => { *sent = Some((a, scale)); Some(a) }
            _ => None,
        };
        ImeStep { cancel: reset, set_allowed, set_purpose, cursor_area }
    }
}

/// Translates a winit `Ime` event (plus any native reconversion range and clauses) into the
/// runtime.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn ime(rt: &mut RuntimeCore, window: &Window, ime_state: &mut ImeSync, ime: WIme) {
    ime_state.reset_dead_key();
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    if matches!(ime, WIme::Preedit(..) | WIme::Commit(_)) {
        window.reset_dead_keys();
    }
    if matches!(ime, WIme::Enabled | WIme::Disabled) {
        ime_state.invalidate_area();
    }
    let select = crate::platform::ime::take_select(window);
    let event = match ime {
        WIme::Preedit(s, cur) => {
            let clauses = crate::platform::ime::take_clauses(window, &s);
            Ime::Preedit(s, cur, clauses)
        }
        WIme::Commit(s) => Ime::Commit(s),
        WIme::Enabled => Ime::Enabled,
        WIme::Disabled => Ime::Disabled,
    };
    ime_core(rt, select, event);
}

/// Returns the current IME cursor area converted to window points.
pub(crate) fn ime_area_window(rt: &RuntimeCore) -> Option<[f32; 4]> {
    rt.ime_area.map(|a| rt.to_window(a))
}

/// Takes any pending IME reset flag and returns the current IME cursor area in window points.
pub(crate) fn ime_sync_state(rt: &mut RuntimeCore) -> (bool, Option<[f32; 4]>) {
    let reset = std::mem::take(&mut rt.edit.ime_reset);
    let area = ime_area_window(rt);
    (reset, area)
}

/// Releases held keys, cancels active pointer/drag capture, finishes open IME composition,
/// and clears host modifier/control-click tracking when a host hides without a blur.
#[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
pub(crate) fn hide_reset(
    rt: &mut RuntimeCore,
    mods: &mut ModifiersState,
    control_click: &mut bool,
) {
    *mods = ModifiersState::empty();
    *control_click = false;
    rt.cancel_pointer();
    rt.finish_composition();
    rt.keys_lost();
}

/// Cancels active pointer/drag/secondary capture on pointer cancel or abnormal capture loss.
/// When `only_if_captured` is true (e.g. `lostpointercapture`, which also fires after a
/// normal `pointerup`), does nothing if no pointer capture is currently held, so hover is
/// preserved. Returns whether anything was cancelled and needs a frame.
#[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
pub(crate) fn pointer_cancel(
    rt: &mut RuntimeCore,
    control_click: &mut bool,
    only_if_captured: bool,
) -> bool {
    if only_if_captured && !rt.pointer_captured() && !*control_click {
        return false;
    }
    *control_click = false;
    rt.cancel_pointer();
    true
}

/// Computes the IME sync step for `rt` and advances `ime_state`.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn ime_sync_step(rt: &mut RuntimeCore, ime_state: &mut ImeSync, focused: bool) -> ImeStep {
    let (reset, area) = ime_sync_state(rt);
    ime_state.step(reset, area, rt.edit.ime_purpose, rt.has_secure_focus(), focused, rt.window_scale())
}

/// Maps Rune's [`ImePurpose`](crate::ImePurpose) to winit's `ImePurpose`.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn winit_ime_purpose(purpose: crate::ImePurpose) -> winit::window::ImePurpose {
    match purpose {
        crate::ImePurpose::Normal => winit::window::ImePurpose::Normal,
        crate::ImePurpose::Password => winit::window::ImePurpose::Password,
        crate::ImePurpose::Terminal => winit::window::ImePurpose::Terminal,
    }
}

/// Maps Rune's active `OptionAsAlt` mode and IME allowance to winit's macOS `OptionAsAlt`.
#[cfg(target_os = "macos")]
pub(crate) fn winit_option_as_alt(
    ime_allowed: bool,
    mode: crate::OptionAsAlt,
) -> winit::platform::macos::OptionAsAlt {
    use winit::platform::macos::OptionAsAlt as WinitOptionAsAlt;
    if !ime_allowed {
        return WinitOptionAsAlt::None;
    }
    match mode {
        crate::OptionAsAlt::None => WinitOptionAsAlt::None,
        crate::OptionAsAlt::Left => WinitOptionAsAlt::OnlyLeft,
        crate::OptionAsAlt::Right => WinitOptionAsAlt::OnlyRight,
        crate::OptionAsAlt::Both => WinitOptionAsAlt::Both,
    }
}

/// Ordered native window IME calls produced by [`sync_ime`] for one [`ImeStep`].
#[derive(Clone, Copy, Debug, PartialEq)]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) enum ImeOp {
    Cancel,
    SetAllowed(bool),
    SetPurpose(crate::ImePurpose),
    SetCursorArea([f32; 4]),
}

/// Expands `step` into the host window IME calls to issue, given whether IME was already enabled
/// before `step`. Enabling from a disabled state skips a redundant `set_ime_allowed(false)`,
/// while resetting an already-enabled session (for example switching between editable fields)
/// still toggles `false -> true` to drop any prior composition.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn ime_ops(was_enabled: bool, step: ImeStep) -> crate::machine::Effects<ImeOp> {
    let mut ops = crate::machine::Effects::none();
    if step.cancel { ops.push(ImeOp::Cancel); }
    if let Some(allowed) = step.set_allowed {
        if !allowed || was_enabled { ops.push(ImeOp::SetAllowed(false)); }
        if allowed {
            if let Some(purpose) = step.set_purpose { ops.push(ImeOp::SetPurpose(purpose)); }
            ops.push(ImeOp::SetAllowed(true));
        }
    } else if let Some(purpose) = step.set_purpose {
        ops.push(ImeOp::SetPurpose(purpose));
    }
    if let Some(a) = step.cursor_area { ops.push(ImeOp::SetCursorArea(a)); }
    ops
}

/// Synchronizes a window's OS IME allowance, cursor area, and published text with the runtime.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn sync_ime(window: &Window, rt: &mut RuntimeCore, ime_state: &mut ImeSync, focused: bool) {
    let was_enabled = ime_state.is_enabled();
    let step = ime_sync_step(rt, ime_state, focused);
    let ime_allowed = ime_state.is_enabled();
    let mut cursor_area = None;
    for op in ime_ops(was_enabled, step) {
        match op {
            ImeOp::Cancel => crate::platform::ime::cancel(window),
            ImeOp::SetAllowed(allowed) => window.set_ime_allowed(allowed),
            ImeOp::SetPurpose(purpose) => window.set_ime_purpose(winit_ime_purpose(purpose)),
            ImeOp::SetCursorArea(a) => cursor_area = Some(a),
        }
    }
    #[cfg(target_os = "macos")]
    {
        use winit::platform::macos::WindowExtMacOS;
        let want = winit_option_as_alt(ime_allowed, rt.edit.ime_option_as_alt);
        if window.option_as_alt() != want {
            window.set_option_as_alt(want);
        }
    }
    crate::platform::ime::sync(window, if ime_allowed { rt.ime_text() } else { None });
    if let Some(a) = cursor_area {
        window.set_ime_cursor_area(
            LogicalPosition::new(a[0] as f64, a[1] as f64),
            LogicalSize::new(a[2] as f64, a[3] as f64),
        );
    }
}

/// Samples OS accessibility preferences (reduced motion, contrast theme, increased contrast,
/// full keyboard access, and Linux double-click interval) onto `rt`.
///
/// Called on window and overlay construction and before reveal so non-activating hosts—which never
/// receive `WindowEvent::Focused` and have no native handle to hear `WM_SETTINGCHANGE` before
/// creation or while parked—reflect current preferences on their first draw.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn refresh_accessibility_preferences(rt: &mut RuntimeCore) {
    rt.set_system_reduced_motion(crate::platform::preferences::reduced_motion());
    rt.set_system_caret_blink(crate::platform::caret_blink::current());
    #[cfg(target_os = "linux")]
    { rt.double_click_interval = crate::platform::preferences::double_click_interval(); }
    let contrast = crate::platform::preferences::contrast();
    rt.set_system_contrast(contrast);
    rt.set_system_increased_contrast(crate::platform::preferences::increased_contrast_with(contrast.is_some()));
    rt.set_system_text_scale(crate::platform::text_scale::current());
    rt.set_system_reduced_transparency(crate::platform::preferences::reduced_transparency());
    rt.set_full_keyboard_access(crate::platform::preferences::full_keyboard_access());
    #[cfg(target_os = "windows")]
    rt.sync_windows_tablet_mode();
}

/// Refreshes OS accessibility and appearance preferences sampled on window/overlay focus changes.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn refresh_focus_preferences(
    rt: &mut RuntimeCore,
    scroll_bars_override: Option<crate::platform::scroll_bars::ScrollBars>,
) {
    refresh_accessibility_preferences(rt);
    rt.set_system_scroll_bars_state(crate::platform::scroll_bars::reread().with_override(scroll_bars_override));
}

#[cfg(test)]
#[path = "host_events_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "host_events_wheel_tests.rs"]
mod wheel_tests;

#[cfg(test)]
#[path = "host_events_ime_tests.rs"]
mod ime_tests;
