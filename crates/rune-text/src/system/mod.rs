//! `TextSystem` construction, primary font queries, smoothing pipelines, frame lifecycle, and icon quads.

mod config;
pub(crate) mod epochs;
mod fonts;
mod forward;
mod frame;
mod icons;
mod pipelines;
pub(crate) use crate::fonts::shared_fonts;

pub use config::FontConfig;
