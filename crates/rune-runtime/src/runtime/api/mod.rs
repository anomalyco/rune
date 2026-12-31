//! Thin `#[inline(always)]` public and crate-internal forwarders on [`Runtime<S>`] delegating
//! to non-generic [`RuntimeCore`] (frame, lifecycle, settings, layout, elements, motion, a11y,
//! and web). Input, scroll, and selection forwarders live in `runtime/input/api.rs`.

use super::*;

#[doc(hidden)] pub mod a11y;
#[doc(hidden)] pub mod clipboard;
#[doc(hidden)] pub mod config;
#[doc(hidden)] pub use config::{
    CoreConfig, OnClockChange, OnFileDrag, OnFrameLanded, RuntimeConfig, TurnScope,
};
#[doc(hidden)] pub mod elements;
#[doc(hidden)] pub mod fonts;
#[doc(hidden)] pub mod frame;
#[doc(hidden)] pub mod host_ext;
#[doc(hidden)] pub mod keymap;
#[doc(hidden)] pub mod motion;
#[doc(hidden)] pub mod paint;
pub use paint::PaintBuffers;
#[doc(hidden)] pub mod present;
#[doc(hidden)] pub mod scaled_paint;
#[doc(hidden)] pub mod selection;
#[doc(hidden)] pub mod settings;
#[doc(hidden)] pub mod shared_popup;
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub mod test_support;
#[doc(hidden)] pub mod update;
