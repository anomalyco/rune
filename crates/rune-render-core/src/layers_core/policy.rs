#[cfg(any(target_arch = "wasm32", any(test, feature = "test-hooks")))]
use rune_paint::{
    Instance, Kind, LAYER_DROP_SHADOW_PARAM, LAYER_MASK_PARAM, LAYER_MOTION_BLUR_PARAM,
    LAYER_RENDER_EFFECT_PARAM,
    LAYER_SCROLL_FADE_BLUR_PARAM, LAYER_SHADER_PARAM,
};
use rune_paint::{Blend, NO_CLIP};

/// True for the 8-bit SDR render formats that use 4 B/px isolated layers; HDR, wide-color, and
/// 10-bit (`Rgb10a2Unorm`) formats stay on `Rgba16Float` (8 B/px).
#[inline]
pub const fn is_sdr_8bit(f: rune_gpu::TextureFormat) -> bool {
    use rune_gpu::TextureFormat as F;
    matches!(
        f,
        F::Rgba8Unorm | F::Bgra8Unorm | F::Rgba8UnormSrgb | F::Bgra8UnormSrgb
    )
}
/// Aligned 8-bit SDR reuses `surface_format` (no extra uber PSO); mismatched SDR uses `Rgba8Unorm*`; HDR/10-bit uses `Rgba16Float`.
#[inline]
pub const fn format_for(
    surface_format: rune_gpu::TextureFormat,
    srgb_blend: bool,
) -> rune_gpu::TextureFormat {
    use rune_gpu::TextureFormat as F;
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
#[doc(hidden)]
pub const fn layer_format_tag(f: rune_gpu::TextureFormat) -> u8 {
    use rune_gpu::TextureFormat as F;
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
/// [`SPARE_BYTES`] (and D3D12 `MAX_VIEWS = 32,768` on desktop; 14–16 slots/target).
#[cfg(not(target_arch = "wasm32"))]
pub const MAX_RETAINED_TARGETS: usize = 1024;
#[cfg(target_arch = "wasm32")]
pub const MAX_RETAINED_TARGETS: usize = 896;
#[cfg(not(target_arch = "wasm32"))]
pub const MAX_SPARE_TARGETS: usize = 512;
#[cfg(target_arch = "wasm32")]
pub const MAX_SPARE_TARGETS: usize = 256;
pub use rune_paint::MAX_CACHE_DIM;

/// Scales [`DEFAULT_CACHE_BUDGET`] proportionally to `bpp` (16 MiB at 4 B/px SDR, 32 MiB at 8 B/px HDR).
#[inline]
pub const fn default_cache_budget_for_bpp(bpp: u64) -> u64 {
    (DEFAULT_CACHE_BUDGET / BUDGET_REF_BPP).saturating_mul(bpp)
}

/// Spare layer target pool ceiling at 8 B/px on integrated GPUs (`DeviceType::IntegratedGpu`:
/// `4 MiB` at 8 B/px HDR, `2 MiB` at 4 B/px SDR via [`SparePolicy::max_bytes_for_bpp`]).
pub const IGPU_SPARE_BYTES: u64 = 4 * 1024 * 1024;
/// Maximum spare layer targets kept on integrated GPUs (`DeviceType::IntegratedGpu`).
pub const IGPU_MAX_SPARE_TARGETS: usize = 6;
/// Drawn frames before excess spares above `WARM_SPARE_TARGETS` or `warm_spare_bytes` are trimmed
/// on integrated GPUs (`16` frames instead of waiting `120` drawn frames).
pub const IGPU_EXCESS_SPARE_GRACE_FRAMES: u64 = 16;

/// Spare layer target pool ceiling at 8 B/px on desktop Apple Silicon Metal GPUs
/// (`8 MiB` at 8 B/px HDR, `4 MiB` at 4 B/px SDR via [`SparePolicy::max_bytes_for_bpp`]).
///
/// Double [`IGPU_SPARE_BYTES`] so Apple Silicon unified-memory Macs keep burst reuse beyond
/// Intel's `2 MiB` SDR cap (matching `APPLE_TBDR_RETAINED_MAX_BYTES = 8 MiB`), while halving
/// [`SPARE_BYTES`] so rapid layer growth cannot keep `16 MiB` of outgrown HDR targets parked.
pub const APPLE_SILICON_SPARE_BYTES: u64 = 8 * 1024 * 1024;
/// Maximum spare layer targets kept on desktop Apple Silicon Metal GPUs
/// ([`SparePolicy::APPLE_SILICON`]), matching `LayerSlabs::INITIAL_CAPACITY` (`16`).
pub const APPLE_SILICON_MAX_SPARE_TARGETS: usize = 16;
/// Drawn frames before excess spares above `WARM_SPARE_TARGETS` or `warm_spare_bytes` are trimmed
/// on desktop Apple Silicon Metal GPUs (`16` frames instead of waiting `120` drawn frames,
/// matching [`IGPU_EXCESS_SPARE_GRACE_FRAMES`] and `APPLE_TBDR_BEHIND_RELEASE_FRAMES`).
pub const APPLE_SILICON_EXCESS_SPARE_GRACE_FRAMES: u64 = 16;

/// Spare layer target pool ceiling at 8 B/px on mobile TBDR GPUs (Android / iOS hardware GPUs:
/// `32 MiB` at 8 B/px HDR, `16 MiB` at 4 B/px SDR via [`SparePolicy::max_bytes_for_bpp`]).
///
/// Fits a full-screen 3× mobile sheet or detail target (e.g. `1220×2712` -> `1280×2752`
/// bucketed = `13.44 MiB` SDR) so repeated sheet open/dismiss recycles from [`Layers::spare`]
/// without synchronous `vkCreateImage` allocations, while `give_back()` / `onTrimMemory` /
/// backgrounding still releases spares immediately.
pub const MOBILE_TBDR_SPARE_BYTES: u64 = 32 * 1024 * 1024;
/// Maximum spare layer targets kept on mobile TBDR GPUs ([`SparePolicy::MOBILE_TBDR`]).
pub const MOBILE_TBDR_MAX_SPARE_TARGETS: usize = 3;
/// Drawn frames an unused spare target stays warm while foregrounded on mobile TBDR GPUs
/// (`360` frames ≈ `3 s` at `120 Hz`, `6 s` at `60 Hz`; released immediately on `give_back()`).
pub const MOBILE_TBDR_SPARE_GRACE_FRAMES: u64 = 360;

/// Scales [`SPARE_BYTES`] proportionally to `bpp` (8 MiB at 4 B/px SDR, 16 MiB at 8 B/px HDR).
#[inline]
pub const fn spare_bytes_for_bpp(bpp: u64) -> u64 {
    (SPARE_BYTES / BUDGET_REF_BPP).saturating_mul(bpp)
}

/// Device-tier spare layer pool retention policy (`DeviceType::IntegratedGpu` vs desktop Apple
/// Silicon vs mobile TBDR vs discrete/other).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SparePolicy {
    /// Maximum parked spare targets kept in [`Layers::spare`].
    pub max_targets: usize,
    /// Reference spare pool byte ceiling at [`BUDGET_REF_BPP`] (`8 B/px`).
    pub max_bytes_at_ref_bpp: u64,
    /// Drawn frames an unused spare target stays warm before frame-cadence expiry evicts it.
    pub trim_grace_frames: u64,
    /// Drawn frames before spares exceeding `WARM_SPARE_TARGETS` or `warm_spare_bytes` are trimmed
    /// on frame cadence (`None` uses only [`Self::trim_grace_frames`] expiry).
    pub excess_trim_grace_frames: Option<u64>,
}

impl SparePolicy {
    /// Standard policy for discrete GPUs and non-integrated adapters.
    pub const STANDARD: Self = Self {
        max_targets: MAX_SPARE_TARGETS,
        max_bytes_at_ref_bpp: SPARE_BYTES,
        trim_grace_frames: super::SPARE_TRIM_GRACE_FRAMES,
        excess_trim_grace_frames: None,
    };

    /// Tighter retention policy for desktop integrated GPUs (`DeviceType::IntegratedGpu`): caps
    /// spares to `6` targets / `2 MiB` (at 4 B/px SDR; `4 MiB` at 8 B/px HDR) and trims aged
    /// spares above `WARM_SPARE_TARGETS` (`4`) or `warm_spare_bytes` after `16` drawn frames.
    pub const INTEGRATED_GPU: Self = Self {
        max_targets: IGPU_MAX_SPARE_TARGETS,
        max_bytes_at_ref_bpp: IGPU_SPARE_BYTES,
        trim_grace_frames: super::SPARE_TRIM_GRACE_FRAMES,
        excess_trim_grace_frames: Some(IGPU_EXCESS_SPARE_GRACE_FRAMES),
    };

    /// Unified-memory retention policy for desktop Apple Silicon Metal GPUs: caps burst spares to
    /// `16` targets / `4 MiB` at 4 B/px SDR (`8 MiB` at 8 B/px HDR), keeps hot spares within
    /// `WARM_SPARE_TARGETS` (`4`) and `warm_spare_bytes` (`1 MiB` SDR / `2 MiB` HDR) for the full
    /// `120`-frame grace window, and trims aged excess spares above that floor after `16` drawn
    /// frames.
    pub const APPLE_SILICON: Self = Self {
        max_targets: APPLE_SILICON_MAX_SPARE_TARGETS,
        max_bytes_at_ref_bpp: APPLE_SILICON_SPARE_BYTES,
        trim_grace_frames: super::SPARE_TRIM_GRACE_FRAMES,
        excess_trim_grace_frames: Some(APPLE_SILICON_EXCESS_SPARE_GRACE_FRAMES),
    };

    /// Mobile TBDR retention policy for Android and iOS hardware GPUs: keeps up to `3` spare
    /// targets within `16 MiB` at 4 B/px SDR (`32 MiB` at 8 B/px HDR) across a `360`-frame
    /// foreground grace window so full-screen sheets and detail transitions recycle without
    /// synchronous image allocation, while releasing immediately on `give_back()`.
    pub const MOBILE_TBDR: Self = Self {
        max_targets: MOBILE_TBDR_MAX_SPARE_TARGETS,
        max_bytes_at_ref_bpp: MOBILE_TBDR_SPARE_BYTES,
        trim_grace_frames: MOBILE_TBDR_SPARE_GRACE_FRAMES,
        excess_trim_grace_frames: None,
    };

    /// Selects the desktop spare retention policy for `device_type`.
    #[inline]
    pub const fn for_device_type(device_type: rune_gpu::DeviceType) -> Self {
        match device_type {
            rune_gpu::DeviceType::IntegratedGpu => Self::INTEGRATED_GPU,
            _ => Self::STANDARD,
        }
    }

    /// Selects the spare retention policy for `info` on the current build target.
    ///
    /// Mobile hardware GPUs on Android and iOS select [`Self::MOBILE_TBDR`] even when the driver
    /// reports [`wgpu::DeviceType::IntegratedGpu`] (as Qualcomm Adreno, ARM Mali/Immortalis, and
    /// Apple A-series GPUs do). Desktop Apple Silicon Metal GPUs select [`Self::APPLE_SILICON`]
    /// (`4 MiB` SDR / `8 MiB` HDR burst cap with `16`-frame excess trimming above the warm floor),
    /// software/virtual adapters stay on [`Self::STANDARD`], and other desktop integrated GPUs
    /// (including Intel integrated Macs on Metal) keep [`Self::INTEGRATED_GPU`] (`2 MiB` SDR cap).
    #[inline]
    pub fn for_adapter_info(info: &rune_gpu::AdapterInfo) -> Self {
        Self::for_adapter_info_for_target(info, cfg!(any(target_os = "android", target_os = "ios")))
    }

    /// Pure policy selector parameterized by `is_mobile_os` so unit tests on every host OS can
    /// verify Android/iOS mobile hardware GPU selection alongside desktop Apple Silicon, iGPU, and
    /// discrete GPUs.
    #[inline]
    pub fn for_adapter_info_for_target(info: &rune_gpu::AdapterInfo, is_mobile_os: bool) -> Self {
        const APPLE_VENDOR_ID: u32 = 0x106B;
        if is_mobile_os {
            return match info.device_type {
                rune_gpu::DeviceType::IntegratedGpu | rune_gpu::DeviceType::DiscreteGpu => {
                    Self::MOBILE_TBDR
                }
                rune_gpu::DeviceType::Other if rune_gpu::present_policy::is_mobile_gpu(info) => {
                    Self::MOBILE_TBDR
                }
                _ => Self::STANDARD,
            };
        }
        let is_apple_metal = info.backend == rune_gpu::Backend::Metal
            && (info.vendor == APPLE_VENDOR_ID
                || (info.vendor == 0
                    && info
                        .name
                        .as_bytes()
                        .get(..5)
                        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"apple"))));
        if is_apple_metal {
            const PARAVIRTUAL: &[u8] = b"paravirtual";
            let is_hardware = matches!(
                info.device_type,
                rune_gpu::DeviceType::IntegratedGpu | rune_gpu::DeviceType::DiscreteGpu
            );
            let is_paravirtual = info
                .name
                .as_bytes()
                .windows(PARAVIRTUAL.len())
                .any(|w| w.eq_ignore_ascii_case(PARAVIRTUAL));
            return if is_hardware && !is_paravirtual {
                Self::APPLE_SILICON
            } else {
                Self::STANDARD
            };
        }
        Self::for_device_type(info.device_type)
    }

    /// Scales [`Self::max_bytes_at_ref_bpp`] proportionally to `bpp` (`2 MiB` at 4 B/px SDR and
    /// `4 MiB` at 8 B/px HDR on desktop integrated GPUs; `4 MiB` / `8 MiB` on desktop Apple
    /// Silicon Metal GPUs; `16 MiB` / `32 MiB` on mobile TBDR GPUs; `8 MiB` / `16 MiB` on discrete
    /// GPUs).
    #[inline]
    pub const fn max_bytes_for_bpp(self, bpp: u64) -> u64 {
        (self.max_bytes_at_ref_bpp / BUDGET_REF_BPP).saturating_mul(bpp)
    }
}

