//! Compatibility shim re-exporting [`rune_host::web_image`] and mounting retained
//! host-integrated unit tests.

#[allow(unused_imports, ambiguous_glob_reexports)]
pub use rune_host::web_image::*;
#[cfg(test)]
#[cfg(any(test, target_arch = "wasm32"))]
#[allow(unused_imports)]
use rune_json::{Value, json};
#[cfg(test)]
#[path = "web_image_tests.rs"]
mod tests;
