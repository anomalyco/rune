//! Lean compile-time stub for `crate::spotlight` when `desktop-shell` is disabled.

#![forbid(unsafe_code)]
#![allow(dead_code)]

pub(crate) type OnSpotlightOpen<S> = Box<dyn Fn(&mut S, String, &mut crate::Tx)>;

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
