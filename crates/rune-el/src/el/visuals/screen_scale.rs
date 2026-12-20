//! Screen-unit scale modes (`ScaleMode`, `ScreenScale`) and inherited per-element overrides for
//! keeping strokes, borders, outlines, and text at 1x screen size under [`El::scale`] and
//! [`El::live_scale`].

use super::*;

/// How a scaled subtree draws its geometry under [`El::scale`] or [`El::live_scale`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ScaleMode {
    /// Default: positions, stroke widths, borders, and text all scale with the element.
    #[default]
    Layer,
    /// Positions scale; stroke widths, borders, dashed-border patterns, outlines, and text stay in
    /// screen units (constant at rest too, so settling produces no thickness or size jump).
    ScreenUnits,
}

/// Which primitives stay in screen units under [`El::scale`] or [`El::live_scale`] instead of
/// multiplying by the element's effective scale.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct ScreenScale {
    /// Keep vector shape stroke widths (`Shape::stroke` / `Shape::line`), element border widths,
    /// dashed-border dash/gap/phase, and outline widths/offsets in screen units (window scale `s`).
    /// Filled shapes and corner radii still scale.
    pub non_scaling_strokes: bool,
    /// Keep text elements—and each text element's own painted box, fill, border, insets,
    /// truncation, culling, and hit rect—at 1x screen size, anchored at its scaled
    /// [`El::origin`] (default centre `(0.5, 0.5)`).
    pub screen_text: bool,
}

impl ScreenScale {
    /// Scale everything with the element (matches [`ScaleMode::Layer`]).
    pub const NONE: Self = Self { non_scaling_strokes: false, screen_text: false };
    /// Keep strokes, borders, dashed-border patterns, and outlines in screen units; text scales.
    pub const STROKES: Self = Self { non_scaling_strokes: true, screen_text: false };
    /// Keep text elements at 1x around their scaled origin; strokes and borders scale.
    pub const TEXT: Self = Self { non_scaling_strokes: false, screen_text: true };
    /// Keep both strokes/borders and text in screen units (matches [`ScaleMode::ScreenUnits`]).
    pub const ALL: Self = Self { non_scaling_strokes: true, screen_text: true };

    /// Returns `true` when either `non_scaling_strokes` or `screen_text` is enabled.
    #[inline]
    pub const fn any(self) -> bool {
        self.non_scaling_strokes || self.screen_text
    }
}

/// Compact 1-byte per-element tri-state override for inherited [`ScreenScale`] flags
/// (`0 = inherit`, `1 = false`, `2 = true`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[doc(hidden)] pub struct ScreenUnitOverride(u8);

impl ScreenUnitOverride {
    #[doc(hidden)] pub const INHERIT: Self = Self(0);

    const MASK: u8 = 0b11;
    const OFF: u8 = 1;
    const ON: u8 = 2;
    const STROKES_SHIFT: u8 = 0;
    const TEXT_SHIFT: u8 = 2;

    #[inline]
    fn set_slot(&mut self, shift: u8, on: bool) {
        let bits = if on { Self::ON } else { Self::OFF };
        self.0 = (self.0 & !(Self::MASK << shift)) | (bits << shift);
    }

    #[inline]
    #[doc(hidden)] pub fn set_strokes(&mut self, on: bool) {
        self.set_slot(Self::STROKES_SHIFT, on);
    }

    #[inline]
    #[doc(hidden)] pub fn set_text(&mut self, on: bool) {
        self.set_slot(Self::TEXT_SHIFT, on);
    }

    #[inline]
    #[doc(hidden)] pub fn resolve(self, inherited: ScreenScale) -> ScreenScale {
        if self.0 == 0 {
            return inherited;
        }
        ScreenScale {
            non_scaling_strokes: match (self.0 >> Self::STROKES_SHIFT) & Self::MASK {
                Self::OFF => false,
                Self::ON => true,
                _ => inherited.non_scaling_strokes,
            },
            screen_text: match (self.0 >> Self::TEXT_SHIFT) & Self::MASK {
                Self::OFF => false,
                Self::ON => true,
                _ => inherited.screen_text,
            },
        }
    }
}

