//! Adapter-aware retained-damage gating policy for the full-window `"last frame"` texture.
//!
//! - **Apple Silicon TBDR and `wasm32`** (`RetainedDamagePolicy::AppleTbdr`): skips `> 8 MiB`
//!   targets (saving `20.7–41.4 MiB` on full Retina windows while keeping `<= 8 MiB` popups/aux
//!   windows on 2-frame priming) and releases `Behind` textures after `16` whole frames.
//! - **Mobile Vulkan / GLES TBDR GPUs** (`RetainedDamagePolicy::MobileTbdr`, e.g. Android and
//!   Qualcomm Adreno / ARM Mali / Immortalis / PowerVR / Samsung Xclipse): skips `> 32 MiB`
//!   targets, gates `> 8 MiB` non-scroll partial frames behind `8` consecutive small-area
//!   (`<= 20%`) frames (so `> 20%` sheets stay on a single `LoadOp::Clear` GMEM pass), preserves
//!   2-frame `ScrollBlit` priming, and releases `Behind` textures after `16` whole frames.
//! - **Low-fill-rate UMA and software GPUs** (`RetainedDamagePolicy::LowFillRateUma`, e.g. Intel
//!   Gen7.5–Gen11 HD/UHD/Iris non-Xe and CPU/WARP rasterizers): keeps standard two-frame priming
//!   and reuses `"last frame"` across all partial-damage areas (no `<= 20%` TBDR small-area
//!   rejection, avoiding double whole-frame overdraw on immediate-mode GPUs), and releases
//!   `Behind` for `>= 4 MiB` viewports via [`super::APPLE_TBDR_BEHIND_RELEASE_FRAMES`] (`16` frames).
//! - **Discrete GPUs** (`RetainedDamagePolicy::Disabled`): disable retained `"last frame"`
//!   partial-damage diffing/allocation and CPU occlusion culling across all target sizes so every
//!   frame redraws whole directly on the GPU without burning CPU cycles on a GPU-idle pipeline.
//! - **Modern integrated GPUs (Iris Xe / Arc) and other adapters**
//!   (`RetainedDamagePolicy::Standard`): keep the standard two-frame priming path and `16`-frame
//!   `Behind` release across all target sizes.

#![forbid(unsafe_code)]

use super::RetainedSpec;

/// Logical byte size floor (`4 MiB`) at or above which low-fill-rate UMA GPUs select
/// [`super::APPLE_TBDR_BEHIND_RELEASE_FRAMES`] (`16` frames) via
/// [`RetainedDamagePolicy::shortens_behind_release_for`] while preserving standard 2-frame priming
/// and full-area partial reuse without TBDR small-area rejection.
pub const LOW_FILL_RATE_UMA_GATE_MIN_BYTES: u64 = 4 << 20;
const _: () = assert!(LOW_FILL_RATE_UMA_GATE_MIN_BYTES < APPLE_TBDR_GATE_MIN_BYTES);

/// Whether `device_id` (paired with `rune_gpu::present_policy::INTEL_VENDOR_ID` and
/// `wgpu::DeviceType::IntegratedGpu`) belongs to a pre-Xe Intel integrated GPU generation
/// (Gen7.5 Haswell, Gen8 Broadwell/Cherryview, Gen9 Skylake/Apollo Lake, Gen9.5 Kaby/Amber/
/// Gemini/Coffee/Whiskey/Comet Lake, or Gen11 Ice/Elkhart/Jasper Lake).
///
/// Explicitly excludes Gen12+ Iris Xe, UHD 7xx, and Arc integrated/discrete GPUs (`0x9Axx`,
/// `0x4Cxx`, `0x46xx`, `0xA7xx`, `0x7Dxx`, `0x64xx`, `0x56xx`, `0xE2xx`).
pub const fn is_intel_pre_xe_integrated_device_id(device_id: u32) -> bool {
    matches!(
        device_id,
        0x0400..=0x04FF
            | 0x0A00..=0x0AFF
            | 0x0C00..=0x0CFF
            | 0x0D00..=0x0DFF
            | 0x1600..=0x163F
            | 0x22B0..=0x22B3
            | 0x1900..=0x193F
            | 0x1A84..=0x1A85
            | 0x5A84..=0x5A85
            | 0x5900..=0x593F
            | 0x87C0
            | 0x87CA
            | 0x3184..=0x3185
            | 0x3E90..=0x3EBF
            | 0x9B21..=0x9BFF
            | 0x8A50..=0x8A7F
            | 0x4541..=0x457F
            | 0x4E51..=0x4E7F
    )
}

