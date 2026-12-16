//! Desktop OS accessibility window adapters (`windows`, `macos`, `linux`) and their shared
//! [`Adapter`] wrapper, isolated from the platform-free `a11y` tree and action modules.

mod adapter;
#[cfg(any(all(feature = "accessibility", target_os = "macos"), test))]
pub(in crate::a11y) mod macos;
#[cfg(all(feature = "accessibility", target_os = "linux"))]
pub(in crate::a11y) mod unix;
#[cfg(all(feature = "accessibility", target_os = "windows"))]
mod windows;

#[cfg_attr(target_arch = "wasm32", allow(unused_imports))]
pub(crate) use adapter::Adapter;
