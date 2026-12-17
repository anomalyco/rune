#![forbid(unsafe_code)]
//! Runtime-registered SVG icon cache and re-exports of `rune_text_types::icon` handle PODs.

mod cache;

#[cfg(test)]
use cache::DYNAMIC_ICONS_GAUGE;
pub use cache::DynamicIconCache;
pub(crate) use rune_text_types::icon::IconData;
pub use rune_text_types::icon::{
    DynamicIconError, DynamicIconId, DynamicIconLimits, IconCacheKey, IconSource, OwnedIcon,
};

#[cfg(test)]
#[path = "dynamic_tests.rs"]
mod tests;
