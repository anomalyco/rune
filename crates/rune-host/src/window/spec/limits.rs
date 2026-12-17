#[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
#[allow(unused_imports)]
use super::WindowOptions;
#[cfg(any(test, feature = "test-hooks"))]
#[allow(unused_imports)]
use crate::*;
pub use rune_el::window::limits::*;

#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn apply_to_options(limits: WindowSizeLimits, options: &mut super::WindowOptions) {
    options.min_size = Some(limits.min);
    options.max_size = limits.max;
}