impl Default for SparePolicy {
    #[inline]
    fn default() -> Self {
        Self::STANDARD
    }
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

/// Clamps a layer opacity to `[0.0, 1.0]`, mapping `NaN`, non-finite, and `<= 0.0` values to `0.0`.
#[inline]
#[doc(hidden)]
pub fn sanitize_layer_opacity(v: f32) -> f32 {
    if v.is_finite() && v > 0.0 {
        v.min(1.0)
    } else {
        0.0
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
                let opacity = sanitize_layer_opacity(i.fill[3]);
                let hidden = parent_hidden || opacity == 0.0;
                let blend = i.layer_blend();
                let blend_mode = i.layer_blend_mode();
                let additive = blend == Blend::PlusLighter;
                stack.push(
                    if hidden { FLAG_HIDDEN } else { 0 } | if additive { FLAG_ADDITIVE } else { 0 },
                );
                if !hidden {
                    let sigma = rune_paint::layer_blur_sigma(i.params[2]);
                    let cache = i.params[3] == 1.0;
                    let shader = i.params[3] == LAYER_SHADER_PARAM
                        || i.params[3] == LAYER_MASK_PARAM
                        || i.params[3] == LAYER_MOTION_BLUR_PARAM
                        || i.params[3] == LAYER_SCROLL_FADE_BLUR_PARAM
                        || i.params[3] == LAYER_DROP_SHADOW_PARAM
                        || i.params[3] == LAYER_RENDER_EFFECT_PARAM
                        || i.layer_fade_stops().is_some();
                    let turn = i.layer_transform().is_some();
                    let hole = if cache { [0.0; 4] } else { i.radii };
                    plus_lighter |= additive;
                    blur |= sigma > 0.0;
                    isolation |= i.layer_isolated()
                        || !blend_mode.is_normal()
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
