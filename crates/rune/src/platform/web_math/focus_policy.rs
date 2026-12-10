//! Pure-Rust web focus opt-out policy for `App::preserve_host_focus(true)` and
//! `WebIsland::preserve_host_focus(true)`.
//!
//! Lives under `platform/web_math` so unit tests run on native `cargo test` against real
//! `Runtime<S>` trees without needing a browser.

#[cfg(any(target_arch = "wasm32", test))]
use crate::input::host_events::WebActivate;
use crate::runtime::RuntimeCore;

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

#[cfg(test)]
#[path = "focus_policy_tests.rs"]
mod tests;
