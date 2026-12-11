/// How an overlay derives its surface size from its layout content.
///
/// Pass to [`OverlaySpec::sizing`](crate::OverlaySpec::sizing) (default
/// [`ContentSizing::Fixed`]), optionally bounded by
/// [`OverlaySpec::min_size`](crate::OverlaySpec::min_size) and
/// [`OverlaySpec::max_size`](crate::OverlaySpec::max_size).
/// [`OverlaySpec::fit_content_height`](crate::OverlaySpec::fit_content_height) is
/// shorthand for `.sizing(ContentSizing::FitHeight)`.
///
/// ```no_run
/// use rune::{ContentSizing, OverlayOptions, OverlaySpec, col, text};
///
/// let _candidates = OverlaySpec::new("candidates", (0.0, 0.0), |items: &Vec<String>, _| {
///     col().gap(2.0).padding(8.0).children(items.iter().map(|s| text(s)))
/// })
/// .options(OverlayOptions::default())
/// .sizing(ContentSizing::Fit)
/// .max_size((420.0, 320.0));
/// ```
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ContentSizing {
    /// Explicit fixed dimensions from [`OverlaySpec::size`](crate::OverlaySpec::size) or
    /// [`OverlayHandle::resize`](crate::OverlayHandle::resize) (the default).
    #[default]
    Fixed,
    /// Fit both width and height to the root element's natural layout size, clamped to
    /// `min_size`, `max_size`, and the target display's sizing bounds (on Windows,
    /// [`Display::work_area`](crate::Display::work_area) for edge placements and full display
    /// bounds for [`OverlayPlacement::Rect`](crate::OverlayPlacement::Rect); full display bounds
    /// on other platforms).
    Fit,
    /// Keep width fixed and fit height to the root element's natural layout height, clamped to
    /// `min_size`, `max_size`, and the target display's sizing bounds (see [`Self::Fit`]).
    FitHeight,
    /// Fit width to the root element's natural layout width and keep height fixed, clamped to
    /// `min_size`, `max_size`, and the target display's sizing bounds (see [`Self::Fit`]).
    FitWidth,
}

impl ContentSizing {
    #[inline]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) const fn is_fixed(self) -> bool {
        matches!(self, Self::Fixed)
    }

    #[inline]
    pub(crate) const fn fits_width(self) -> bool {
        matches!(self, Self::Fit | Self::FitWidth)
    }

    #[inline]
    pub(crate) const fn fits_height(self) -> bool {
        matches!(self, Self::Fit | Self::FitHeight)
    }

    #[inline]
    pub(crate) const fn fits_any(self) -> bool {
        !matches!(self, Self::Fixed)
    }

    /// Strips any axis owned by the compositor (`stretched`) so content sizing fits only
    /// client-sized axes and never fights a compositor-stretched bar or dock axis.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    pub(crate) const fn without_compositor_axes(self, stretched: crate::overlay::wayland_layer::CompositorSizedAxes) -> Self {
        match (self.fits_width() && !stretched.width, self.fits_height() && !stretched.height) {
            (true, true) => Self::Fit,
            (false, true) => Self::FitHeight,
            (true, false) => Self::FitWidth,
            (false, false) => Self::Fixed,
        }
    }
}
