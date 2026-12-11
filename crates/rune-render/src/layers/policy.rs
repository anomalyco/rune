use super::*;

/// True for the 8-bit SDR render formats that use 4 B/px isolated layers; HDR, wide-color, and
/// 10-bit (`Rgb10a2Unorm`) formats stay on `Rgba16Float` (8 B/px).
#[inline]
pub const fn is_sdr_8bit(f: wgpu::TextureFormat) -> bool {
    use wgpu::TextureFormat as F;
    matches!(
        f,
        F::Rgba8Unorm | F::Bgra8Unorm | F::Rgba8UnormSrgb | F::Bgra8UnormSrgb
    )
}
/// Aligned 8-bit SDR reuses `surface_format` (no extra uber PSO); mismatched SDR uses `Rgba8Unorm*`; HDR/10-bit uses `Rgba16Float`.
#[inline]
pub const fn format_for(
    surface_format: wgpu::TextureFormat,
    srgb_blend: bool,
) -> wgpu::TextureFormat {
    use wgpu::TextureFormat as F;
    match (surface_format, srgb_blend) {
        (F::Bgra8Unorm | F::Rgba8Unorm, true) | (F::Bgra8UnormSrgb | F::Rgba8UnormSrgb, false) => {
            surface_format
        }
        (F::Bgra8UnormSrgb | F::Rgba8UnormSrgb, true) => F::Rgba8Unorm,
        (F::Bgra8Unorm | F::Rgba8Unorm, false) => F::Rgba8UnormSrgb,
        _ => F::Rgba16Float,
    }
}

/// Compact 3-bit discriminant for the five formats `Renderer::layer_format` can return (avoiding
/// storing 12-byte `#[repr(C)] wgpu::TextureFormat` inside per-target render signatures and plan
/// guards).
#[inline]
pub(crate) const fn layer_format_tag(f: wgpu::TextureFormat) -> u8 {
    use wgpu::TextureFormat as F;
    match f {
        F::Rgba8Unorm => 0,
        F::Bgra8Unorm => 1,
        F::Rgba8UnormSrgb => 2,
        F::Bgra8UnormSrgb => 3,
        F::Rgba16Float => 4,
        _ => 5,
    }
}
/// Reference pixel stride (`Rgba16Float`, 8 B/px) for [`DEFAULT_CACHE_BUDGET`] and [`SPARE_BYTES`].
pub const BUDGET_REF_BPP: u64 = 8;
/// Default offscreen texture budget for `El::cache` subtrees at 8 B/px (32 MiB);
/// SDR 4 B/px formats scale to 16 MiB via [`default_cache_budget_for_bpp`] for identical pixel capacity.
#[cfg(not(target_arch = "wasm32"))]
pub const DEFAULT_CACHE_BUDGET: u64 = 32 * 1024 * 1024;
/// Default offscreen texture budget for `El::cache` subtrees at 8 B/px on `wasm32` (28 MiB;
/// 14 MiB on 4 B/px SDR via [`default_cache_budget_for_bpp`] so a full-screen 3x mobile viewport
/// fits monolithic without tile-rounding overhead).
#[cfg(target_arch = "wasm32")]
pub const DEFAULT_CACHE_BUDGET: u64 = 28 * 1024 * 1024;
/// Spare layer target pool ceiling at 8 B/px (`Layers::spare`, 16 MiB); SDR 4 B/px formats scale to
/// 8 MiB via [`spare_bytes_for_bpp`], alongside `MAX_SPARE_TARGETS`.
#[cfg(not(target_arch = "wasm32"))]
pub const SPARE_BYTES: u64 = 16 * 1024 * 1024;
/// Spare layer target pool ceiling at 8 B/px on `wasm32` (`Layers::spare`, 8 MiB; 4 MiB on 4 B/px SDR).
#[cfg(target_arch = "wasm32")]
pub const SPARE_BYTES: u64 = 8 * 1024 * 1024;
/// Target count caps preserving exact 1:1 64×64 bucket parity with [`DEFAULT_CACHE_BUDGET`] and
/// [`SPARE_BYTES`] (and D3D12 `MAX_VIEWS = 16,384` on desktop).
#[cfg(not(target_arch = "wasm32"))]
pub const MAX_RETAINED_TARGETS: usize = 1024;
#[cfg(target_arch = "wasm32")]
pub const MAX_RETAINED_TARGETS: usize = 896;
#[cfg(not(target_arch = "wasm32"))]
pub const MAX_SPARE_TARGETS: usize = 512;
#[cfg(target_arch = "wasm32")]
pub const MAX_SPARE_TARGETS: usize = 256;
/// Maximum width or height of a cached subtree's offscreen texture in device pixels.
#[cfg(not(target_arch = "wasm32"))]
pub const MAX_CACHE_DIM: u32 = 4096;
/// Maximum width or height of a cached subtree's offscreen texture in device pixels on `wasm32`
/// (3072 px fits 3x mobile viewports such as 1290×2796 monolithic; larger subtrees route to
/// viewport-culled `512×512` tiled backing).
#[cfg(target_arch = "wasm32")]
pub const MAX_CACHE_DIM: u32 = 3072;

