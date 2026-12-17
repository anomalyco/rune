//! Lean compile-time stub for `crate::spotlight` when `desktop-shell` is disabled.

#![forbid(unsafe_code)]
#![allow(dead_code)]

#[allow(unused_imports)]
#[doc(hidden)] pub use crate::app::OnSpotlightOpen;

#[cfg(target_os = "macos")]
#[doc(hidden)] pub mod macos {
    #[inline(always)]
    #[doc(hidden)] pub fn delegate_handled_elsewhere() -> bool {
        false
    }

    #[inline(always)]
    #[doc(hidden)] pub fn install_delegate() -> bool {
        false
    }

    #[inline(always)]
    #[doc(hidden)] pub fn remove_delegate() {}
}
