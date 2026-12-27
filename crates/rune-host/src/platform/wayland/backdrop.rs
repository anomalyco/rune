//! Native Wayland compositor behind-window blur (`ext_background_effect_v1`, with
//! `org_kde_kwin_blur_manager` fallback on KDE Plasma 5.x–6.6.x).
//!
//! Powers both whole-surface `WindowBackdrop::Blur` and per-element shaped
//! `El::system_material` blur regions when `WindowBackdrop::None` is active.
//! The eligibility policy, protocol state machine (`policy`), and surface-local logical region
//! geometry (`region`) compile and run unit tests on every platform behind a narrow
//! `WaylandBlurSeam` trait. The Wayland wire backend (`wire`) compiles on desktop Unix targets
//! only, sharing one per-display controller with zero background threads.

#[doc(hidden)] pub mod policy;
#[doc(hidden)] pub mod region;
#[cfg(test)]
mod region_tests;
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[doc(hidden)] pub mod wire;

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[doc(hidden)] pub use wire::SurfaceBlur;
