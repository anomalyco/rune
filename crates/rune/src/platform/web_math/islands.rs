//! Pure-Rust multi-canvas island coordination re-exported from `platform::target_hooks::web::islands`.

#[allow(unused_imports)]
pub(crate) use crate::platform::target_hooks::web::islands::*;

pub(crate) mod js_bridge;

#[cfg(test)]
#[path = "islands/js_bridge_tests.rs"]
mod js_bridge_tests;
#[cfg(test)]
#[path = "islands_tests.rs"]
mod tests;
#[cfg(test)]
#[path = "islands/observability_tests.rs"]
mod observability_tests;
#[cfg(test)]
#[path = "islands/redraw_tests.rs"]
mod redraw_tests;
#[cfg(test)]
#[path = "islands/targeted_update_tests.rs"]
mod targeted_update_tests;