/// Whether `lower` contains standalone `"hd graphics"` (not the substring inside `"uhd graphics"`).
fn has_standalone_hd_graphics(lower: &str) -> bool {
    let needle = "hd graphics";
    let bytes = lower.as_bytes();
    let mut offset = 0;
    while let Some(rel) = lower[offset..].find(needle) {
        let start = offset + rel;
        let preceded_by_alnum = start > 0 && bytes[start - 1].is_ascii_alphanumeric();
        if !preceded_by_alnum {
            return true;
        }
        offset = start + needle.len();
    }
    false
}

/// Parses the Intel UHD model number following `"uhd graphics"` (supporting optional `P` prefix,
/// e.g. `"uhd graphics 630"` -> `Some(630)`, `"uhd graphics p630"` -> `Some(630)`,
/// `"uhd graphics 770"` -> `Some(770)`, unnumbered `"uhd graphics"` -> `None`).
fn parse_intel_uhd_model(lower: &str) -> Option<u32> {
    let after = lower.split_once("uhd graphics")?.1.trim_start();
    let token = after
        .split(|c: char| !c.is_ascii_alphanumeric())
        .next()?;
    let digits = token.strip_prefix('p').unwrap_or(token);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse::<u32>().ok()
}

fn is_intel_pre_xe_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if lower.contains("arc") || lower.contains("xe") {
        return false;
    }
    has_standalone_hd_graphics(&lower)
        || parse_intel_uhd_model(&lower).is_some_and(|model| (600..=699).contains(&model))
        || lower.contains("iris")
}

/// Whether `info` describes a low-fill-rate UMA integrated GPU (pre-Xe Intel HD/UHD/Iris) or
/// CPU/software rasterizer (such as Windows DX12 WARP or llvmpipe).
///
/// Discrete GPUs, Apple Silicon GPUs (governed by [`RetainedDamagePolicy::AppleTbdr`]), and
/// modern Intel Iris Xe / Arc GPUs return `false`.
pub fn is_low_fill_rate_uma(info: &rune_gpu::AdapterInfo) -> bool {
    if info.device_type == rune_gpu::DeviceType::Cpu || rune_gpu::present_policy::is_dx12_warp(info) {
        return true;
    }
    if info.device_type != rune_gpu::DeviceType::IntegratedGpu {
        return false;
    }
    if info.vendor != rune_gpu::present_policy::INTEL_VENDOR_ID {
        return false;
    }
    if info.device != 0 {
        is_intel_pre_xe_integrated_device_id(info.device)
    } else {
        is_intel_pre_xe_name(&info.name)
    }
}

/// Runtime gating policy for the full-window `"last frame"` partial-damage texture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RetainedDamagePolicy {
    /// Standard desktop/modern-integrated policy: 2-frame priming and `16`-frame `Behind`
    /// release with no viewport-size small-area gate.
    Standard,
    /// Discrete GPU policy: skips retained `"last frame"` partial-damage diffing/allocation and
    /// CPU occlusion culling across all target sizes so frames draw whole directly on the GPU.
    Disabled,
    /// Apple Silicon TBDR and `wasm32` policy: skips `> 8 MiB` targets (keeping `<= 8 MiB`
    /// popups/aux windows on 2-frame priming) and releases `Behind` textures after `16` whole
    /// frames.
    AppleTbdr,
    /// Mobile Vulkan / GLES TBDR policy (Android and Qualcomm Adreno / ARM Mali / Immortalis /
    /// Imagination PowerVR / Samsung Xclipse): skips `> 32 MiB` targets, gates `> 8 MiB`
    /// non-scroll partial updates behind `8` consecutive small-area (`<= 20%`) frames while
    /// preserving 2-frame `ScrollBlit` priming, and releases `Behind` textures after `16` frames.
    MobileTbdr,
    /// Low-fill-rate UMA / software GPU policy: keeps standard 2-frame priming and full-area
    /// partial reuse without TBDR small-area rejection, and selects `Behind` release for
    /// `>= 4 MiB` viewports via [`super::APPLE_TBDR_BEHIND_RELEASE_FRAMES`] (`16` whole frames).
    LowFillRateUma,
}

impl Default for RetainedDamagePolicy {
    #[inline]
    fn default() -> Self {
        Self::platform_default()
    }
}

impl RetainedDamagePolicy {
    /// Compile-time target default when no adapter has been attached yet.
    #[inline]
    pub const fn platform_default() -> Self {
        if USE_TBDR_RETAINED_GATE {
            Self::AppleTbdr
        } else if cfg!(target_os = "android") {
            Self::MobileTbdr
        } else {
            Self::Standard
        }
    }

