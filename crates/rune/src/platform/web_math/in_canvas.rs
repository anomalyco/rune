//! Pure-Rust in-canvas window and overlay geometry, hit-testing, chrome composition, and
//! multi-window lifecycle coordination for single-canvas web hosts (`wasm32`).
//!
//! Lives under `platform/web_math` so every state transition, hit test, composition pass, and
//! real `Runtime<S>` window/overlay lifecycle test executes on native `cargo test`.

pub(crate) mod compose;
pub(crate) mod drain;
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) mod host;
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) mod input;
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) mod machine;
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) mod overlay;
mod slot;
pub(crate) mod window;

#[allow(unused_imports)]
pub(crate) use crate::platform::target_hooks::web::geom::*;
#[cfg_attr(not(target_arch = "wasm32"), allow(unused_imports))]
pub(crate) use host::InCanvasManager;
#[cfg_attr(not(target_arch = "wasm32"), allow(unused_imports))]
pub(crate) use overlay::{PendingWebOverlay, WebOverlayBuilder, WebOverlayDefaults};
#[allow(unused_imports)]
pub(crate) use window::PendingInCanvasWindow;

#[cfg(test)]
#[path = "in_canvas/tests.rs"]
mod tests;
#[cfg(test)]
#[path = "in_canvas/compose_tests.rs"]
mod compose_tests;
