//! `TextSystem` construction, primary font queries, smoothing pipelines, frame lifecycle, and icon quads.

mod config;
pub(crate) mod epochs;
mod fonts;
mod forward;
mod frame;
mod icons;
mod pipelines;
pub(crate) mod shared_fonts;

pub use config::FontConfig;