/// Scales [`DEFAULT_CACHE_BUDGET`] proportionally to `bpp` (16 MiB at 4 B/px SDR, 32 MiB at 8 B/px HDR).
#[inline]
pub const fn default_cache_budget_for_bpp(bpp: u64) -> u64 {
    (DEFAULT_CACHE_BUDGET / BUDGET_REF_BPP).saturating_mul(bpp)
}

/// Scales [`SPARE_BYTES`] proportionally to `bpp` (8 MiB at 4 B/px SDR, 16 MiB at 8 B/px HDR).
#[inline]
pub const fn spare_bytes_for_bpp(bpp: u64) -> u64 {
    (SPARE_BYTES / BUDGET_REF_BPP).saturating_mul(bpp)
}

/// Whether `Layers::cache_budget` tracks the format-scaled default or a caller override.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BudgetSync {
    /// Tracks `default_cache_budget_for_bpp(bpp)`; stores the last default written to `cache_budget`.
    Default(u64),
    /// Caller set an explicit byte budget; preserve it across SDR <-> HDR format switches.
    Explicit,
}

/// Pure transition syncing `cache_budget` with the active layer format's `bpp`.
pub fn step_budget_sync(state: &mut BudgetSync, observed_budget: u64, bpp: u64) -> Option<u64> {
    match *state {
        BudgetSync::Default(applied) if observed_budget != applied => {
            *state = BudgetSync::Explicit;
            None
        }
        BudgetSync::Default(_) => {
            let next = default_cache_budget_for_bpp(bpp);
            *state = BudgetSync::Default(next);
            Some(next)
        }
        BudgetSync::Explicit => None,
    }
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub fn spec_isolates(
    has_cache: bool,
    has_shader: bool,
    opacity: f32,
    blend: Blend,
    additive_parent: bool,
    blur: f32,
    fade: [u32; 4],
    clip: [f32; 4],
    has_turn: bool,
    hole: [f32; 4],
) -> bool {
    has_cache
        || has_shader
        || opacity != 1.0
        || blend != Blend::SourceOver
        || additive_parent
        || blur != 0.0
        || fade[3] != 0
        || clip != NO_CLIP
        || has_turn
        || hole[3] != 0.0
}

/// Scans `instances` for visible layer scopes that require `Feature::Isolation`,
/// `Feature::PlusLighter`, or `Feature::LayerBlur`, matching `prepare_layers` / `isolates`.
#[cfg(any(target_arch = "wasm32", any(test, feature = "test-hooks")))]
pub fn needed_layer_features(instances: &[Instance]) -> (bool, bool, bool) {
    const FLAG_HIDDEN: u8 = 1 << 0;
    const FLAG_ADDITIVE: u8 = 1 << 1;
    let (mut isolation, mut plus_lighter, mut blur) = (false, false, false);
    let mut stack: Vec<u8> = Vec::new();
    for i in instances {
        match i.kind() {
            Some(Kind::Layer) => {
                let parent_flags = stack.last().copied().unwrap_or(0);
                let parent_hidden = (parent_flags & FLAG_HIDDEN) != 0;
                let parent_additive = (parent_flags & FLAG_ADDITIVE) != 0;
                let opacity = i.fill[3].clamp(0.0, 1.0);
                let hidden = parent_hidden || opacity == 0.0;
                let blend = i.layer_blend();
                let blend_mode = i.layer_blend_mode();
                let additive = blend == Blend::PlusLighter;
                stack.push(
                    if hidden { FLAG_HIDDEN } else { 0 } | if additive { FLAG_ADDITIVE } else { 0 },
                );
                if !hidden {
                    let sigma = layer_blur::sigma(i.params[2]);
                    let cache = i.params[3] == 1.0;
                    let shader = i.params[3] == LAYER_SHADER_PARAM
                        || i.params[3] == LAYER_MASK_PARAM
                        || i.params[3] == LAYER_MOTION_BLUR_PARAM
                        || i.params[3] == LAYER_SCROLL_FADE_BLUR_PARAM
                        || i.params[3] == LAYER_DROP_SHADOW_PARAM
                        || i.layer_fade_stops().is_some();
                    let turn = i.layer_transform().is_some();
                    let hole = if cache { [0.0; 4] } else { i.radii };
                    plus_lighter |= additive;
                    blur |= sigma > 0.0;
                    isolation |= !blend_mode.is_normal()
                        || spec_isolates(
                            cache,
                            shader,
                            opacity,
                            blend,
                            parent_additive,
                            sigma,
                            i.fade,
                            i.clip,
                            turn,
                            hole,
                        );
                }
            }
            Some(Kind::LayerEnd) => {
                stack.pop();
            }
            _ => {}
        }
    }
    (isolation, plus_lighter, blur)
}