impl El {
    /// Choose whether this element and its descendants scale geometry together
    /// ([`ScaleMode::Layer`], the default) or keep strokes and text in screen units
    /// ([`ScaleMode::ScreenUnits`]).
    ///
    /// Inherited by descendants and keyed off the effective scale, so it applies to both
    /// [`El::live_scale`] and [`El::scale`] (including nested scales) and remains active at rest
    /// with no settle pop. An ancestor [`El::cache`] skips raster reuse across scale changes while
    /// still hitting the cache for constant-scale [`El::live_offset`] pans.
    ///
    /// Override individual descendants with [`El::non_scaling_strokes`] or [`El::screen_text`], or
    /// reset a subtree back to layer scaling with `.scale_mode(ScaleMode::Layer)`.
    pub fn scale_mode(self, mode: ScaleMode) -> Self {
        let flags = match mode {
            ScaleMode::Layer => ScreenScale::NONE,
            ScaleMode::ScreenUnits => ScreenScale::ALL,
        };
        self.non_scaling_strokes(flags.non_scaling_strokes).screen_text(flags.screen_text)
    }

    /// Bind uniform live scale like [`El::live_scale`] while setting screen-unit scaling rules for
    /// this element and its descendants.
    ///
    /// Equivalent to `.live_scale(value).non_scaling_strokes(mode.non_scaling_strokes).screen_text(mode.screen_text)`.
    /// Keyed off the effective scale so nested [`El::scale`] and [`El::live_scale`] transforms
    /// compose cleanly and the settled frame matches the last live frame with no size or thickness
    /// jump.
    ///
    /// ```
    /// use rune::{Live, ScreenScale, el, text};
    ///
    /// let zoom = Live::new(1.0);
    /// let camera = el()
    ///     .size(400.0, 300.0)
    ///     .live_scale_screen(&zoom, ScreenScale::ALL)
    ///     .child(text("Label"));
    /// # drop(camera);
    /// ```
    pub fn live_scale_screen(
        self,
        value: impl Into<crate::live::Binding<f32>>,
        mode: ScreenScale,
    ) -> Self {
        rune_core::render_used::mark_layer_isolation(); self.live_scale(value)
            .non_scaling_strokes(mode.non_scaling_strokes)
            .screen_text(mode.screen_text)
    }

    /// Set whether vector shape stroke widths (`Shape::stroke` / `Shape::line`), element border
    /// widths, dashed-border dash/gap/phase, and outlines in this subtree stay in screen units
    /// (window scale `s`) instead of multiplying by the effective scale (`El::scale` /
    /// `El::live_scale`).
    ///
    /// Positions, filled shapes, and corner radii still scale. Inherited by descendants until
    /// overridden. Applies at rest as well as during live gestures.
    pub fn non_scaling_strokes(mut self, on: bool) -> Self {
        self.vis.cold_mut().screen_units.set_strokes(on);
        self
    }

    /// Set whether text elements in this subtree stay at 1x screen size under [`El::scale`] and
    /// [`El::live_scale`] instead of scaling and rasterizing into quarter-octave live buckets.
    ///
    /// When `true`, each text element keeps its own painted box at 1x around its scaled
    /// [`El::origin`] (default centre `(0.5, 0.5)`; use `.origin(0.0, 0.0)` for top-left), so its
    /// own fill, border, insets, truncation, viewport culling, hit-testing, and ancestor
    /// [`El::cache`] bounds all match the drawn glyphs. A background drawn by a *parent* element
    /// still scales; place the background on the text element itself for fixed-size label chips.
    ///
    /// Inherited by descendants until overridden. Applies at rest as well as during live gestures.
    pub fn screen_text(mut self, on: bool) -> Self {
        self.vis.cold_mut().screen_units.set_text(on);
        self
    }

    /// Keep this element and its entire subtree in screen units under ancestor [`El::scale`] or
    /// [`El::live_scale`], cancelling inherited ancestor user scale while preserving this
    /// element's own scale (`scale`, `hover_scale`, `press_scale`, `live_scale`).
    ///
    /// Placement still follows the ancestor scale around [`El::origin`] (default centre
    /// `(0.5, 0.5)`; use `.origin(0.0, 0.0)` for top-left), and children inherit this element's
    /// own scale so layout, fills, borders, shadows, strokes, text, culling, and hit-testing all
    /// stay in screen units. Not inherited by descendants and not part of [`ScreenScale`].
    pub fn screen_box(mut self, on: bool) -> Self {
        if on {
            self.vis.cold_mut().screen_box = true;
        } else if let Some(extra) = self.vis.cold.rare_extra_get_mut_if(|ex| ex.screen_box) {
            extra.screen_box = false;
        }
        self
    }
}
