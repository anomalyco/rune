use crate::runtime::{AppDriver, RuntimeCore};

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

/// Whether a `Ctrl` + primary press at view point `at` should be translated into a secondary
/// press on this platform (`ctrl_click_is_secondary`), honoring [`crate::El::control_click_presses`].
#[inline]
pub(crate) fn is_control_click(
    rt: &RuntimeCore,
    at: Option<(f32, f32)>,
    ctrl_held: bool,
    ctrl_click_is_secondary: bool,
) -> bool {
    ctrl_click_is_secondary && ctrl_held && !at.is_some_and(|(x, y)| rt.control_click_presses_at(x, y))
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
    let ctrl_click_is_secondary = if input.pressed && input.button == crate::PointerButton::Primary {
        is_control_click(rt, Some((input.x, input.y)), input.mods.ctrl, input.ctrl_click_is_secondary)
    } else {
        input.ctrl_click_is_secondary
    };
    let action = mouse_button_action(
        input.button,
        input.pressed,
        input.mods.ctrl,
        ctrl_click_is_secondary,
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

#[cfg(test)]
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
/// immediate frame. Lifting a finger after a long press or tap-to-catch (`suppress_activate`), or
/// while a pop-up menu is open, leaves DOM focus alone so menus and coast-catches never steal focus.
#[cfg(any(target_arch = "wasm32", test))]
pub(crate) fn web_touch_end_activate(rt: &RuntimeCore, document: bool, suppress_activate: bool) -> WebActivate {
    if suppress_activate || rt.popup_menu().is_some() {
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
    if only_if_captured && !rt.pointer_captured() && !rt.autoscroll_held() && !*control_click {
        return false;
    }
    *control_click = false;
    rt.cancel_pointer();
    true
}
