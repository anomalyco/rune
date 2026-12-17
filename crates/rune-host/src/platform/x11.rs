#[doc(hidden)] pub mod activation;
#[cfg(any(test, feature = "test-hooks", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11")))]
#[doc(hidden)] pub mod appmenu;
#[doc(hidden)] pub mod aspect_ratio;
#[doc(hidden)] pub mod drag_source;
#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
#[doc(hidden)] pub mod overlay;
#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
#[doc(hidden)] pub mod pointer;
#[doc(hidden)] pub mod query;
#[doc(hidden)] pub mod resize_sync;
#[doc(hidden)] pub mod skip_taskbar;
#[doc(hidden)] pub mod transient;
#[doc(hidden)] pub mod window_menu;
#[doc(hidden)] pub mod wm_state;
#[doc(hidden)] pub mod xwayland;

/// The X11 window ID and screen index behind `window`, or `None` off X11 (for example Wayland).
#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
#[doc(hidden)] pub fn window_ids(window: &winit::window::Window) -> Option<(u32, Option<usize>)> {
    use winit::platform::x11::WindowExtX11;
    Some((window.x11_window_id()?, window.x11_screen_id()))
}