//! Focus-reveal scrolling configuration: [`FocusReveal`] and [`El::focus_reveal`].

use crate::El;

/// Scrolling configuration for focus reveals (`directional_focus`, `focus_group`, `Tab`, and
/// [`Tx::focus_and_reveal`](crate::Tx::focus_and_reveal) /
/// [`Tx::focus_when_shown_and_reveal`](crate::Tx::focus_when_shown_and_reveal)).
///
/// Fields are private so options can be added without breaking callers.
/// `FocusReveal::default()` (and [`FocusReveal::new`]) matches Rune's default behavior: no glide
/// (`None`, an instant jump).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FocusReveal {
    glide: Option<rune_motion::Curve>,
}

impl Default for FocusReveal {
    fn default() -> Self {
        Self::new()
    }
}

impl FocusReveal {
    /// Default focus-reveal settings: instant jump (`glide = None`).
    #[inline]
    #[must_use]
    pub const fn new() -> Self {
        Self { glide: None }
    }

    /// Focus-reveal settings that glide on [`crate::tok::motion::GLIDE`].
    ///
    /// Shorthand for `FocusReveal::new().glide(Some(Curve::Spring(tok::motion::GLIDE)))`.
    #[inline]
    #[must_use]
    pub const fn smooth() -> Self {
        Self {
            glide: Some(rune_motion::Curve::Spring(crate::tok::motion::GLIDE)),
        }
    }

    /// Sets the optional glide curve used when scrolling a newly focused element into view.
    ///
    /// `None` (the default) or [`Curve::Instant`](rune_motion::Curve::Instant) jumps immediately.
    /// Applies to both axes and to enclosing ancestor scroll viewports. When a repeat retargets an
    /// in-flight glide on the same axis, the current offset and velocity are preserved and a
    /// spring curve's duration scales smoothly toward half by how much of the glide is still under
    /// way, so held keys stay responsive and repeated taps keep an even pace. A target already
    /// visible at the active glide's destination leaves it running. Reduced motion,
    /// [`Tx::instant`](crate::Tx::instant), and settled frames always jump.
    #[inline]
    #[must_use]
    pub const fn glide(mut self, curve: Option<rune_motion::Curve>) -> Self {
        self.glide = curve;
        self
    }

    /// Configured glide curve, if any.
    #[inline]
    #[doc(hidden)]
    pub const fn glide_curve(self) -> Option<rune_motion::Curve> {
        self.glide
    }
}

impl El {
    /// Overrides the app's default [`FocusReveal`] settings (such as gliding focus reveals) for
    /// this scroll viewport.
    #[inline]
    pub fn focus_reveal(mut self, spec: FocusReveal) -> Self {
        self.set_focus_reveal_inner(spec);
        self
    }

    #[inline(never)]
    fn set_focus_reveal_inner(&mut self, spec: FocusReveal) {
        self.cold_mut().focus_reveal = Some(spec);
    }
}
