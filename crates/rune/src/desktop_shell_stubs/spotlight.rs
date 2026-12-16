//! Lean compile-time stub for `crate::spotlight` when `desktop-shell` is disabled.

#![forbid(unsafe_code)]
#![allow(dead_code)]

#[allow(unused_imports)]
pub(crate) use crate::app::OnSpotlightOpen;

#[cfg(target_os = "macos")]
pub(crate) mod macos {
    #[inline(always)]
    pub(crate) fn delegate_handled_elsewhere() -> bool {
        false
    }

    #[inline(always)]
    pub(crate) fn install_delegate() -> bool {
        false
    }

    #[inline(always)]
    pub(crate) fn remove_delegate() {}
}
