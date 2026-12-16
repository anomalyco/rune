#[cfg(all(test, not(target_arch = "wasm32")))]
#[allow(unused_imports)]
use super::WindowOptions;
#[cfg(test)]
#[allow(unused_imports)]
use crate::*;
pub use rune_el::window::limits::*;
#[cfg(test)]
#[path = "limits_tests.rs"]
mod tests;

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn apply_to_options(limits: WindowSizeLimits, options: &mut super::WindowOptions) {
    options.min_size = Some(limits.min);
    options.max_size = limits.max;
}
