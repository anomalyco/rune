//! Native X11 (`override_redirect` + `_NET_WM_WINDOW_TYPE_POPUP_MENU` + Vulkan `wgpu::Surface`)
//! backend for [`crate::popup::PopupHost`].
//!
//! Pure placement (`geometry`), lifecycle/grab/hit-test state machines (`machine`), and key
//! translation (`keys`) compile on every platform so their unit tests run across Linux, macOS, and
//! Windows; the live `x11rb` + Vulkan surface driver (`backend`, `events`, `surface`, `window`)
//! compiles under `#[cfg(x11)]`.

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
#[doc(hidden)] pub mod backend;
#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
#[doc(hidden)] pub mod events;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub mod dnd;
#[doc(hidden)] pub mod geometry;
#[doc(hidden)] pub mod keys;
#[doc(hidden)] pub mod machine;
#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
#[doc(hidden)] pub mod surface;
#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
#[doc(hidden)] pub mod window;

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
#[doc(hidden)] pub use backend::{X11PopupBackend, is_supported_for_window};
