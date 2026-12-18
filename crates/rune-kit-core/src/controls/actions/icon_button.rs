use rune::{Color, El, Icon, IntoPressHandler, icon, row};

use crate::overlays::combobox::builder_setters;
use crate::{ControlSize, Kit, State};

#[allow(deprecated)]
use super::ButtonSize;
use super::{ActionCommon, BorrowedButtonSkin, ButtonSkin, ButtonVariant, Size, SkinOverride};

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
    /// Transparent surface with a 1 point inset ring (`c.border_muted`) and `c.text_base` glyph,
    /// matching [`ButtonVariant::Outline`]; hover, press, active toggle, and disabled opacity
    /// match [`Self::Ghost`].
    Outline,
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

/// An icon-only button: `IconButton::new(&icons::PLUS).build(&kit)` or
/// `IconButton::from_el(swatch).label("Pick colour").build(&kit)`.
///
/// Per-[`ControlSize`] square dimensions, corner radii, and glyph sizes default to
/// [`IconButtonMetrics::kit`](crate::IconButtonMetrics::kit) and can be themed via
/// [`Kit::metrics`](crate::Kit::metrics) (alongside toggle-active surface and ink tokens in
/// [`IconButtonLook`](crate::IconButtonLook)). Use [`Self::size_px`], [`Self::side`],
/// [`Self::width`], or [`Self::height`] for explicit rectangular or custom-size boxes outside the
/// `ControlSize` tiers.
pub struct IconButton {
    glyph: IconGlyph,
    variant: IconButtonVariant,
    label: Option<String>,
    width: Option<f32>,
    height: Option<f32>,
    mirror_in_rtl: bool,
    common: ActionCommon,
}

impl IconButton {
    fn with_glyph(glyph: IconGlyph) -> IconButton {
        IconButton {
            glyph,
            variant: IconButtonVariant::Neutral,
            label: None,
            width: None,
            height: None,
            mirror_in_rtl: false,
            common: ActionCommon::default(),
        }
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
    /// Invokes `f` once with the state's resolved ink, except on live (`State::Rest`, inactive)
    /// buttons that perform a hover ink swap — [`IconButtonVariant::GhostDanger`] (when the rest
    /// ink differs from `c.danger.fg`) or a skin with an explicit
    /// [`ButtonSkin::icon_hover`](crate::ButtonSkin::icon_hover) differing from the rest ink —
    /// where `f` is invoked twice (first with the rest ink, then with the hover ink) and both
    /// layers are centred and cross-faded inside the button's own pointer hover group so hovering
    /// an enclosing `.hover_group()` row or moving keyboard focus onto the button does not tint it
    /// prematurely. During a live pointer press, `from_el_with` keeps that hover layer
    /// (`icon_hover`, falling back to the rest `icon`) without invoking `f` a third time;
    /// [`ButtonSkin::icon_pressed`](crate::ButtonSkin::icon_pressed) applies to `from_el_with` on
    /// forced `State::Pressed` (live press ink applies to built-in `Icon` glyphs). The returned
    /// element(s) are hidden from assistive technology; name the button with [`Self::label`] or
    /// [`Self::help`].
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
        /// Flip the button's glyph horizontally when laid out in [`rune::Direction::Rtl`] via
        /// [`El::mirror_in_rtl`](rune::El::mirror_in_rtl) (default `false`), for directional
        /// icons such as back/forward navigation, sidebar toggles, or indent/outdent controls.
        [set] mirror_in_rtl(on: bool) => mirror_in_rtl;
    }
    /// Overrides the button's width in points while keeping the [`ControlSize`] tier's corner
    /// radius, glyph size, and (unless [`Self::height`] is also set) height. Negative or
    /// non-finite values clamp to `0.0`.
    pub fn width(mut self, width: f32) -> Self {
        self.width = Some(width);
        self
    }
    /// Overrides the button's height in points while keeping the [`ControlSize`] tier's corner
    /// radius, glyph size, and (unless [`Self::width`] is also set) width. Negative or
    /// non-finite values clamp to `0.0`.
    pub fn height(mut self, height: f32) -> Self {
        self.height = Some(height);
        self
    }
    /// Overrides the button's width and height in points (for rectangular buttons such as narrow
    /// panel edge toggles or one-off pixel sizes outside [`ControlSize`] tiers), keeping the
    /// tier's corner radius and glyph size. Negative or non-finite values clamp to `0.0`.
    pub fn size_px(mut self, width: f32, height: f32) -> Self {
        self.width = Some(width);
        self.height = Some(height);
        self
    }
    /// Shorthand for a square button of `px × px` points (`self.size_px(px, px)`), keeping the
    /// [`ControlSize`] tier's corner radius and glyph size. Negative or non-finite values clamp
    /// to `0.0`.
    pub fn side(self, px: f32) -> Self {
        self.size_px(px, px)
    }

