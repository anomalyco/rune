use rune::{Color, El};

use crate::{Kit, State};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ButtonVariant {
    #[default]
    Neutral,
    Danger,
    Warning,
    Outline,
    Contrast,
    Submit,
    Ghost,
    GhostMuted,
    GhostFaint,
    Loading,
}

/// Resolved surface tokens for a button variant: fill, sheen, shadows, ring, hover/press
/// overlays, ink, icon colour and disabled layer opacity. Construct from a [`ButtonVariant`] via
/// [`ButtonSkin::for_variant`] and pass to [`Button::skin`](super::Button::skin) or
/// [`IconButton::skin`](super::IconButton::skin) (or customize a variant's skin in place with
/// [`Button::skin_with`](super::Button::skin_with) /
/// [`IconButton::skin_with`](super::IconButton::skin_with)), or apply to any custom element via
/// [`ButtonSkin::paint`].
///
/// ```
/// # use rune::Color;
/// # use rune_kit_core::{Button, ButtonSkin, ButtonVariant, ControlSize, Kit};
/// # let k = Kit::neutral(true);
/// let skin = ButtonSkin::for_variant(&k, ButtonVariant::Contrast)
///     .fill(Color { r: 0.14, g: 0.56, b: 0.30, a: 1.0 })
///     .ink(Color::WHITE)
///     .icon(Color::WHITE);
/// let _btn = Button::new("Accept")
///     .control_size(ControlSize::Regular)
///     .skin(skin)
///     .build(&k);
/// ```
#[derive(Clone, Debug, PartialEq)]
pub struct ButtonSkin {
    pub fill: Color,
    pub sheen: Option<[Color; 2]>,
    pub shadows: Vec<rune::Shadow>,
    /// An `inset 0 0 0 w` box-shadow ring, which keeps its fractional width.
    pub ring: Option<(f32, Color)>,
    pub hover: Color,
    pub pressed: Color,
    pub ink: Color,
    pub icon: Color,
    /// Optional icon colour override while hovered (falls back to variant hover ink or `icon`).
    pub icon_hover: Option<Color>,
    /// Optional icon colour override while pressed (falls back to `icon_hover`, variant hover ink, or `icon`).
    pub icon_pressed: Option<Color>,
    pub disabled_opacity: f32,
}

/// Zero-allocation borrowed form of [`ButtonSkin`] used internally when painting built-in
/// button, icon-button, and number-pad variants directly from [`Kit::elevation`].
#[derive(Clone, Copy, Debug)]
pub(crate) struct BorrowedButtonSkin<'a> {
    pub(crate) fill: Color,
    pub(crate) sheen: Option<[Color; 2]>,
    pub(crate) shadows: &'a [rune::Shadow],
    pub(crate) ring: Option<(f32, Color)>,
    pub(crate) hover: Color,
    pub(crate) pressed: Color,
    pub(crate) ink: Color,
    pub(crate) icon: Color,
    pub(crate) disabled_opacity: f32,
}

