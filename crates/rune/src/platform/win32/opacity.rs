//! Win32 whole-window opacity via `WS_EX_LAYERED` + `SetLayeredWindowAttributes(LWA_ALPHA)`.
//! Untouched opaque windows incur zero style changes; returning to `1.0` clears `WS_EX_LAYERED`
//! unless another feature (`click_through`, `concealed`, `WS_EX_TRANSPARENT`) requires it.

#![allow(unsafe_code)]

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GWL_EXSTYLE, GetWindowLongPtrW, LWA_ALPHA, SetLayeredWindowAttributes, SetWindowLongPtrW,
    WS_EX_LAYERED, WS_EX_TRANSPARENT,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LayeredOpacityPlan {
    pub next_ex_style: Option<u32>,
    pub set_alpha: Option<u8>,
    pub layered_by_opacity: bool,
}

/// Computes the minimal `GWL_EXSTYLE` and `LWA_ALPHA` updates for `alpha` (`0..=255`).
pub(crate) fn plan_layered_opacity(
    current_ex_style: u32,
    alpha: u8,
    was_layered_by_opacity: bool,
    keep_layered: bool,
) -> LayeredOpacityPlan {
    let has_layered = (current_ex_style & WS_EX_LAYERED) != 0;
    let has_transparent = (current_ex_style & WS_EX_TRANSPARENT) != 0;
    if alpha < 255 {
        LayeredOpacityPlan {
            next_ex_style: (!has_layered).then_some(current_ex_style | WS_EX_LAYERED),
            set_alpha: Some(alpha),
            layered_by_opacity: was_layered_by_opacity || !has_layered,
        }
    } else if was_layered_by_opacity {
        let next = (!(keep_layered || has_transparent) && has_layered).then_some(current_ex_style & !WS_EX_LAYERED);
        LayeredOpacityPlan { next_ex_style: next, set_alpha: has_layered.then_some(255), layered_by_opacity: false }
    } else if has_layered && keep_layered {
        LayeredOpacityPlan { next_ex_style: None, set_alpha: Some(255), layered_by_opacity: false }
    } else {
        LayeredOpacityPlan { next_ex_style: None, set_alpha: None, layered_by_opacity: false }
    }
}

/// Applies whole-window `opacity` (`[0.0, 1.0]`) to a live Win32 `hwnd`, returning updated
/// `layered_by_opacity` ownership.
pub(crate) fn apply_hwnd_opacity(hwnd: HWND, opacity: f32, was_layered_by_opacity: bool, keep_layered: bool) -> bool {
    let alpha = crate::window::opacity::opacity_to_alpha_u8(opacity);
    // SAFETY: `hwnd` is a live top-level window owned by this thread; `GWL_EXSTYLE` and
    // `SetLayeredWindowAttributes(..., LWA_ALPHA)` are standard Win32 user32 calls.
    unsafe {
        let plan = plan_layered_opacity(GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32, alpha, was_layered_by_opacity, keep_layered);
        if alpha < 255 {
            if let Some(next) = plan.next_ex_style { SetWindowLongPtrW(hwnd, GWL_EXSTYLE, next as isize); }
            if let Some(a) = plan.set_alpha { SetLayeredWindowAttributes(hwnd, 0, a, LWA_ALPHA); }
        } else {
            if let Some(a) = plan.set_alpha { SetLayeredWindowAttributes(hwnd, 0, a, LWA_ALPHA); }
            if let Some(next) = plan.next_ex_style { SetWindowLongPtrW(hwnd, GWL_EXSTYLE, next as isize); }
        }
        plan.layered_by_opacity
    }
}

/// Applies whole-window `opacity` (`[0.0, 1.0]`) to a live winit `window`.
pub(crate) fn apply_window_opacity(window: &winit::window::Window, opacity: f32, was_layered_by_opacity: bool, keep_layered: bool) -> bool {
    super::hwnd(window).is_some_and(|hwnd| apply_hwnd_opacity(hwnd, opacity, was_layered_by_opacity, keep_layered))
}

#[cfg(test)]
#[path = "opacity_tests.rs"]
mod tests;