    pub fn build(mut self, k: &Kit) -> El {
        #[allow(deprecated)]
        let size = match self.common.size {
            Size::Legacy(ButtonSize::Small) => ControlSize::Small,
            Size::Legacy(ButtonSize::Normal) => ControlSize::Regular,
            Size::Legacy(ButtonSize::Large) => ControlSize::Large,
            Size::Control(c) => c,
        };
        let m = k.icon_button_metrics(size);
        let width = self.width.map(crate::tokens::metrics::non_neg).unwrap_or(m.size);
        let height = self.height.map(crate::tokens::metrics::non_neg).unwrap_or(m.size);
        let (radius, glyph) = (m.radius, m.icon);
        let state = self.common.state;
        let active = self.common.is_active();
        let toggle_active = active
            && matches!(
                self.variant,
                IconButtonVariant::Ghost
                    | IconButtonVariant::GhostMuted
                    | IconButtonVariant::GhostDanger
                    | IconButtonVariant::Outline
            );
        let resolve_default = || {
            let mut s = match self.variant {
                IconButtonVariant::Neutral => BorrowedButtonSkin::for_variant(k, ButtonVariant::Neutral),
                IconButtonVariant::Danger => BorrowedButtonSkin {
                    fill: k.c.danger.bg, ring: Some((1.0, k.c.danger.border)),
                    ink: k.c.danger.fg, icon: k.c.danger.fg, ..BorrowedButtonSkin::for_variant(k, ButtonVariant::Ghost)
                },
                IconButtonVariant::GhostDanger => BorrowedButtonSkin {
                    hover: k.c.danger.bg, pressed: crate::over(k.c.pressed, k.c.danger.bg),
                    icon: k.c.icon_muted, ..BorrowedButtonSkin::for_variant(k, ButtonVariant::Ghost)
                },
                IconButtonVariant::Outline => BorrowedButtonSkin::for_variant(k, ButtonVariant::Outline),
                IconButtonVariant::Contrast | IconButtonVariant::Submit => BorrowedButtonSkin {
                    icon: k.c.submit_icon, ..BorrowedButtonSkin::for_variant(k, ButtonVariant::Submit)
                },
                IconButtonVariant::Ghost => BorrowedButtonSkin::for_variant(k, ButtonVariant::Ghost),
                IconButtonVariant::GhostMuted => BorrowedButtonSkin {
                    icon: k.c.icon_muted, ..BorrowedButtonSkin::for_variant(k, ButtonVariant::Ghost)
                },
            };
            if toggle_active {
                let look = k.icon_button_look();
                s.fill = look.active_fill.unwrap_or(s.pressed);
                match self.variant {
                    IconButtonVariant::GhostMuted => s.icon = k.c.icon_base,
                    IconButtonVariant::GhostDanger => {
                        s.hover = k.c.hover;
                        s.pressed = k.c.pressed;
                        s.icon = k.c.danger.fg;
                    }
                    _ => {}
                }
                if let Some(hover) = look.active_hover {
                    s.hover = hover;
                }
                if let Some(ink) = look.active_ink {
                    s.icon = ink;
                }
            }
            s
        };
        let paint_interactive = !self.common.aria_disabled || state == State::Focus;
        let base_el = row().size(width, height).center().radius(radius);
        let (
            mut e,
            mut ink,
            disabled_alpha,
            has_hover_fill,
            allow_variant_hover_ink,
            skin_icon_hover,
            skin_icon_pressed,
        ) = match self.common.skin.take() {
            None => {
                let s = resolve_default();
                let el = s.paint(k, base_el, state, paint_interactive);
                (el, s.icon, s.disabled_opacity, s.hover.a > 0.0, true, None, None)
            }
            Some(SkinOverride::Fixed(mut custom)) => {
                if toggle_active {
                    custom.fill = custom.pressed;
                }
                let el = custom.paint(k, base_el, state, paint_interactive);
                (el, custom.icon, custom.disabled_opacity, custom.hover.a > 0.0, false, custom.icon_hover, custom.icon_pressed)
            }
            Some(SkinOverride::With(f)) => {
                let base = resolve_default();
                let base_icon = base.icon;
                let s = f(base.into_owned());
                let keep_hover_ink = s.icon == base_icon && s.icon_hover.is_none();
                let el = s.paint(k, base_el, state, paint_interactive);
                (el, s.icon, s.disabled_opacity, s.hover.a > 0.0, keep_hover_ink, s.icon_hover, s.icon_pressed)
            }
        };
        let (variant_hover_ink, variant_pressed_ink) = if allow_variant_hover_ink && !toggle_active {
            match self.variant {
                IconButtonVariant::GhostDanger => (Some(k.c.danger.fg), Some(k.c.danger.fg)),
                IconButtonVariant::GhostMuted => (has_hover_fill.then_some(k.c.icon_base), Some(k.c.icon_base)),
                _ => (None, None),
            }
        } else {
            (None, None)
        };
        let hover_ink = skin_icon_hover.or(variant_hover_ink);
        let pressed_ink = skin_icon_pressed.or(skin_icon_hover).or(variant_pressed_ink);
        if !toggle_active {
            if state == State::Hover && let Some(c) = hover_ink {
                ink = c;
            } else if state == State::Pressed && let Some(c) = pressed_ink {
                ink = c;
            }
        }
        let enabled = state != State::Disabled;
        let live_inactive = state == State::Rest && !self.common.aria_disabled && !active;
        let danger_live = allow_variant_hover_ink && self.variant == IconButtonVariant::GhostDanger && live_inactive;
        let live_hover_color = live_inactive.then(|| hover_ink.filter(|&c| c != ink)).flatten();
        let live_press_color = if live_inactive && (live_hover_color.is_some() || skin_icon_pressed.is_some()) {
            skin_icon_pressed.or(skin_icon_hover).or(live_hover_color)
                .filter(|&c| c != ink || live_hover_color.is_some())
        } else {
            None
        };
        let is_icon = matches!(self.glyph, IconGlyph::Icon(_));
        let icon_hover_ink = is_icon.then_some(live_hover_color).flatten();
        let icon_press_ink = is_icon.then_some(live_press_color).flatten();
        let custom_live_hover = (danger_live || skin_icon_hover.is_some())
            && matches!(self.glyph, IconGlyph::ElWith(_))
            && live_hover_color.is_some();
        if icon_hover_ink.is_some() || custom_live_hover {
            e = e.hover_group_pointer();
        }
        if let Some(pi) = icon_press_ink {
            e = e.press_color(pi);
        }
        let mirror = self.mirror_in_rtl;
        let maybe_mirror = |el: El| if mirror { el.mirror_in_rtl() } else { el };
        e = match self.glyph {
            IconGlyph::Icon(i) => {
                let mut ic = maybe_mirror(icon(i, glyph).key("icon").color(ink).a11y_hidden());
                if let Some(hi) = icon_hover_ink {
                    ic = ic.group_color(hi);
                }
                e.child(ic)
            }
            IconGlyph::El(el) => e.child(maybe_mirror(el).a11y_hidden()),
            IconGlyph::ElWith(mut f) if custom_live_hover => {
                let target = live_hover_color.unwrap_or(ink);
                let pin_layer = |key, from, to, child| {
                    row().key(key).pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)).center().group_opacity(from, to).a11y_hidden().child(child)
                };
                e.child(pin_layer("glyph-rest", 1.0, 0.0, maybe_mirror(f(ink))))
                    .child(pin_layer("glyph-hover", 0.0, 1.0, maybe_mirror(f(target))))
            }
            IconGlyph::ElWith(mut f) => e.child(maybe_mirror(f(ink)).a11y_hidden()),
        };
        self.common.finish(k, e, self.label, enabled, disabled_alpha)
    }
}

#[cfg(test)]
#[path = "icon_button_tests.rs"]
mod tests;
