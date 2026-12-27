//! App-level numeric overrides layered on top of a [`FontSmoothing`](super::FontSmoothing) mode.

/// Optional numeric overrides layered on top of a [`FontSmoothing`](super::FontSmoothing) mode's
/// built-in dilation weight, coverage gamma, and DirectWrite contrast.
///
/// Every field defaults to `None`, leaving the active mode's built-in constants unchanged. Set
/// app-wide with `App::text_tuning` or at run time with `Tx::set_text_tuning`.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TextTuning {
    /// Multiplier applied to CoreText's outline dilation radius for dilating modes
    /// ([`FontSmoothing::Windfoil`](super::FontSmoothing::Windfoil) defaults to `0.93`,
    /// [`FontSmoothing::On`](super::FontSmoothing::On) defaults to `1.0`).
    /// Clamped to `0.0..=4.0`; non-finite values are ignored.
    pub dilation_weight: Option<f32>,
    /// Coverage exponent pair `[black, white]` interpolated by text luminance for modes that apply
    /// shader text gamma (Chromium-weight outline modes and non-Apple
    /// [`FontSmoothing::Off`](super::FontSmoothing::Off)). Higher exponents draw lighter text;
    /// lower exponents draw heavier text. Each exponent is clamped to `0.05..=4.0`; non-finite
    /// pairs are ignored.
    pub gamma: Option<[f32; 2]>,
    /// Skia mask contrast (`SK_GAMMA_CONTRAST`) baked into
    /// [`FontSmoothing::DirectWrite`](super::FontSmoothing::DirectWrite) and
    /// [`FontSmoothing::ClearType`](super::FontSmoothing::ClearType) masks on Windows (defaults to
    /// `1.0`). Clamped to `0.0..=4.0`; non-finite values are ignored.
    pub contrast: Option<f32>,
}

impl TextTuning {
    /// No overrides: every [`FontSmoothing`](super::FontSmoothing) mode uses its built-in values.
    pub const DEFAULT: Self = Self {
        dilation_weight: None,
        gamma: None,
        contrast: None,
    };

    /// Creates an empty [`TextTuning`] with no overrides set.
    #[inline]
    pub const fn new() -> Self {
        Self::DEFAULT
    }

    /// Overrides the outline dilation weight for dilating modes (`Windfoil`, `On`).
    #[inline]
    pub fn dilation_weight(mut self, weight: f32) -> Self {
        self.dilation_weight = sanitize_range(weight, 0.0, 4.0);
        self
    }

    /// Overrides the `[black, white]` coverage gamma exponent pair for modes that apply shader
    /// text gamma.
    #[inline]
    pub fn gamma(mut self, black: f32, white: f32) -> Self {
        self.gamma = match (sanitize_range(black, 0.05, 4.0), sanitize_range(white, 0.05, 4.0)) {
            (Some(b), Some(w)) => Some([b, w]),
            _ => None,
        };
        self
    }

    /// Overrides Skia's mask contrast for `DirectWrite` and `ClearType` masks on Windows.
    #[inline]
    pub fn contrast(mut self, contrast: f32) -> Self {
        self.contrast = sanitize_range(contrast, 0.0, 4.0);
        self
    }

    /// Returns `true` when no override is active after sanitization.
    #[inline]
    pub fn is_default(self) -> bool {
        let s = self.sanitized();
        s.dilation_weight.is_none() && s.gamma.is_none() && s.contrast.is_none()
    }

    /// Clamps finite fields to their supported ranges, normalizes `-0.0` to `+0.0`, and clears
    /// non-finite values.
    #[doc(hidden)]
    #[inline]
    pub fn sanitized(self) -> Self {
        Self {
            dilation_weight: self.dilation_weight.and_then(|v| sanitize_range(v, 0.0, 4.0)),
            gamma: self.gamma.and_then(|[b, w]| {
                Some([sanitize_range(b, 0.05, 4.0)?, sanitize_range(w, 0.05, 4.0)?])
            }),
            contrast: self.contrast.and_then(|v| sanitize_range(v, 0.0, 4.0)),
        }
    }

    /// Collision-free bit-level key for hashing and equality comparisons (`u32::MAX` is a NaN
    /// payload and marks `None`, so it never collides with a sanitized finite `f32`).
    #[doc(hidden)]
    #[inline]
    pub fn key_bits(self) -> [u32; 4] {
        let s = self.sanitized();
        let opt = |v: Option<f32>| v.map_or(u32::MAX, f32::to_bits);
        [
            opt(s.dilation_weight),
            opt(s.gamma.map(|g| g[0])),
            opt(s.gamma.map(|g| g[1])),
            opt(s.contrast),
        ]
    }

    /// Compact 16-bit key tag for DirectWrite mask contrast packed into the upper bits of
    /// `GlyphKey::dilation`. Returns `0` for `None` or the built-in `1.0` so default glyph keys
    /// stay identical to untuned masks.
    #[doc(hidden)]
    #[inline]
    pub fn contrast_key(self) -> u16 {
        let Some(c) = self.contrast.and_then(|v| sanitize_range(v, 0.0, 4.0)) else {
            return 0;
        };
        if c == 1.0 {
            return 0;
        }
        (c * 1024.0).round() as u16 + 1
    }
}

#[inline]
fn sanitize_range(value: f32, min: f32, max: f32) -> Option<f32> {
    value.is_finite().then(|| value.clamp(min, max) + 0.0)
}
