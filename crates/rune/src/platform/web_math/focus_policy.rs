//! Pure-Rust web focus opt-out policy for `App::preserve_host_focus(true)` and
//! `WebIsland::preserve_host_focus(true)`.
//!
//! Lives under `platform/web_math` so unit tests run on native `cargo test` against real
//! `Runtime<S>` trees without needing a browser.

#[cfg(any(target_arch = "wasm32", test))]
use crate::input::host_events::WebActivate;
use crate::runtime::RuntimeCore;
#[cfg(any(target_arch = "wasm32", test))]
use crate::runtime::TouchPanPose;

/// Resolves whether host-focus preservation is active for a web canvas: disabled in
/// `App::web_document` mode because the canvas already uses `tabindex="-1"`, never auto-focuses
/// on mount, and delegates interactive focus to the page mirror.
#[inline]
pub(crate) const fn resolve_preserve_host_focus(enabled: bool, document: bool) -> bool {
    enabled && !document
}

/// Whether Rune currently holds logical focus on any control or editable text/IME proxy that
/// warrants owning browser keyboard focus under `App::preserve_host_focus(true)`.
#[inline]
pub(crate) fn has_rune_focus(rt: &RuntimeCore) -> bool {
    rt.has_focus() || rt.web_has_text_proxy_focus()
}

/// Resolves whether a pointer, touch, or keyboard `WebActivate` request should call `activate()`
/// on the DOM bridge after its frame commits.
///
/// - When `preserve_host_focus` is `false` (default), preserves existing `should_activate_web`
///   behavior verbatim.
/// - When `preserve_host_focus` is `true`, never steals DOM focus on non-focusing clicks, taps,
///   or keys (`WebActivate::Always` activates only if Rune actually focused a control or text
///   proxy), while still focusing text inputs, IME cursors, and explicitly focused controls and
///   never stealing focus from an open browser pop-up menu.
#[cfg(any(target_arch = "wasm32", test))]
pub(crate) fn should_activate_web_for_policy(
    activate: WebActivate,
    rt: &RuntimeCore,
    preserve_host_focus: bool,
) -> bool {
    if !preserve_host_focus {
        return crate::runtime::web_runtime::should_activate_web(activate, rt);
    }
    if rt.popup_menu().is_some() {
        return false;
    }
    match activate {
        WebActivate::Never => false,
        WebActivate::Always => has_rune_focus(rt),
        WebActivate::IfFieldFocused => rt.web_has_text_proxy_focus(),
    }
}

/// Resolves whether a DOM bridge event (`key`, `a11y_press`, `a11y_custom`, `a11y_value`) should
/// call `activate()` after its frame commits.
#[cfg(any(target_arch = "wasm32", test))]
pub(crate) fn should_activate_dom_event(
    activate: bool,
    a11y_press: bool,
    rt: &RuntimeCore,
    preserve_host_focus: bool,
) -> bool {
    if rt.popup_menu().is_some() {
        return false;
    }
    if preserve_host_focus {
        (activate || a11y_press) && has_rune_focus(rt)
    } else {
        activate || (a11y_press && rt.web_has_text_proxy_focus())
    }
}

/// How a web `TouchPhase::Ended` event should schedule its commit and mark `WebFrameTouch`.
#[cfg(any(target_arch = "wasm32", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct WebTouchEndPlan {
    /// Whether `window_input` must run `app.frame(0.0)` synchronously inside the DOM handler.
    pub(crate) immediate: bool,
    /// Whether the release is a pure touch-scroll lift that keeps `WebFrameTouch::ScrollOnly`
    /// instead of promoting the next rAF to `WebFrameTouch::Full`.
    pub(crate) scroll_only: bool,
}

