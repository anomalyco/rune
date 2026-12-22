//! Native Android TalkBack (`AccessibilityNodeProvider`) bridge built directly on
//! [`crate::A11yTree`], [`crate::long_text`], and raw `rune_core::android_ffi`.

mod action;
mod adapter;
mod changes;
mod event;
#[cfg(all(target_os = "android", feature = "android"))]
mod jni_ext;
mod node;
mod text_nav;
pub(crate) mod util;

#[cfg(test)]
mod changes_tests;
#[cfg(test)]
mod node_tests;
#[cfg(test)]
mod util_tests;

#[cfg(all(target_os = "android", feature = "android"))]
pub use action::PlatformAction;
#[cfg(all(target_os = "android", feature = "android"))]
pub use adapter::Adapter;
#[cfg(all(target_os = "android", feature = "android"))]
pub use event::QueuedEvents;
#[cfg(all(target_os = "android", feature = "android"))]
pub use util::HOST_VIEW_ID;