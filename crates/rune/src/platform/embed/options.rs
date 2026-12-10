//! Configuration options, error type, and composite alpha selection for [`super::LayerHost`].

use std::fmt;

/// Options configuring an embedded [`super::LayerHost`] surface.
///
/// Defaults to an opaque surface (`transparent == false`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LayerHostOptions {
    transparent: bool,
}

const _: fn() = || {
    fn assert_copy<T: Copy>() {}
    assert_copy::<LayerHostOptions>();
};

impl LayerHostOptions {
    /// Creates default options (an opaque embedded surface).
    pub const fn new() -> Self {
        Self { transparent: false }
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
    supported: &[wgpu::CompositeAlphaMode],
) -> Result<wgpu::CompositeAlphaMode, EmbedError> {
    if !transparent {
        return Ok(if supported.contains(&wgpu::CompositeAlphaMode::Opaque) {
            wgpu::CompositeAlphaMode::Opaque
        } else {
            wgpu::CompositeAlphaMode::Auto
        });
    }
    [
        wgpu::CompositeAlphaMode::PreMultiplied,
        wgpu::CompositeAlphaMode::PostMultiplied,
    ]
    .into_iter()
    .find(|mode| supported.contains(mode))
    .ok_or(EmbedError::TransparentUnsupported)
}

#[cfg(test)]
#[path = "options_tests.rs"]
mod tests;
