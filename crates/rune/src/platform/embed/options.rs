//! Configuration options, error type, and composite alpha selection for [`super::LayerHost`].

use std::fmt;

/// Options configuring an embedded [`super::LayerHost`] surface.
///
/// Defaults to an opaque surface (`transparent == false`) with the platform's default swap-chain
/// frame latency (`frame_latency == None`, i.e. 3 drawables / swapchain buffers).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LayerHostOptions {
    transparent: bool,
    frame_latency: Option<u32>,
}

const _: fn() = || {
    fn assert_copy<T: Copy>() {}
    assert_copy::<LayerHostOptions>();
};

impl LayerHostOptions {
    /// Creates default options (an opaque embedded surface with the platform default frame latency).
    pub const fn new() -> Self {
        Self { transparent: false, frame_latency: None }
    }

    /// Requests a transparent swapchain surface (`false` by default).
    ///
    /// When `true`, [`super::LayerHost`] selects a supported transparent composite alpha mode
    /// (`PreMultiplied` preferred, then `PostMultiplied`), clears unpainted pixels to transparent
    /// black `[0.0, 0.0, 0.0, 0.0]`, uses non-LCD grayscale text blending, and preserves
    /// transparency across resize and surface reattachment. Creation returns
    /// [`EmbedError::TransparentUnsupported`] if the surface advertises no supported transparent
    /// alpha mode rather than silently rendering opaque.
    pub const fn transparent(mut self, transparent: bool) -> Self {
        self.transparent = transparent;
        self
    }

    /// Whether a transparent swapchain surface was requested.
    pub const fn is_transparent(&self) -> bool {
        self.transparent
    }

    /// Caps the embedded swap chain's frame latency on macOS, iOS, Windows, and desktop
    /// Unix/Linux (`1` = 2 drawables / swapchain buffers, `2` = 3; clamped to `1..=2`; default
    /// `None` keeps the platform default of `2` / 3 drawables). Ignored on Android.
    ///
    /// Passing `1` configures double-buffering (`CAMetalLayer.maximumDrawableCount = 2` on iOS and
    /// macOS, or `BufferCount = 2` on DX12) instead of `3` and persists across resize, scale or
    /// orientation changes, foreground resume, and surface reattachment. On Apple `CAMetalLayer`
    /// (iOS and macOS), under sustained drawable contention during continuous animation or
    /// scrolling, Core Animation holds the front drawable across display scanout past the next
    /// vsync boundary, which can halve presentation rate (for example, 60 Hz on a 120 Hz ProMotion
    /// display or 30 Hz on 60 Hz). Keep `.frame_latency(2)` (the default, 3 drawables) for smooth
    /// continuous animation or scrolling, and reserve `.frame_latency(1)` for static or
    /// rarely-animating views.
    pub const fn frame_latency(mut self, frames: u32) -> Self {
        let clamped = if frames <= 1 { 1 } else { 2 };
        self.frame_latency = Some(clamped);
        self
    }

    /// Explicit swap-chain frame latency requested via [`Self::frame_latency`], if any.
    pub const fn requested_frame_latency(&self) -> Option<u32> {
        self.frame_latency
    }
}

/// Failure constructing or configuring an embedded [`super::LayerHost`] surface.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EmbedError {
    /// The caller requested a transparent surface ([`LayerHostOptions::transparent`]), but the
    /// adapter and surface advertise no supported transparent composite alpha mode.
    TransparentUnsupported,
    /// GPU initialization, surface creation, or surface configuration failed.
    Surface(String),
}

impl fmt::Display for EmbedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TransparentUnsupported => {
                f.write_str("embedded surface does not support transparent alpha compositing")
            }
            Self::Surface(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for EmbedError {}

impl From<EmbedError> for String {
    fn from(error: EmbedError) -> Self {
        error.to_string()
    }
}

/// Selects the swapchain [`wgpu::CompositeAlphaMode`] for an embedded surface given the surface's
/// advertised `supported` alpha modes and whether `transparent` compositing was requested.
///
/// - When `transparent` is `false`, returns [`wgpu::CompositeAlphaMode::Opaque`] when advertised
///   (falling back to [`wgpu::CompositeAlphaMode::Auto`] if the surface omits `Opaque`).
/// - When `transparent` is `true`, prefers [`wgpu::CompositeAlphaMode::PreMultiplied`], then
///   [`wgpu::CompositeAlphaMode::PostMultiplied`], returning [`EmbedError::TransparentUnsupported`]
///   when neither is supported.
pub(super) fn select_embed_alpha_mode(
    transparent: bool,
    supported: &[rune_gpu::CompositeAlphaMode],
) -> Result<rune_gpu::CompositeAlphaMode, EmbedError> {
    if !transparent {
        return Ok(if supported.contains(&rune_gpu::CompositeAlphaMode::Opaque) {
            rune_gpu::CompositeAlphaMode::Opaque
        } else {
            rune_gpu::CompositeAlphaMode::Auto
        });
    }
    [
        rune_gpu::CompositeAlphaMode::PreMultiplied,
        rune_gpu::CompositeAlphaMode::PostMultiplied,
    ]
    .into_iter()
    .find(|mode| supported.contains(mode))
    .ok_or(EmbedError::TransparentUnsupported)
}

#[cfg(test)]
#[path = "options_tests.rs"]
mod tests;
