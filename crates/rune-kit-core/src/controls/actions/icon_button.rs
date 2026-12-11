use rune::{Color, El, Icon, IntoPressHandler, icon, row};

use crate::overlays::combobox::builder_setters;
use crate::{ControlSize, Kit, State};

#[allow(deprecated)]
use super::ButtonSize;
use super::{ActionCommon, ButtonSkin, ButtonVariant, Size};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum IconButtonVariant {
    #[default]
    Neutral,
    /// Danger-tinted surface (`c.danger.bg`) with a 1 point inset ring (`c.danger.border`) and
    /// `c.danger.fg` glyph; hover, press and disabled opacity match [`Self::Ghost`].
    Danger,
    /// Ghost at rest (transparent surface, `c.icon_muted` glyph, no border), switching to
    /// `c.danger.bg` fill and (for [`IconButton::new`] icon glyphs and [`IconButton::from_el_with`]
    /// custom elements) `c.danger.fg` on hover and press (`over(c.pressed, c.danger.bg)` while
    /// pressed). Fixed [`IconButton::from_el`] elements keep their own colours while getting the
    /// danger hover and press surface fills. Active (`expanded(true)` / `pressed(true)`) and
    /// disabled states match [`Self::Ghost`].
    GhostDanger,
    Contrast,
    Submit,
    Ghost,
    /// Transparent at rest with a `c.icon_muted` glyph; brightens to `c.icon_base` on hover
    /// (when the theme defines a non-transparent `c.hover` overlay), press, and active
    /// (`expanded(true)` / `pressed(true)`) states. Fixed [`IconButton::from_el`] elements keep
    /// their own colours.
    GhostMuted,
}

