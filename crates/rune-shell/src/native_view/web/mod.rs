//! Web browser (`wasm32`) DOM overlay hosting for [`El::native_view`](crate::El::native_view) and
//! [`NativeView`](super::NativeView).
//!
//! Each [`NativeView`](super::NativeView) owns a pair of DOM `<div>` elements:
//! - an outer clipping wrapper (`data-rune-native-view-id`) positioned at the visible clipped CSS
//!   rectangle inside the canvas-aligned `[data-rune-native-views]` overlay layer, applying
//!   `clip-path` cutouts for non-modal overlays (`NativeViewDraw::occluders`), `z-index` stacking,
//!   `opacity`, `visibility`, `pointer-events`, and HTML `inert`;
//! - an inner app-facing host container (`data-rune-native-view-container`, `data-raw-handle`)
//!   positioned at `(rect.x - clip.x, rect.y - clip.y, rect.w, rect.h)` in CSS pixels so
//!   scroll/ancestor clipping never resizes the hosted `<iframe>` or DOM element, applying
//!   `border-radius` when rounded and auto-sizing direct child elements to its bounds.
//!
//! Pure-Rust frame planning, CSS `clip-path` path generation, and JS bridge contract serialization
//! live in [`plan`] so they compile and run under deterministic unit tests on all targets.

#[doc(hidden)] pub mod plan;
#[doc(hidden)] pub mod rounded_clip;

#[cfg(target_arch = "wasm32")]
#[doc(hidden)] pub mod backend;
#[cfg(target_arch = "wasm32")]
#[doc(hidden)] pub mod host;

#[cfg(target_arch = "wasm32")]
#[doc(hidden)] pub use self::backend::Backend;
#[cfg(target_arch = "wasm32")]
#[doc(hidden)] pub use self::host::{NativeViews, register_native_views};
