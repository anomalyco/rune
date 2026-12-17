//! Lean compile-time stub for `crate::message_dialog` when `desktop-shell` is disabled.

#![forbid(unsafe_code)]
#![allow(dead_code)]

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MessageResult {
    Clicked(usize),
    Dismissed,
    Unsupported,
}

impl MessageResult {
    #[inline(always)]
    pub fn clicked(self) -> Option<usize> {
        match self {
            Self::Clicked(index) => Some(index),
            Self::Dismissed | Self::Unsupported => None,
        }
    }

    #[inline(always)]
    pub fn is_dismissed(self) -> bool {
        matches!(self, Self::Dismissed)
    }

    #[inline(always)]
    pub fn is_supported(self) -> bool {
        !matches!(self, Self::Unsupported)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MessageDialog;

impl MessageDialog {
    #[inline(always)]
    pub fn new(_message: impl Into<String>) -> Self {
        Self
    }

    #[inline(always)]
    pub fn is_supported() -> bool {
        false
    }

    #[inline(always)]
    pub fn try_show(&self) -> MessageResult {
        MessageResult::Unsupported
    }

    #[inline(always)]
    pub fn show(&self) -> Option<usize> {
        None
    }
}