impl<'a> BorrowedButtonSkin<'a> {
    /// Resolves the kit's surface tokens for `variant` without cloning elevation shadow `Vec`s.
    pub(crate) fn for_variant(k: &'a Kit, variant: ButtonVariant) -> BorrowedButtonSkin<'a> {
        let (c, e) = (&k.c, &k.elevation);
        let neutral = |ink: Color| BorrowedButtonSkin {
            fill: c.bg_button_neutral, sheen: None, shadows: &e.button_neutral, ring: None,
            hover: c.hover, pressed: c.pressed, ink, icon: ink, disabled_opacity: 0.5,
        };
        let ghost = |ink: Color, icon: Color| BorrowedButtonSkin {
            fill: Color::TRANSPARENT, sheen: None, shadows: &[], ring: None,
            hover: c.hover, pressed: c.pressed, ink, icon, disabled_opacity: 0.5,
        };
        let solid = |fill: Color, sheen_top: Color, hover: Color, ink: Color| BorrowedButtonSkin {
            fill, sheen: Some([sheen_top, k.light(0.0)]), shadows: &e.button_contrast, ring: None,
            hover, pressed: k.on(c.contrast_pressed, fill), ink, icon: ink, disabled_opacity: 0.4,
        };
        match variant {
            ButtonVariant::Neutral => neutral(c.text_base),
            ButtonVariant::Danger => neutral(c.danger.fg),
            ButtonVariant::Warning => neutral(c.warning.fg),
            ButtonVariant::Outline => BorrowedButtonSkin { ring: Some((1.0, c.border_muted)), ..ghost(c.text_base, c.text_base) },
            ButtonVariant::Contrast => solid(c.bg_contrast, k.light_on(0.2, c.bg_contrast), k.on(c.contrast_hover, c.bg_contrast), c.text_contrast),
            ButtonVariant::Submit => solid(c.bg_icon_button_contrast, k.on(c.submit_highlight, c.bg_icon_button_contrast), k.on(c.submit_hover, c.bg_icon_button_contrast), c.submit_fg),
            ButtonVariant::Ghost => ghost(c.text_base, c.text_base),
            ButtonVariant::GhostMuted => ghost(c.text_muted, c.icon_muted),
            ButtonVariant::GhostFaint => ghost(c.text_faint, c.icon_faint),
            ButtonVariant::Loading => BorrowedButtonSkin {
                fill: c.layer_02, ring: Some((0.5, c.border_muted)), hover: Color::TRANSPARENT,
                pressed: Color::TRANSPARENT, disabled_opacity: 1.0, ..ghost(c.text_base, c.text_base)
            },
        }
    }

    pub(crate) fn into_owned(self) -> ButtonSkin {
        ButtonSkin {
            fill: self.fill,
            sheen: self.sheen,
            shadows: self.shadows.to_vec(),
            ring: self.ring,
            hover: self.hover,
            pressed: self.pressed,
            ink: self.ink,
            icon: self.icon,
            icon_hover: None,
            icon_pressed: None,
            disabled_opacity: self.disabled_opacity,
        }
    }

    pub(crate) fn paint(&self, k: &Kit, e: El, state: State, interactive: bool) -> El {
        paint_skin(k, e, state, interactive, self.fill, self.sheen, self.shadows, self.ring, self.hover, self.pressed)
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_skin(
    k: &Kit,
    e: El,
    state: State,
    interactive: bool,
    fill: Color,
    sheen: Option<[Color; 2]>,
    shadows: &[rune::Shadow],
    ring: Option<(f32, Color)>,
    hover: Color,
    pressed: Color,
) -> El {
    let fr = k.focus_ring_metrics();
    let e = k.focus_ring_state(
        e.focusable(interactive && state != State::Disabled),
        fr.width,
        fr.offset,
        state == State::Focus && interactive,
    );
    let mut e = k.elevate(k.surface_state(e, state, fill, hover, pressed, interactive), shadows);
    if let Some([top, bottom]) = sheen {
        e = e.gradient(top, bottom);
    }
    if let Some((w, c)) = ring {
        e = e.box_shadow(rune::Shadow { spread: w, color: c, inset: true, ..rune::Shadow::default() });
    }
    e
}

impl ButtonSkin {
    /// Resolves the kit's surface tokens for `variant`.
    pub fn for_variant(k: &Kit, variant: ButtonVariant) -> ButtonSkin {
        BorrowedButtonSkin::for_variant(k, variant).into_owned()
    }

    /// Sets the resting surface fill colour.
    pub fn fill(mut self, fill: Color) -> Self { self.fill = fill; self }
    /// Sets the optional top-to-bottom sheen gradient overlay.
    pub fn sheen(mut self, sheen: Option<[Color; 2]>) -> Self { self.sheen = sheen; self }
    /// Sets the elevation box-shadow layers.
    pub fn shadows(mut self, shadows: Vec<rune::Shadow>) -> Self { self.shadows = shadows; self }
    /// Sets the optional inset ring `(width, color)`.
    pub fn ring(mut self, ring: Option<(f32, Color)>) -> Self { self.ring = ring; self }
    /// Sets the hover overlay colour.
    pub fn hover(mut self, hover: Color) -> Self { self.hover = hover; self }
    /// Sets the pressed overlay colour.
    pub fn pressed(mut self, pressed: Color) -> Self { self.pressed = pressed; self }
    /// Sets the label text colour.
    pub fn ink(mut self, ink: Color) -> Self { self.ink = ink; self }
    /// Sets the icon and slot colour.
    pub fn icon(mut self, icon: Color) -> Self { self.icon = icon; self }
    /// Sets the icon colour while hovered, keeping [`Self::icon`] as the resting colour (applies
    /// to forced `State::Hover` and live hover on `Button` icons and `IconButton`, including
    /// `IconButton::from_el_with`).
    pub fn icon_hover(mut self, icon_hover: Color) -> Self { self.icon_hover = Some(icon_hover); self }
    /// Sets the icon colour while pressed (falls back to [`Self::icon_hover`] when unset).
    /// Applies to forced `State::Pressed` on `Button` and `IconButton` (including
    /// `IconButton::from_el_with`) and to live pointer presses on built-in `Icon` glyphs in
    /// `IconButton`; `Button` leaves label text untinted and `from_el_with` uses its hover (or
    /// resting) layer during live presses.
    pub fn icon_pressed(mut self, icon_pressed: Color) -> Self { self.icon_pressed = Some(icon_pressed); self }
    /// Sets the layer opacity applied when disabled.
    pub fn disabled_opacity(mut self, disabled_opacity: f32) -> Self {
        self.disabled_opacity = disabled_opacity;
        self
    }

    /// Paints this button skin onto `e` for `state`. `State::Rest` leaves live hover/press
    /// overlays to the runtime when `interactive` is true.
    pub fn paint(&self, k: &Kit, e: El, state: State, interactive: bool) -> El {
        paint_skin(k, e, state, interactive, self.fill, self.sheen, &self.shadows, self.ring, self.hover, self.pressed)
    }
}
