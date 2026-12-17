//! Re-exports straight-alpha GPU pass and CPU un-premultiply helpers from [`rune_render`].

#[cfg(all(any(test, feature = "test-hooks"), target_os = "windows"))]
#[doc(hidden)] pub use rune_render_core::surface_alpha::WGSL;
#[cfg_attr(target_arch = "wasm32", allow(unused_imports))]
#[doc(hidden)] pub use rune_render_core::surface_alpha::AlphaSurface;
#[doc(hidden)] pub use rune_render_core::surface_alpha::premul_to_straight_rgba;
#[cfg(any(not(target_arch = "wasm32"), test, feature = "test-hooks"))]
#[doc(hidden)] pub use rune_render_core::surface_alpha::straight_alpha;
