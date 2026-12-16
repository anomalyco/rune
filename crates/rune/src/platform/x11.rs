pub(crate) mod activation;
#[cfg(any(test, x11))]
pub(crate) mod appmenu;
pub(crate) mod aspect_ratio;
pub(crate) mod drag_source;
#[cfg(x11)]
pub(crate) mod overlay;
#[cfg(x11)]
pub(crate) mod pointer;
pub(crate) mod query;
pub(crate) mod resize_sync;
pub(crate) mod skip_taskbar;
pub(crate) mod transient;
pub(crate) mod window_menu;
pub(crate) mod wm_state;
pub(crate) mod xwayland;

/// The X11 window ID and screen index behind `window`, or `None` off X11 (for example Wayland).
#[cfg(x11)]
pub(crate) fn window_ids(window: &winit::window::Window) -> Option<(u32, Option<usize>)> {
    use winit::platform::x11::WindowExtX11;
    Some((window.x11_window_id()?, window.x11_screen_id()))
}