pub(crate) mod activation;
pub(crate) mod aspect_ratio;
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
pub(crate) mod overlay;
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
pub(crate) mod pointer;
pub(crate) mod query;
pub(crate) mod window_menu;
pub(crate) mod wm_state;
pub(crate) mod xwayland;

/// The X11 window ID and screen index behind `window`, or `None` off X11 (for example Wayland).
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
pub(crate) fn window_ids(window: &winit::window::Window) -> Option<(u32, Option<usize>)> {
    use winit::raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};
    let xwindow = match window.window_handle().ok()?.as_raw() {
        RawWindowHandle::Xlib(w) => u32::try_from(w.window).ok()?,
        RawWindowHandle::Xcb(w) => w.window.get(),
        _ => return None,
    };
    let screen = match window.display_handle().ok().map(|h| h.as_raw()) {
        Some(RawDisplayHandle::Xlib(d)) => usize::try_from(d.screen).ok(),
        Some(RawDisplayHandle::Xcb(d)) => usize::try_from(d.screen).ok(),
        _ => None,
    };
    Some((xwindow, screen))
}
