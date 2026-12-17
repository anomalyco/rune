//! Thin `#[inline(always)]` public and crate-internal forwarders on [`Runtime<S>`] delegating
//! to non-generic [`RuntimeCore`] (frame, lifecycle, settings, layout, elements, motion, a11y,
//! and web). Input, scroll, and selection forwarders live in `runtime/input/api.rs`.

use super::*;

mod a11y;
mod clipboard;
mod config;
pub(crate) use config::{
    CoreConfig, OnClockChange, OnFileDrag, OnFrameLanded, RuntimeConfig, TurnScope,
};
mod elements;
mod frame;
mod host_ext;
mod keymap;
mod motion;
mod paint;
pub use paint::PaintBuffers;
mod present;
mod selection;
mod settings;
mod test_support;
mod update;