/// Plans whether lifting a touch after a single-finger scroll pan can skip the synchronous
/// `app.frame(0.0)` inside the `touchend` DOM handler and stay on `WebFrameTouch::ScrollOnly` for
/// the next `rAF`, avoiding a full-frame hitch on fling lift while preserving immediate commits for
/// taps, stylus lifts, multi-finger lifts (`rt.touching()`), selection drags, menus, keyboard
/// dismissals, pending handlers, and commits.
#[cfg(any(target_arch = "wasm32", test))]
#[inline]
pub(crate) fn plan_web_touch_end(
    rt: &RuntimeCore,
    was_touch_pan: bool,
    is_finger: bool,
    was_select_drag: bool,
) -> WebTouchEndPlan {
    let pure_scroll_lift = was_touch_pan
        && is_finger
        && !was_select_drag
        && !rt.touching()
        && !rt.touch_in_menu()
        && !rt.touch_in_select_drag()
        && !rt.web_release_needs_frame()
        && !rt.keyboard_dismiss_requested()
        && !rt.needs_commit();
    WebTouchEndPlan {
        immediate: !pure_scroll_lift,
        scroll_only: pure_scroll_lift,
    }
}

/// Whether a web `TouchPhase::Moved` event stayed on the exact same active single-finger scroll
/// pan with zero visibly observable state change (for example, dragging sideways across a
/// vertical-only list or pushing into a clamped non-rubber-banding edge) and may return `false`
/// from `window_input` without marking `frame_touch` or requesting a redraw.
#[cfg(any(target_arch = "wasm32", test))]
#[inline]
pub(crate) fn should_skip_noop_web_touch_move(
    is_move: bool,
    is_finger: bool,
    before: Option<TouchPanPose>,
    after: Option<TouchPanPose>,
    was_select_drag: bool,
    touch_select_active: bool,
) -> bool {
    is_move && is_finger && !was_select_drag && !touch_select_active && before.is_some() && before == after
}

/// Whether a deferred (non-immediate) web touch event must call `sync_click_through_state()`
/// immediately inside the DOM handler.
///
/// Active mid-pan `TouchPhase::Moved` updates marked `scroll_only` keep the existing touch-down
/// capture active and avoid redundant scans, whereas `TouchPhase::Ended` / `TouchPhase::Cancelled`
/// (and any non-`scroll_only` touch such as `Started`) can flip `rt.touching()` or press capture
/// and must sync host `pointer-events` immediately because subsequent `PoseOnly` frames skip full
/// `sync_input`.
#[cfg(any(target_arch = "wasm32", test))]
#[inline]
pub(crate) const fn should_sync_click_through_on_deferred_touch(
    is_release: bool,
    touch_scroll_only: bool,
) -> bool {
    is_release || !touch_scroll_only
}

/// Resolves how a web `TouchPhase::Ended` event should activate DOM focus after its immediate
/// `app.frame(0.0)` commits.
///
/// Lifting a scroll gesture or a drag/multi-touch gesture that moved beyond `TOUCH_SLOP`
/// (`was_moved_gesture == true`, from [`RuntimeCore::touch_release_is_moved_gesture`]) leaves DOM
/// focus alone when focus did not move during the release frame, so a dismissed iOS soft keyboard
/// never re-opens on a pre-focused field, while a zero-movement `touch_drags_at_once` tap passes
/// `false` and an explicit focus transition from a release handler (`focus_gen` advanced) still
/// activates an editable field via [`WebActivate::IfFieldFocused`].
#[cfg(any(target_arch = "wasm32", test))]
#[inline]
pub(crate) fn resolve_web_touch_end_activate(
    rt: &RuntimeCore,
    document: bool,
    suppress_activate: bool,
    was_moved_gesture: bool,
    focus_gen_before: u64,
) -> WebActivate {
    if suppress_activate || rt.popup_menu().is_some() {
        return WebActivate::Never;
    }
    if was_moved_gesture {
        return if rt.focus_gen() != focus_gen_before {
            WebActivate::IfFieldFocused
        } else {
            WebActivate::Never
        };
    }
    crate::input::host_events::web_touch_end_activate(rt, document, false)
}

#[cfg(test)]
#[path = "focus_policy_tests.rs"]
mod tests;
#[cfg(test)]
#[path = "focus_policy_touch_tests.rs"]
mod touch_tests;