    /// Selects the retained-damage policy for `adapter` (or [`Self::platform_default`] when
    /// detached).
    pub fn for_adapter(adapter: Option<&rune_gpu::Adapter>) -> Self {
        if USE_TBDR_RETAINED_GATE {
            return Self::AppleTbdr;
        }
        match adapter {
            Some(a) => Self::for_adapter_info(&a.get_info()),
            None => Self::platform_default(),
        }
    }

    /// Selects the retained-damage policy for `info` on the current build target.
    pub fn for_adapter_info(info: &rune_gpu::AdapterInfo) -> Self {
        Self::for_adapter_info_for_target(info, USE_TBDR_RETAINED_GATE, cfg!(target_os = "android"))
    }

    /// Pure policy selector parameterized by `use_apple_tbdr` so unit tests can verify Apple
    /// Silicon, `wasm32`, mobile TBDR, low-fill-rate UMA, and discrete/modern adapters on every
    /// host OS.
    pub fn for_adapter_info_with(info: &rune_gpu::AdapterInfo, use_apple_tbdr: bool) -> Self {
        Self::for_adapter_info_for_target(info, use_apple_tbdr, false)
    }

    /// Pure policy selector parameterized by `use_apple_tbdr` and `is_android` so unit tests can
    /// verify Android fallback behavior alongside desktop and mobile adapters on every host OS.
    ///
    /// Android targets always select [`Self::MobileTbdr`] (unless `use_apple_tbdr`). On other
    /// targets, mobile GPU detection is restricted to Vulkan/GLES backends so Windows DX12
    /// Snapdragon laptops stay on [`Self::Standard`].
    pub fn for_adapter_info_for_target(
        info: &rune_gpu::AdapterInfo,
        use_apple_tbdr: bool,
        is_android: bool,
    ) -> Self {
        if use_apple_tbdr {
            Self::AppleTbdr
        } else if is_android
            || (matches!(info.backend, rune_gpu::Backend::Vulkan | rune_gpu::Backend::Gl)
                && rune_gpu::present_policy::is_mobile_gpu(info))
        {
            Self::MobileTbdr
        } else if is_low_fill_rate_uma(info) {
            Self::LowFillRateUma
        } else if info.device_type == rune_gpu::DeviceType::DiscreteGpu {
            Self::Disabled
        } else {
            Self::Standard
        }
    }

    /// Whether this policy disables retained partial damage and CPU occlusion culling entirely.
    #[inline]
    pub const fn is_disabled(self) -> bool {
        matches!(self, Self::Disabled)
    }

    /// Lifts [`Self::AppleTbdr`]'s `8 MiB` surface-size cap to [`Self::Standard`] when a window
    /// explicitly opts into retaining partial-damage backing textures on large surfaces.
    ///
    /// Returns `self` unchanged when `opt_in` is `false` or for every other policy
    /// (`Standard`, `Disabled`, `MobileTbdr`, `LowFillRateUma`). Adapter correctness guards (Windows 10
    /// `< 19041`, DX12 WARP, legacy Intel DX12) and `RUNE_WHOLE_FRAMES=1` still take precedence
    /// during frame preparation.
    #[inline]
    pub const fn with_large_damage_opt_in(self, opt_in: bool) -> Self {
        if opt_in && matches!(self, Self::AppleTbdr) {
            Self::Standard
        } else {
            self
        }
    }

    /// Whether this policy skips retained-damage allocation completely for `(size, format)`.
    #[inline]
    pub fn exceeds_cap_for(self, size: (u32, u32), format: rune_gpu::TextureFormat) -> bool {
        match self {
            Self::Disabled => true,
            Self::AppleTbdr => RetainedSpec::exceeds_apple_tbdr_cap_for(size, format),
            Self::MobileTbdr => {
                RetainedSpec::logical_bytes_for(size, format) > MOBILE_TBDR_RETAINED_MAX_BYTES
            }
            Self::LowFillRateUma | Self::Standard => false,
        }
    }

    /// Whether this policy gates `(size, format)` behind [`super::TbdrDamageGate`] (`8` consecutive
    /// `<= 20%` small-area frames, rejecting `> 20%` partial frames).
    ///
    /// Active on [`Self::AppleTbdr`] and [`Self::MobileTbdr`] (`> 8 MiB`). Immediate-mode GPUs
    /// (`Standard` and `LowFillRateUma`) return `false`, keeping 2-frame priming and full-area
    /// partial reuse.
    #[inline]
    pub fn gates_small_area_for(self, size: (u32, u32), format: rune_gpu::TextureFormat) -> bool {
        matches!(self, Self::AppleTbdr | Self::MobileTbdr)
            && RetainedSpec::logical_bytes_for(size, format) > APPLE_TBDR_GATE_MIN_BYTES
    }