/// What an [`IconButton`] draws at its centre: a static vector [`Icon`], a fixed
/// caller-supplied [`El`], or a closure producing an [`El`] from the resolved icon ink colour.
enum IconGlyph {
    Icon(&'static Icon),
    El(El),
    ElWith(Box<dyn FnMut(Color) -> El>),
}

/// A square icon-only button: `IconButton::new(&icons::PLUS).build(&kit)` or
/// `IconButton::from_el(swatch).label("Pick colour").build(&kit)`.
///
/// Per-[`ControlSize`] dimensions, corner radii and glyph sizes default to
/// [`IconButtonMetrics::kit`](crate::IconButtonMetrics::kit) and can be themed via
/// [`Kit::metrics`](crate::Kit::metrics).
pub struct IconButton {
    glyph: IconGlyph,
    variant: IconButtonVariant,
    label: Option<String>,
    common: ActionCommon,
}

impl IconButton {
    fn with_glyph(glyph: IconGlyph) -> IconButton {
        IconButton { glyph, variant: IconButtonVariant::Neutral, label: None, common: ActionCommon::default() }
    }
    pub fn new(i: &'static Icon) -> IconButton { Self::with_glyph(IconGlyph::Icon(i)) }
    /// Square button carrying a custom glyph element (e.g. a rasterized icon via
    /// [`El::pixels`], a brand logo, or a colour swatch) with standard `IconButton` sizing,
    /// elevation, hover/press surface washes, focus ring, and disabled opacity. The element keeps
    /// its own colours (use [`Self::from_el_with`] to tint a custom element with the variant's
    /// resolved icon ink, including [`IconButtonVariant::GhostDanger`]'s hover and press tint) and
    /// is hidden from assistive technology; name the button with [`Self::label`] or [`Self::help`].
    pub fn from_el(e: El) -> IconButton { Self::with_glyph(IconGlyph::El(e)) }
    /// Square button whose custom glyph element is built from the variant's resolved icon ink
    /// colour (e.g. an [`El::pixels`] alpha mask with [`El::pixels_tint`], a colour-keyed cached
    /// SVG raster, or a custom vector shape).
    ///
    /// For live (`State::Rest`, inactive) [`IconButtonVariant::GhostDanger`] when the rest ink
    /// (`c.icon_muted`) differs from `c.danger.fg`, `f` is invoked twice — first with the rest ink
    /// and then with `c.danger.fg` — and both layers are centred and cross-faded inside the
    /// button's own pointer hover group so hovering an enclosing `.hover_group()` row or moving
    /// keyboard focus onto the button does not tint it prematurely. For every other variant,
    /// forced state (`Hover`, `Pressed`, `Focus`, `Disabled`), active (`expanded(true)` /
    /// `pressed(true)`) toggle, or theme where both inks match, `f` is invoked once with that
    /// state's resolved ink. The returned element(s) are hidden from assistive technology; name
    /// the button with [`Self::label`] or [`Self::help`].
    ///
    /// ```
    /// # use rune::{Pixels, el};
    /// # use rune_kit_core::{IconButton, IconButtonVariant, Kit};
    /// # let k = Kit::neutral(true);
    /// let mask = Pixels::from_rgba(2, 2, vec![255; 16]);
    /// let _button = IconButton::from_el_with(move |ink| {
    ///     el().size(16.0, 16.0).pixels(&mask).pixels_tint(ink)
    /// })
    /// .variant(IconButtonVariant::GhostDanger)
    /// .label("Delete")
    /// .build(&k);
    /// ```
    pub fn from_el_with(f: impl FnMut(Color) -> El + 'static) -> IconButton {
        Self::with_glyph(IconGlyph::ElWith(Box::new(f)))
    }
    action_button_setters!(
        size_doc: "A square as tall as a push button of this size: Regular (24 points) unless set.",
        legacy_note: "use `control_size`: Small → Small, Normal → Regular, Large → Large"
    );
    builder_setters! {
        [set] variant(v: IconButtonVariant) => variant;
        /// The accessible name (the web's `aria-label`): what the button does, as "Close" or
        /// "Add file". An icon says nothing to a screen reader, so give every icon button one,
        /// here or through [`Self::help`].
        [some_into] label(l: impl Into<String>) => label;
    }

    pub fn build(self, k: &Kit) -> El {
        #[allow(deprecated)]
        let size = match self.common.size {
            Size::Legacy(ButtonSize::Small) => ControlSize::Small,
            Size::Legacy(ButtonSize::Normal) => ControlSize::Regular,
            Size::Legacy(ButtonSize::Large) => ControlSize::Large,
            Size::Control(c) => c,
        };
        let m = k.icon_button_metrics(size);
        let (side, radius, glyph) = (m.size, m.radius, m.icon);
        let mut s = match self.variant {
            IconButtonVariant::Neutral => ButtonSkin::for_variant(k, ButtonVariant::Neutral),
            IconButtonVariant::Danger => ButtonSkin {
                fill: k.c.danger.bg, ring: Some((1.0, k.c.danger.border)),
                ink: k.c.danger.fg, icon: k.c.danger.fg, ..ButtonSkin::for_variant(k, ButtonVariant::Ghost)
            },
            IconButtonVariant::GhostDanger => ButtonSkin {
                hover: k.c.danger.bg, pressed: crate::over(k.c.pressed, k.c.danger.bg),
                icon: k.c.icon_muted, ..ButtonSkin::for_variant(k, ButtonVariant::Ghost)
            },
            IconButtonVariant::Contrast | IconButtonVariant::Submit => ButtonSkin {
                icon: k.c.submit_icon, ..ButtonSkin::for_variant(k, ButtonVariant::Submit)
            },
            IconButtonVariant::Ghost => ButtonSkin::for_variant(k, ButtonVariant::Ghost),
            IconButtonVariant::GhostMuted => ButtonSkin {
                icon: k.c.icon_muted, ..ButtonSkin::for_variant(k, ButtonVariant::Ghost)
            },
        };
        let has_hover_fill = s.hover.a > 0.0;
        let state = self.common.state;
        if self.variant == IconButtonVariant::GhostMuted
            && (state == State::Pressed || (state == State::Hover && has_hover_fill))
        {
            s.icon = k.c.icon_base;
        }
        if matches!(state, State::Hover | State::Pressed) && self.variant == IconButtonVariant::GhostDanger {
            s.icon = k.c.danger.fg;
        }
        let active = self.common.is_active();
        if active && matches!(self.variant, IconButtonVariant::Ghost | IconButtonVariant::GhostMuted | IconButtonVariant::GhostDanger) {
            s.fill = s.pressed;
            match self.variant {
                IconButtonVariant::GhostMuted => s.icon = k.c.icon_base,
                IconButtonVariant::GhostDanger => {
                    s.hover = k.c.hover;
                    s.pressed = k.c.pressed;
                    s.icon = k.c.danger.fg;
                }
                _ => {}
            }
        }
        let (ink, disabled_alpha) = (s.icon, s.disabled_opacity);
        let enabled = state != State::Disabled;
        let live_inactive = state == State::Rest && !self.common.aria_disabled && !active;
        let danger_live = self.variant == IconButtonVariant::GhostDanger && live_inactive;
        let muted_live = self.variant == IconButtonVariant::GhostMuted && live_inactive && has_hover_fill;
        let icon_hover_ink = match self.glyph {
            IconGlyph::Icon(_) if danger_live => Some(k.c.danger.fg),
            IconGlyph::Icon(_) if muted_live && ink != k.c.icon_base => Some(k.c.icon_base),
            _ => None,
        };
        let danger_custom_live = danger_live && ink != k.c.danger.fg && matches!(self.glyph, IconGlyph::ElWith(_));
        let paint_interactive = !self.common.aria_disabled || state == State::Focus;
        let mut e = s.paint(k, row().size(side, side).center().radius(radius), state, paint_interactive);
        if let Some(hi) = icon_hover_ink {
            e = e.hover_group_pointer().press_color(hi);
        } else if danger_custom_live {
            e = e.hover_group_pointer();
        }
        e = match self.glyph {
            IconGlyph::Icon(i) => {
                let mut ic = icon(i, glyph).key("icon").color(ink).a11y_hidden();
                if let Some(hi) = icon_hover_ink {
                    ic = ic.group_color(hi);
                }
                e.child(ic)
            }
            IconGlyph::El(el) => e.child(el.a11y_hidden()),
            IconGlyph::ElWith(mut f) if danger_custom_live => {
                let pin_layer = |key, from, to, child| {
                    row().key(key).pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)).center().group_opacity(from, to).a11y_hidden().child(child)
                };
                e.child(pin_layer("glyph-rest", 1.0, 0.0, f(ink)))
                    .child(pin_layer("glyph-hover", 0.0, 1.0, f(k.c.danger.fg)))
            }
            IconGlyph::ElWith(mut f) => e.child(f(ink).a11y_hidden()),
        };
        self.common.finish(k, e, self.label, enabled, disabled_alpha)
    }
}
