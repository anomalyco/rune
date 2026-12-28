//! Backend-kind classification (`RendererKind`) for the active presentation path, selectable via
//! `OverlaySpec::renderer` and queried inside views via `Cx::renderer_kind`, and window-scoped
//! settled rendering tier (`RenderTier`), queried via `Cx::render_tier`.

pub use rune_core::renderer_kind::{BackdropBlurBatching, BlurPolicy, RenderTier, RendererKind};

/// Returns `true` when `info` represents a mobile tile-based GPU eligible for
/// [`BackdropBlurBatching::Auto`] on the current build target.
///
/// Matches Android and iOS hardware GPUs (like `SparePolicy::MOBILE_TBDR`) plus Vulkan/GLES mobile
/// GPUs on other targets (like `RetainedDamagePolicy::MobileTbdr`), while keeping desktop Apple
/// Silicon, Windows DX12 Snapdragon laptops, discrete GPUs, and software/CPU adapters on exact
/// reach splitting.
#[inline]
#[must_use]
pub fn is_mobile_tbdr_adapter(info: &rune_gpu::AdapterInfo) -> bool {
    is_mobile_tbdr_adapter_for_target(info, cfg!(any(target_os = "android", target_os = "ios")))
}

/// Pure selector for [`is_mobile_tbdr_adapter`] parameterized by `is_mobile_os` so unit tests on
/// every host OS can verify mobile and desktop adapter classification.
#[inline]
#[must_use]
pub fn is_mobile_tbdr_adapter_for_target(
    info: &rune_gpu::AdapterInfo,
    is_mobile_os: bool,
) -> bool {
    if is_mobile_os {
        return match info.device_type {
            rune_gpu::DeviceType::IntegratedGpu | rune_gpu::DeviceType::DiscreteGpu => true,
            rune_gpu::DeviceType::Other => rune_gpu::present_policy::is_mobile_gpu(info),
            _ => false,
        };
    }
    matches!(info.backend, rune_gpu::Backend::Vulkan | rune_gpu::Backend::Gl)
        && info.device_type != rune_gpu::DeviceType::Cpu
        && rune_gpu::present_policy::is_mobile_gpu(info)
}

impl crate::Renderer {
    #[doc(hidden)]
    #[inline]
    pub fn set_backdrop_blur_batching(&mut self, policy: BackdropBlurBatching) {
        self.layers.backdrop_blur_batching = policy;
    }

    #[doc(hidden)]
    #[inline]
    pub fn backdrop_blur_batching(&self) -> BackdropBlurBatching {
        self.layers.backdrop_blur_batching
    }

    #[doc(hidden)]
    #[inline]
    pub fn set_mobile_tbdr(&mut self, mobile_tbdr: bool) {
        self.layers.mobile_tbdr = mobile_tbdr;
    }

    #[doc(hidden)]
    #[inline]
    pub fn backdrop_blur_uses_element_bounds(&self) -> bool {
        self.layers
            .backdrop_blur_batching
            .uses_element_bounds(self.layers.mobile_tbdr)
    }
}