    /// Whether this policy selects [`super::APPLE_TBDR_BEHIND_RELEASE_FRAMES`] (`16` frames)
    /// for `(size, format)` across sustained whole-frame bursts.
    #[inline]
    pub fn shortens_behind_release_for(
        self,
        size: (u32, u32),
        format: rune_gpu::TextureFormat,
    ) -> bool {
        let bytes = RetainedSpec::logical_bytes_for(size, format);
        match self {
            Self::Standard | Self::Disabled => false,
            Self::AppleTbdr | Self::MobileTbdr => bytes > APPLE_TBDR_GATE_MIN_BYTES,
            Self::LowFillRateUma => bytes >= LOW_FILL_RATE_UMA_GATE_MIN_BYTES,
        }
    }

    /// Static diagnostic reason returned when an armed draw is rejected by this policy.
    #[inline]
    pub const fn reject_reason(self, exceeded_cap: bool) -> &'static str {
        match (self, exceeded_cap) {
            (Self::Disabled, _) => "discrete gpu",
            (Self::AppleTbdr, true) => "apple tbdr size",
            (Self::AppleTbdr, false) => "apple tbdr area",
            (Self::MobileTbdr, true) => "mobile tbdr size",
            (Self::MobileTbdr, false) => "mobile tbdr area",
            (Self::LowFillRateUma, _) => "low fill rate uma area",
            (Self::Standard, _) => "damage gate",
        }
    }

    /// Static diagnostic reason returned when an armed draw is rejected by this policy or by
    /// unfocused retained-damage suppression.
    #[inline]
    pub const fn reject_reason_for(
        self,
        exceeded_cap: bool,
        suppressed_unfocused: bool,
    ) -> &'static str {
        if !exceeded_cap && suppressed_unfocused {
            "unfocused"
        } else {
            self.reject_reason(exceeded_cap)
        }
    }
}

/// Whether this build targets an Apple Silicon TBDR GPU (`aarch64` macOS/iOS, excluding
/// `x86_64` Intel/AMD Macs).
pub const IS_APPLE_SILICON_TBDR: bool = cfg!(all(target_vendor = "apple", target_arch = "aarch64"));

/// Whether this build enables the Apple Silicon TBDR / `wasm32` retained-damage policy
/// (`> 8 MiB` bypass and 16-frame `Behind` release).
pub const USE_TBDR_RETAINED_GATE: bool = cfg!(any(
    all(target_vendor = "apple", target_arch = "aarch64"),
    target_arch = "wasm32"
));
const _: () = assert!(!IS_APPLE_SILICON_TBDR || USE_TBDR_RETAINED_GATE);

/// Maximum logical byte size (`width * height * bpp`) of the full-window `"last frame"`
/// partial-damage texture allowed on Apple Silicon TBDR GPUs (`8 MiB`).
///
/// Keeps `<= 8 MiB` popups/panels on 2-frame priming while full Retina windows (`> 8 MiB`) draw
/// whole directly in Apple TBDR tile SRAM with `0 B` retained-damage VRAM.
pub const APPLE_TBDR_RETAINED_MAX_BYTES: u64 = 8 << 20;

/// Maximum logical byte size allowed on mobile Vulkan/GLES TBDR GPUs (`32 MiB`).
pub const MOBILE_TBDR_RETAINED_MAX_BYTES: u64 = 32 << 20;

/// Logical byte size floor (`8 MiB`) above which mobile TBDR GPUs gate `"last frame"`
/// allocation behind [`APPLE_TBDR_SMALL_AREA_FRAMES`] consecutive small-area frames.
pub const APPLE_TBDR_GATE_MIN_BYTES: u64 = 8 << 20;
const _: () = assert!(APPLE_TBDR_GATE_MIN_BYTES <= APPLE_TBDR_RETAINED_MAX_BYTES);
const _: () = assert!(APPLE_TBDR_GATE_MIN_BYTES < MOBILE_TBDR_RETAINED_MAX_BYTES);

/// Consecutive small-area (`<= 20%` viewport) armed frames required on Apple Silicon TBDR
/// viewports above [`APPLE_TBDR_GATE_MIN_BYTES`] before allocating `"last frame"`.
pub const APPLE_TBDR_SMALL_AREA_FRAMES: u32 = 8;
const _: () = assert!(APPLE_TBDR_SMALL_AREA_FRAMES >= 2);

