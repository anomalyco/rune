//! Per-subtree font-smoothing override (`El::font_smoothing`).

use crate::El;
use crate::text::FontSmoothing;

impl El {
    /// Overrides how glyphs are rasterised and placed for this element and its descendants
    /// (text, text inputs, and inline text inside controls), until a descendant sets another
    /// [`FontSmoothing`] mode.
    ///
    /// Unset elements inherit the nearest ancestor's override, or the window's mode
    /// (`App::font_smoothing` / `Tx::set_font_smoothing`). Subpixel LCD modes
    /// ([`FontSmoothing::WindfoilRgb`], [`FontSmoothing::ClearType`]) draw as their grayscale
    /// twin inside offscreen layers or when the window itself is not drawing an LCD frame.
    pub fn font_smoothing(mut self, mode: FontSmoothing) -> Self {
        self.vis.cold_mut().font_smoothing = Some(mode);
        self
    }

    /// The explicit [`FontSmoothing`] override set by [`El::font_smoothing`], or `None` when
    /// inherited from an ancestor or the window.
    #[inline]
    pub fn font_smoothing_value(&self) -> Option<FontSmoothing> {
        self.vis.cold.get().and_then(|c| c.font_smoothing)
    }
}
