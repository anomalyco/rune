//! Compatibility shim re-exporting [`rune_devtools::hot`] and mounting retained
//! unit tests.

#[allow(unused_imports, ambiguous_glob_reexports)]
pub use rune_devtools::hot::*;
#[cfg(test)]
#[allow(unused_imports)]
use std::any::Any;
#[cfg(test)]
#[allow(unused_imports)]
use std::path::Path;
#[cfg(test)]
#[allow(unused_imports)]
use std::sync::Arc;
#[cfg(test)]
#[allow(unused_imports)]
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(test)]
#[allow(unused_imports)]
use std::time::{Duration, UNIX_EPOCH};
#[cfg(test)]
#[allow(unused_imports)]
use rune_json::{Value, json};
#[cfg(test)]
#[allow(unused_imports)]
use crate::render::{Gpu, OFFSCREEN_FORMAT, OFFSCREEN_FORMAT_LINEAR, Offscreen, Renderer};
#[cfg(test)]
#[allow(unused_imports)]
use crate::runtime::Waker;
#[cfg(test)]
#[allow(unused_imports)]
use crate::runtime::hot::ENABLED;
#[cfg(test)]
#[allow(unused_imports)]
use crate::runtime::hot::atomic_write;
#[cfg(test)]
#[allow(unused_imports)]
use crate::runtime::{AppDriver, Env, RuntimeCore};
#[cfg(test)]
#[allow(unused_imports)]
use crate::tooling::{AppSpec, Args, path_error, runtime_for_configured, tree_json_core};
#[cfg(test)]
#[path = "hot_tests.rs"]
mod tests;