/// Consecutive whole/unarmed/failed frames `RetainedState::Behind` keeps a gated
/// `"last frame"` texture warm on Apple Silicon TBDR / low-fill-rate UMA before releasing it.
pub const APPLE_TBDR_BEHIND_RELEASE_FRAMES: u32 = 16;
const _: () = assert!(APPLE_TBDR_BEHIND_RELEASE_FRAMES >= 2);
const _: () = assert!(APPLE_TBDR_BEHIND_RELEASE_FRAMES <= BEHIND_RELEASE_FRAMES);

/// Consecutive whole/unarmed/failed frames `RetainedState::Behind` keeps the full-window
/// `"last frame"` texture warm before releasing it and returning to `RetainedState::Cold`
/// across all target sizes.
pub const BEHIND_RELEASE_FRAMES: u32 = 16;
const _: () = assert!(BEHIND_RELEASE_FRAMES >= 2);

/// Drawn frames without a `KeptDraw::Partial` draw before periodic active soft trim
/// (`Renderer::trim_unused`) releases `RetainedState::Current`/`Behind`.
pub const ACTIVE_TRIM_RELEASE_FRAMES: u32 = BEHIND_RELEASE_FRAMES;
const _: () = assert!(ACTIVE_TRIM_RELEASE_FRAMES >= 2);

/// Maximum monotonic age without a `KeptDraw::Partial` draw before active soft trim releases
/// `RetainedState::Current` (shortened from `4 s` -> `2 s` to align with idle rest).
pub const ACTIVE_TRIM_CURRENT_MAX_AGE: std::time::Duration = std::time::Duration::from_secs(2);
/// Maximum monotonic age in `RetainedState::Behind` before active soft trim releases it.
pub const ACTIVE_TRIM_BEHIND_MAX_AGE: std::time::Duration = std::time::Duration::from_secs(2);
/// Sustained window unfocus duration after which `retained_damage` is released and suppressed
/// until focus returns (`2 s`).
pub const UNFOCUSED_RETAINED_RELEASE_AFTER: std::time::Duration = std::time::Duration::from_secs(2);
/// Maximum interval between consecutive partial draws (`>= 4 Hz`) that extends an active
/// unfocused window's dedicated `cadence_keep_until` deadline for `retained_damage` without
/// altering `unfocused_since`, so slow 1–2 Hz carets and unrelated spare layers still reclaim
/// after [`UNFOCUSED_RETAINED_RELEASE_AFTER`] (`2 s`).
pub const UNFOCUSED_ACTIVE_PARTIAL_MAX_INTERVAL: std::time::Duration =
    std::time::Duration::from_millis(250);

const _: () = assert!(
    UNFOCUSED_ACTIVE_PARTIAL_MAX_INTERVAL.as_millis()
        < UNFOCUSED_RETAINED_RELEASE_AFTER.as_millis()
);

/// Returns `true` when an unfocused window has crossed `release_after` since `unfocused_since`
/// and is no longer covered by an active `cadence_keep_until` deadline.
#[inline]
pub(super) fn is_unfocused_retained_expired(
    unfocused_since: Option<rune_core::time::Instant>,
    cadence_keep_until: Option<rune_core::time::Instant>,
    now: rune_core::time::Instant,
    release_after: std::time::Duration,
) -> bool {
    unfocused_since.is_some_and(|since| now.saturating_duration_since(since) >= release_after)
        && !cadence_keep_until.is_some_and(|until| now < until)
}

/// Advances `cadence_keep_until` to `now + release_after` when an unexpired unfocused window
/// completes two consecutive partial draws within [`UNFOCUSED_ACTIVE_PARTIAL_MAX_INTERVAL`].
/// Never alters `unfocused_since` and never revives an already-expired state.
#[inline]
pub(super) fn refresh_unfocused_cadence_until(
    unfocused_since: Option<rune_core::time::Instant>,
    cadence_keep_until: Option<rune_core::time::Instant>,
    frames_since_partial: u32,
    last_partial_at: rune_core::time::Instant,
    now: rune_core::time::Instant,
    release_after: std::time::Duration,
) -> Option<rune_core::time::Instant> {
    unfocused_since?;
    if !is_unfocused_retained_expired(unfocused_since, cadence_keep_until, now, release_after)
        && frames_since_partial == 0
        && now.saturating_duration_since(last_partial_at) <= UNFOCUSED_ACTIVE_PARTIAL_MAX_INTERVAL
    {
        Some(now + release_after)
    } else {
        cadence_keep_until
    }
}
