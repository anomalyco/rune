//! Thin compile-time stub for `runtime::commit::remount` when `virtual-list` is disabled outside
//! unit-test builds.

#![forbid(unsafe_code)]
#![allow(dead_code)]

use crate::runtime::RuntimeCore;

#[doc(hidden)]
pub mod eligibility {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    #[doc(hidden)]
    pub enum RemountBlocker {}

    impl RemountBlocker {
        #[inline(always)]
        #[doc(hidden)]
        pub fn warn_virtual_fallback(self, _cause: u16, _path: &str) {}
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    #[doc(hidden)]
    pub enum RemountCheck {
        Ready,
        GlobalBlocked,
        ListBlocked(String, RemountBlocker),
    }
}

impl RuntimeCore {
    #[inline(always)]
    #[doc(hidden)]
    pub fn remount_check(&self) -> eligibility::RemountCheck {
        eligibility::RemountCheck::GlobalBlocked
    }
}
