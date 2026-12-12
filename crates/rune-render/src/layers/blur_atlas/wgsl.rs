//! Accessors for the embedded blur-atlas WGSL shaders (`shaders/blur_atlas.wgsl` and
//! `clip.wgsl` + `shaders/blur_atlas_composite.wgsl`).

/// Instanced separable Gaussian / prefilter / reconstruct shader (`shaders/blur_atlas.wgsl`).
pub const BLUR_WGSL: &str = crate::uber_wgsl::BLUR_ATLAS;

/// Complete composite WGSL source (`clip.wgsl` + `shaders/blur_atlas_composite.wgsl`).
pub fn composite_source() -> &'static str {
    crate::uber_wgsl::blur_atlas_composite()
}
