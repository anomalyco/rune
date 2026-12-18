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
//! - **Discrete GPUs and modern Iris Xe / Arc** (`RetainedDamagePolicy::Standard`): keep the
//!   standard two-frame priming path and `16`-frame `Behind` release across all target sizes.

#![forbid(unsafe_code)]

use super::{
    APPLE_TBDR_GATE_MIN_BYTES, MOBILE_TBDR_RETAINED_MAX_BYTES, RetainedSpec, USE_TBDR_RETAINED_GATE,
};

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
    /// Standard desktop/discrete/modern-integrated policy: 2-frame priming and `16`-frame `Behind`
    /// release with no viewport-size small-area gate.
    Standard,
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
        } else {
            Self::Standard
        }
    }

    /// Lifts [`Self::AppleTbdr`]'s `8 MiB` surface-size cap to [`Self::Standard`] when a window
    /// explicitly opts into retaining partial-damage backing textures on large surfaces.
    ///
    /// Returns `self` unchanged when `opt_in` is `false` or for every other policy
    /// (`Standard`, `MobileTbdr`, `LowFillRateUma`). Adapter correctness guards (Windows 10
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
            Self::Standard => false,
            Self::AppleTbdr | Self::MobileTbdr => bytes > APPLE_TBDR_GATE_MIN_BYTES,
            Self::LowFillRateUma => bytes >= LOW_FILL_RATE_UMA_GATE_MIN_BYTES,
        }
    }

    /// Static diagnostic reason returned when an armed draw is rejected by this policy.
    #[inline]
    pub const fn reject_reason(self, exceeded_cap: bool) -> &'static str {
        match (self, exceeded_cap) {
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

/// Maximum interval between consecutive partial draws (`>= 4 Hz`) that refreshes an active
/// unfocused window's [`super::UNFOCUSED_RETAINED_RELEASE_AFTER`] timer, so slow 1–2 Hz carets
/// still release retained VRAM while continuous animations stay warm until 2 s of idle.
pub const UNFOCUSED_ACTIVE_PARTIAL_MAX_INTERVAL: std::time::Duration =
    std::time::Duration::from_millis(250);

const _: () = assert!(
    UNFOCUSED_ACTIVE_PARTIAL_MAX_INTERVAL.as_millis()
        < super::UNFOCUSED_RETAINED_RELEASE_AFTER.as_millis()
);

/// Refreshes an unexpired `unfocused_since` timestamp when two consecutive partial draws arrive
/// within [`UNFOCUSED_ACTIVE_PARTIAL_MAX_INTERVAL`].
#[inline]
pub(super) fn refresh_unfocused_on_partial(
    unfocused_since: Option<rune_core::time::Instant>,
    frames_since_partial: u32,
    last_partial_at: rune_core::time::Instant,
    now: rune_core::time::Instant,
    release_after: std::time::Duration,
) -> Option<rune_core::time::Instant> {
    let since = unfocused_since?;
    if frames_since_partial == 0
        && now.saturating_duration_since(since) < release_after
        && now.saturating_duration_since(last_partial_at) <= UNFOCUSED_ACTIVE_PARTIAL_MAX_INTERVAL
    {
        Some(now)
    } else {
        Some(since)
    }
}
