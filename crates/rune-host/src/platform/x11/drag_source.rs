//! Native X11 XDND v5 drag-out backend (`XdndAware`, `XdndEnter`, `XdndPosition`,
//! `XdndStatus`, `XdndDrop`, `XdndSelection`, `XdndLeave`, `XdndFinished`).
//!
//! Protocol message encoding, action atom mapping, offer assembly, drag-icon pixel preparation,
//! and the explicit XDND v5 state machine live in cross-platform submodules so every transition
//! runs unit tests on all hosts without an X server. The live `x11rb` wire driver lives in
//! `wire` and is gated behind `#[cfg(x11)]`.

#[doc(hidden)] pub mod icon;
#[doc(hidden)] pub mod machine;
#[doc(hidden)] pub mod protocol;
#[doc(hidden)] pub mod setup;
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub mod stream;
#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
#[doc(hidden)] pub mod windows;
#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
#[doc(hidden)] pub mod wire;
#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
#[doc(hidden)] pub mod x11_ops;

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
#[doc(hidden)] pub use windows::WindowGuard;
#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
#[doc(hidden)] pub use wire::{begin_drag, begin_drag_with_action, pump, set_drag_image, shutdown};
