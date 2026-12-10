//! Native X11 (`override_redirect` + `_NET_WM_WINDOW_TYPE_POPUP_MENU` + Vulkan `wgpu::Surface`)
//! backend for [`crate::popup::PopupHost`].
//!
//! Pure placement (`geometry`), lifecycle/grab/hit-test state machines (`machine`), and key
//! translation (`keys`) compile on every platform so their unit tests run across Linux, macOS, and
//! Windows; the live `x11rb` + Vulkan surface driver (`backend`, `events`, `surface`, `window`)
//! compiles under `#[cfg(x11)]`.

#[cfg(x11)]
mod backend;
#[cfg(x11)]
mod events;
pub(crate) mod geometry;
pub(crate) mod keys;
pub(crate) mod machine;
#[cfg(x11)]
mod surface;
#[cfg(x11)]
mod window;

#[cfg(x11)]
pub(crate) use backend::{X11PopupBackend, is_supported_for_window};