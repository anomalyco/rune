//! The semantic token schema every rune-kit component reads. A theme fills one `Kit` per
//! appearance (see `rune-theme-opencode` for the OpenCode theme, or [`Kit::neutral`]).
//! Components never name raw colours, sizes or fonts outside these fields.

use rune::{Anim, Color, Curve, Easing, El, Icon, Shadow, Spring, TextStyle};

mod helpers;

/// Colours for one status role (success, warning, danger, info).
#[derive(Clone, Copy, Debug, Hash)]
pub struct StateColors {
    pub bg: Color,
    pub fg: Color,
    pub border: Color,
    /// The role's icon/accent colour (card rules, status icons).
    pub icon: Color,
}

/// Semantic colours. Translucent tokens are resolved for the blend mode of the window the kit
/// was built for (`rune::theme::blends_srgb`): as authored when it blends in sRGB, the default,
/// and solved over [`Kit::blend_over`] when it blends in linear light (see
/// `rune::theme::for_blend`). Hashable, as [`Type`] and [`Radius`] are, so a row can use
/// the tokens it reads as a `memo` version.
#[derive(Clone, Copy, Debug, Hash)]
pub struct Palette {
    /// The page behind components (Storybook's frame, an app's window).
    pub page: Color,
    pub bg_base: Color,
    pub bg_deep: Color,
    pub layer_01: Color,
    pub layer_02: Color,
    pub layer_03: Color,
    pub layer_04: Color,
    pub bg_inverse: Color,
    pub bg_contrast: Color,
    pub bg_button_neutral: Color,
    pub bg_icon_button_contrast: Color,
    pub bg_accent: Color,
    /// Submit buttons and contrast icon buttons: the top sheen, the hover overlay and the ink.
    /// `submit_highlight`, `submit_hover`, `contrast_*` and `depth_*` are straight alpha (not
    /// solved over `bg_base`): they sit on dark or accent surfaces, so paint them with
    /// [`Kit::on`] and the surface they cover.
    pub submit_highlight: Color,
    pub submit_hover: Color,
    pub submit_fg: Color,
    pub submit_icon: Color,

    pub text_base: Color,
    pub text_muted: Color,
    pub text_faint: Color,
    pub text_inverse: Color,
    pub text_contrast: Color,
    pub text_accent: Color,

    pub icon_base: Color,
    pub icon_muted: Color,
    pub icon_faint: Color,
    pub icon_inverse: Color,
    pub icon_contrast: Color,
    pub icon_accent: Color,

    pub border_muted: Color,
    pub border_base: Color,
    pub border_strong: Color,
    pub border_focus: Color,

    pub hover: Color,
    pub pressed: Color,
    pub contrast_hover: Color,
    pub contrast_pressed: Color,
    pub scrim: Color,
    /// The top and bottom of the "depth" sheen on raised knobs.
    pub depth_top: Color,
    pub depth_bottom: Color,
    /// Opaque white and black that sheens and highlights are mixed from (`Kit::alpha`).
    pub white: Color,
    pub black: Color,
    /// Switch and radio knobs (off, on).
    pub knob: Color,
    pub knob_on: Color,

    pub success: StateColors,
    pub warning: StateColors,
    pub danger: StateColors,
    pub info: StateColors,

    /// Roles the kit's older ("standard" appearance) components still use.
    pub surface_base: Color,
    pub surface_weak: Color,
    pub surface_hover: Color,
    pub surface_raised: Color,
    pub surface_raised_base: Color,
    pub surface_raised_hover: Color,
    pub surface_float: Color,
    pub surface_disabled: Color,
    pub border_weak: Color,
    pub border_hover: Color,
    pub border_active: Color,
    pub border_disabled: Color,
    pub text_strong: Color,
    pub text_weak: Color,
    pub text_invert_strong: Color,
    pub icon_weaker: Color,
    /// `--border-base`, `--icon-base`, `--icon-invert-base`, `--icon-strong-base`, `--text-base`
    /// of the older token set (standard-appearance switch and checkbox).
    pub std_border: Color,
    pub std_icon: Color,
    pub std_icon_invert: Color,
    pub std_icon_strong: Color,
    pub std_text: Color,
}

/// Elevation tokens as box-shadow layers (outer and inset), painted in order. Build one from
/// [`Elevation::default`], setting its fields, and [`Elevation::with_input`] for the fields'.
#[derive(Clone, Debug, Default)]
pub struct Elevation {
    pub raised: Vec<Shadow>,
    pub floating: Vec<Shadow>,
    pub overlay: Vec<Shadow>,
    pub button_neutral: Vec<Shadow>,
    pub button_contrast: Vec<Shadow>,
    pub elements: Vec<Shadow>,
    pub switch_off: Vec<Shadow>,
    pub switch_on: Vec<Shadow>,
    /// The older `--shadow-md` used by popovers and hover cards.
    pub md: Vec<Shadow>,
    /// The standard-appearance switch thumb.
    pub knob: Vec<Shadow>,
    /// Text fields and field selects (`--v2-elevation-input`); `None` falls back to
    /// `button_neutral`, while `Some(vec![])` draws no shadow.
    pub(crate) input: Option<Vec<Shadow>>,
}

impl Elevation {
    /// Text fields' and field selects' own shadow, `--v2-elevation-input`: in OpenCode's dark
    /// theme lighter than a button's (no drop, a 16% light ring). Without it fields take
    /// [`Self::button_neutral`]; passing an empty list (`vec![]`) clears the field shadow
    /// instead of falling back.
    pub fn with_input(mut self, layers: impl Into<Vec<Shadow>>) -> Self {
        self.input = Some(layers.into());
        self
    }

    /// The shadow text fields and field selects draw ([`Self::with_input`]), falling back to
    /// [`Self::button_neutral`] when unset.
    pub fn input(&self) -> &[Shadow] {
        self.input.as_deref().unwrap_or(&self.button_neutral)
    }
}

/// Small glyphs drawn inside components (not the app's icon catalog).
#[derive(Clone, Copy, Debug)]
pub struct Glyphs {
    pub check: &'static Icon,
    pub check_small: &'static Icon,
    pub chevron_down: &'static Icon,
    pub chevron_up: &'static Icon,
    pub caret_right: &'static Icon,
    pub triangle_down: &'static Icon,
    pub triangle_right: &'static Icon,
    pub close: &'static Icon,
    pub clear: &'static Icon,
    pub copy: &'static Icon,
    pub search: &'static Icon,
    pub lock: &'static Icon,
    pub eye: &'static Icon,
    pub eye_off: &'static Icon,
    pub circle_x: &'static Icon,
    /// A short horizontal rule (card title placeholder).
    pub dash: &'static Icon,
}

/// The type scale. Sizes, weights, line heights and tracking in points.
#[derive(Clone, Copy, Debug, Hash)]
pub struct Type {
    /// Controls and body copy: 13 / 20.
    pub ui: TextStyle,
    /// `ui` at the medium weight (buttons, titles).
    pub ui_medium: TextStyle,
    /// 13 on a 16 line (inputs, menu items).
    pub ui_compact: TextStyle,
    /// Captions and small labels: 11.
    pub small: TextStyle,
    pub small_medium: TextStyle,
    /// The older text-14 body (cards).
    pub body: TextStyle,
    pub body_medium: TextStyle,
    /// The older text-13 small (accordion, checkbox, progress).
    pub text_small: TextStyle,
    pub text_small_medium: TextStyle,
    /// The older text-12 (descriptions).
    pub text_xsmall: TextStyle,
    pub text_xsmall_medium: TextStyle,
    /// Monospace copy (code, ids, hashes): 12 / 18 in the mono slot (`ui-monospace` by default on native, `IBM Plex Mono` on web).
    pub mono: TextStyle,
}

impl Type {
    /// Secondary text under a control or row (a setting's explanation, a file's size): `small`
    /// on a 16 line, so 11 / 16 in the built-in themes. A method rather than a field, so a
    /// theme's own `Type` gets it from its `small`. [`Kit::caption`] puts it on a line at the
    /// kit's text scale.
    pub fn caption(&self) -> TextStyle {
        self.small.lh(16.0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Radius {
    pub xs: f32,
    pub sm: f32,
    pub md: f32,
    pub lg: f32,
    pub xl: f32,
}

impl Radius {
    /// Sharp, square corners (`0.0` for every stop).
    pub const fn square() -> Radius {
        Radius { xs: 0.0, sm: 0.0, md: 0.0, lg: 0.0, xl: 0.0 }
    }
}

/// Hashes the radii's bits, `-0.0` as `0.0` and every NaN alike, as `Color` does.
impl std::hash::Hash for Radius {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        let bits = |x: f32| if x == 0.0 { 0 } else if x.is_nan() { f32::NAN.to_bits() } else { x.to_bits() };
        [self.xs, self.sm, self.md, self.lg, self.xl].map(bits).hash(state);
    }
}

pub(super) fn f32_hash_bits(x: f32) -> u32 {
    if x == 0.0 {
        0
    } else if x.is_nan() {
        f32::NAN.to_bits()
    } else {
        x.to_bits()
    }
}

pub(crate) fn hash_anim<H: std::hash::Hasher>(anim: &Anim, state: &mut H) {
    use std::hash::Hash;
    let Anim { curve, delay, blend, velocity, token, preserve_reduced_easing, rest_within } = *anim;
    match curve {
        Curve::Spring(s) => (0u8, f32_hash_bits(s.duration), f32_hash_bits(s.bounce)).hash(state),
        Curve::Tween { duration, easing } => {
            (1u8, f32_hash_bits(duration)).hash(state);
            match easing {
                Easing::Linear => 0u8.hash(state),
                Easing::CubicBezier(b) => {
                    (1u8, [b.x1, b.y1, b.x2, b.y2].map(f32_hash_bits)).hash(state);
                }
                Easing::Steps(n, pos) => {
                    let p = match pos {
                        rune_motion::StepPosition::Start => 0u8,
                        rune_motion::StepPosition::End => 1u8,
                        rune_motion::StepPosition::None => 2u8,
                        rune_motion::StepPosition::Both => 3u8,
                    };
                    (2u8, n, p).hash(state);
                }
                Easing::Piecewise(stops) => {
                    (3u8, stops.len()).hash(state);
                    for [x, y] in stops {
                        (f32_hash_bits(*x), f32_hash_bits(*y)).hash(state);
                    }
                }
            }
        }
        Curve::Decay(d) => (2u8, f32_hash_bits(d.rate)).hash(state),
        Curve::Instant => 3u8.hash(state),
        Curve::Hermite { duration, end_velocity } => {
            (4u8, f32_hash_bits(duration), f32_hash_bits(end_velocity)).hash(state);
        }
    }
    let blend = match blend {
        rune_motion::Blend::Auto => 0u8,
        rune_motion::Blend::Merge => 1u8,
        rune_motion::Blend::Additive => 2u8,
        rune_motion::Blend::Proportional => 3u8,
    };
    f32_hash_bits(delay).hash(state);
    blend.hash(state);
    match velocity {
        rune_motion::Velocity::Inherit => 0u8.hash(state),
        rune_motion::Velocity::Zero => 1u8.hash(state),
        rune_motion::Velocity::Uniform(v) => (2u8, f32_hash_bits(v)).hash(state),
    }
    token.hash(state);
    preserve_reduced_easing.hash(state);
    rest_within.map(f32_hash_bits).hash(state);
}

pub(crate) fn hash_anim_pair<H: std::hash::Hasher>(pair: Option<(Anim, Anim)>, state: &mut H) {
    use std::hash::Hash;
    match pair {
        None => 0u8.hash(state),
        Some((a, b)) => {
            1u8.hash(state);
            hash_anim(&a, state);
            hash_anim(&b, state);
        }
    }
}

/// Motion tokens for controls, overlays, disclosures, and pointer hover/press feedback.
///
/// `hover` and `press` default to `None`, keeping the runtime's built-in tracks (instant hover
/// enter / 0.1 s ease-out exit; `tok::motion::INSTANT` press down / `SNAPPY` or `POP` up) and
/// letting an enclosing [`El::hover_motion_within`](rune::El::hover_motion_within) apply.
///
/// ```
/// # use rune::{Anim, Curve, Easing};
/// # use rune_kit_core::Kit;
/// let mut k = Kit::neutral(true);
/// k.motion = k.motion
///     .hover_motion(Anim::INSTANT, Curve::tween(0.12, Easing::EASE_OUT))
///     .press_motion(Curve::tween(0.08, Easing::EASE_OUT), Curve::tween(0.16, Easing::EASE_OUT));
/// ```
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Motion {
    /// Controls changing state (switch thumb, checkbox, colour changes): ~90–170 ms ease-out on the web.
    pub control: Spring,
    /// Overlays opening and closing (popover, menu, tooltip): ~120–150 ms.
    pub overlay: Spring,
    /// Disclosure transitions (shell `SplitView` panes via `PaneMotion`, and `SidebarSection` collapse/expand).
    pub disclosure: Spring,
    /// Default hover `(enter, exit)` curves for kit controls; `None` keeps the runtime default
    /// (instant enter, 0.1 s ease-out exit). Overridden by explicit [`El::hover_motion`] or an
    /// enclosing [`El::hover_motion_within`], and reduced under Reduce Motion.
    pub hover: Option<(Anim, Anim)>,
    /// Default press `(down, up)` curves for kit controls; `None` keeps the runtime default
    /// (`tok::motion::INSTANT` down, `SNAPPY` / `POP` up). Overridden by explicit
    /// [`El::press_motion`], and reduced under Reduce Motion.
    pub press: Option<(Anim, Anim)>,
}

impl Default for Motion {
    fn default() -> Self {
        Self {
            control: rune::tok::motion::SNAPPY,
            overlay: rune::tok::motion::SNAPPY,
            disclosure: rune::tok::motion::DEFAULT,
            hover: None,
            press: None,
        }
    }
}

impl Motion {
    /// Sets the default hover `(enter, exit)` curves for kit controls.
    pub fn hover_motion(mut self, enter: impl Into<Anim>, exit: impl Into<Anim>) -> Self {
        self.hover = Some((enter.into(), exit.into()));
        self
    }

    /// Sets the default press `(down, up)` curves for kit controls.
    pub fn press_motion(mut self, down: impl Into<Anim>, up: impl Into<Anim>) -> Self {
        self.press = Some((down.into(), up.into()));
        self
    }
}

impl std::hash::Hash for Motion {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        for s in [self.control, self.overlay, self.disclosure] {
            (f32_hash_bits(s.duration), f32_hash_bits(s.bounce)).hash(state);
        }
        hash_anim_pair(self.hover, state);
        hash_anim_pair(self.press, state);
    }
}

/// Generic semantic role for a piece of text.
///
/// Resolves to a concrete [`Color`] via [`Kit::role_color`] (or [`TextRoles::resolve`]), using
/// the matching override on [`Kit::roles`] when set and falling back to [`Kit::c`] otherwise.
/// App-specific roles (such as chat or session states) belong in the app.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum TextRole {
    /// Timestamps, counts, and secondary metadata (`c.text_muted` when unset).
    Meta,
    /// Hyperlinks (`c.text_accent` when unset).
    Link,
    /// Inline and monospace code (`c.text_base` when resolved; markdown inline code and rich
    /// text inherit their surrounding text colour when unset).
    Code,
    /// Added diff lines, tints, and markers (`c.success.icon` when unset).
    Added,
    /// Removed diff lines, tints, and markers (`c.danger.icon` when unset).
    Removed,
    /// Error messages and diagnostics (`c.danger.fg` when unset).
    Error,
}

impl TextRole {
    /// Every built-in generic text role, in declaration order.
    pub const ALL: [TextRole; 6] = [
        TextRole::Meta,
        TextRole::Link,
        TextRole::Code,
        TextRole::Added,
        TextRole::Removed,
        TextRole::Error,
    ];

    /// Lowercase diagnostic name for this role (e.g. `"meta"`, `"link"`), matching
    /// [`TextShortfall::name`](crate::TextShortfall::name).
    pub const fn name(self) -> &'static str {
        match self {
            TextRole::Meta => "meta",
            TextRole::Link => "link",
            TextRole::Code => "code",
            TextRole::Added => "added",
            TextRole::Removed => "removed",
            TextRole::Error => "error",
        }
    }
}

/// Optional semantic text-role colour overrides on [`Kit::roles`].
///
/// Every field defaults to `None` and falls back to the kit's existing [`Palette`] tokens, so
/// existing themes and post-hoc edits to [`Kit::c`] keep their exact built-in colours until a
/// role is explicitly set.
///
/// ```
/// # use rune::color::hex;
/// # use rune_kit_core::{Kit, TextRole};
/// let mut k = Kit::neutral(true);
/// assert_eq!(k.role_color(TextRole::Link), k.c.text_accent);
/// let link = hex("#38bdf8").unwrap();
/// k.roles.link = Some(link);
/// assert_eq!(k.role_color(TextRole::Link), link);
/// ```
#[derive(Clone, Copy, Debug, Default, PartialEq, Hash)]
pub struct TextRoles {
    /// Timestamps, counts, and secondary metadata (`c.text_muted` when `None`).
    pub meta: Option<Color>,
    /// Hyperlinks (`c.text_accent` when `None`).
    pub link: Option<Color>,
    /// Inline and monospace code (`c.text_base` via [`Kit::role_color`]; markdown inline code
    /// and rich text inputs inherit their surrounding text colour when `None`).
    pub code: Option<Color>,
    /// Added diff lines, tints, and counts (`c.success.icon` / `c.success.fg` when `None`).
    pub added: Option<Color>,
    /// Removed diff lines, tints, and counts (`c.danger.icon` / `c.danger.fg` when `None`).
    pub removed: Option<Color>,
    /// Error text (`c.danger.fg` when `None`).
    pub error: Option<Color>,
}

impl TextRoles {
    /// Returns the explicit override for `role`, or `None` when it inherits from [`Palette`].
    pub const fn get(&self, role: TextRole) -> Option<Color> {
        match role {
            TextRole::Meta => self.meta,
            TextRole::Link => self.link,
            TextRole::Code => self.code,
            TextRole::Added => self.added,
            TextRole::Removed => self.removed,
            TextRole::Error => self.error,
        }
    }

    /// Returns a copy with `role` overridden to `color`.
    pub const fn with(mut self, role: TextRole, color: Color) -> Self {
        match role {
            TextRole::Meta => self.meta = Some(color),
            TextRole::Link => self.link = Some(color),
            TextRole::Code => self.code = Some(color),
            TextRole::Added => self.added = Some(color),
            TextRole::Removed => self.removed = Some(color),
            TextRole::Error => self.error = Some(color),
        }
        self
    }

    /// Resolves `role` to its override when set, or the matching default token in `palette`.
    pub fn resolve(&self, role: TextRole, palette: &Palette) -> Color {
        self.get(role).unwrap_or(match role {
            TextRole::Meta => palette.text_muted,
            TextRole::Link => palette.text_accent,
            TextRole::Code => palette.text_base,
            TextRole::Added => palette.success.icon,
            TextRole::Removed => palette.danger.icon,
            TextRole::Error => palette.danger.fg,
        })
    }
}

/// Semantic design-token bundle read by every `rune-kit` component.
///
/// Construct a custom theme either from a three-colour seed with [`Kit::from_palette`] or by
/// overriding selected fields via struct update syntax from [`Kit::neutral`], attaching typed
/// third-party tokens with [`Kit::with_ext`]:
///
/// ```no_run
/// use rune_kit_core::{Kit, PaletteSeed, Radius};
///
/// // 1. Derive an accessible palette from three seed colours:
/// # let seed = PaletteSeed { bg: rune::Color::BLACK, fg: rune::Color::WHITE, accent: rune::Color::WHITE };
/// let _seeded = Kit::from_palette(seed);
///
/// // 2. Override specific fields forward-compatibly so future `Kit` fields keep defaults:
/// let base = Kit::neutral(true);
/// let _custom = Kit {
///     c: base.c,
///     radius: Radius { md: 10.0, ..base.radius },
///     ..Kit::neutral(true)
/// };
/// ```
///
/// Struct update from [`Kit::neutral`] (`..Kit::neutral(dark)`) stays forward-compatible as new
/// fields are added to `Kit`, while preserving direct field construction for themes.
#[derive(Clone, Debug)]
pub struct Kit {
    pub dark: bool,
    pub c: Palette,
    pub elevation: Elevation,
    pub glyph: Glyphs,
    pub ty: Type,
    pub radius: Radius,
    pub motion: Motion,
    /// The surface translucent colours are solved over when the window blends in linear light
    /// (`App::srgb_blend(false)`), so they look as they would blended in sRGB. None leaves
    /// colours as they are in both modes.
    pub blend_over: Option<Color>,
    /// When set, zero-blur elevation layers (rings) take this palette colour as they are
    /// painted, so they follow token overrides made after the kit was built
    /// ([`Kit::from_palette`] sets `c.border_base`).
    pub ring: Option<fn(&Palette) -> Color>,
    /// Invalid inputs also paint their text, placeholder and caret in `c.danger.fg`
    /// (`@opencode/ui`'s look). Otherwise only the outline turns `danger`.
    pub invalid_text: bool,
    /// A [`SegmentedControl`](crate::SegmentedControl) with a width in points sizes its segments
    /// to their labels when an equal share would cut one and the labels together fit (a long
    /// translation beside short ones). Off, the default, segments share the width equally and a
    /// label too long for its share is cut with an ellipsis.
    pub segments_fit_labels: bool,
    /// A [`Popover`](crate::Popover) with a close callback also closes on Escape, wherever focus
    /// is ([`El::on_escape`](rune::El::on_escape)). Off, the default, it closes on its close
    /// button and presses outside.
    pub popover_escape: bool,
    /// The system contrast theme's highlight while one paints the window (CSS
    /// `forced-colors: active`). Fields then draw their edge as a border in `c.text_base` (2
    /// points and dashed when invalid) and focus as a 2 point ring in this colour, 2 out, so
    /// rest, focus and invalid stay apart in the theme's few colours (`text-input.css`,
    /// opencode#65100).
    pub forced: Option<Color>,
    /// Component metrics a theme sets in place of the built-in ones (button and switch sizes,
    /// field box, text area type, checkbox colours). `Metrics::default()` keeps them all.
    pub metrics: crate::Metrics,
    /// Optional semantic text-role colour overrides (`meta`, `link`, `code`, `added`, `removed`,
    /// `error`). `TextRoles::default()` keeps every role on its existing [`Palette`] fallback.
    pub roles: TextRoles,
    /// Typed extension token overrides attached by themes or apps for third-party components
    /// ([`Kit::ext`], [`Kit::with_ext`], [`Kit::set_ext`]). [`crate::KitExtensions::default`] keeps
    /// zero heap allocation and lets every [`crate::KitExt`] derive its defaults on demand.
    pub extensions: crate::KitExtensions,
}

#[cfg(test)]
#[path = "roles_tests.rs"]
mod roles_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use std::hash::{BuildHasher, RandomState};

    #[test]
    fn equal_tokens_hash_equal() {
        let s = RandomState::new();
        let (a, b, light) = (Kit::neutral(true), Kit::neutral(true), Kit::neutral(false));
        assert_eq!(s.hash_one(a.c), s.hash_one(b.c));
        assert_eq!(s.hash_one(a.ty), s.hash_one(b.ty));
        assert_eq!(s.hash_one(a.radius), s.hash_one(b.radius));
        assert_ne!(s.hash_one(a.c), s.hash_one(light.c));
        let negative = Radius { xs: -0.0, ..a.radius };
        assert_eq!(s.hash_one(Radius { xs: 0.0, ..a.radius }), s.hash_one(negative));
        assert_ne!(s.hash_one(a.radius), s.hash_one(Radius { md: a.radius.md + 1.0, ..a.radius }));
        let ty = Type { ui: a.ty.ui.lh(a.ty.ui.line_height + 1.0), ..a.ty };
        assert_ne!(s.hash_one(a.ty), s.hash_one(ty));
        assert_eq!(s.hash_one(a.ty.ui.tracking(0.0)), s.hash_one(a.ty.ui.tracking(-0.0)));
    }

    #[test]
    fn state_helpers_match_manual_elements_bit_for_bit() {
        use rune::{Cx, Env, Runtime, col, el};
        use rune::render::{KIND_LAYER, KIND_LAYER_END};

        fn build_helpers(_: &(), _: &mut Cx<()>) -> El {
            let k = Kit::neutral(true);
            let hovered = k.surface_state(el().key("s").size(40.0, 20.0), crate::State::Hover, k.c.bg_base, k.c.hover, k.c.pressed, true);
            let hovered_only = k.hover_surface(el().key("h").size(40.0, 20.0), k.c.bg_base, k.c.hover, true, false);
            let overlay_pressed = k.overlay_state(el().key("o").size(40.0, 20.0), crate::State::Pressed, false, true);
            let focused = k.focus_ring_state(el().key("f").size(40.0, 20.0).fill(k.c.bg_base), 2.0, 1.0, true);
            let dimmed = k.disabled_dim(el().key("d").size(40.0, 20.0).fill(k.c.bg_base).child(el().size(10.0, 10.0).fill(k.c.text_base)), true);
            col().child(hovered).child(hovered_only).child(overlay_pressed).child(focused).child(dimmed)
        }

        fn build_manual(_: &(), _: &mut Cx<()>) -> El {
            let k = Kit::neutral(true);
            let hovered = el().key("s").size(40.0, 20.0).fill(crate::over(k.c.hover, k.c.bg_base));
            let hovered_only = el().key("h").size(40.0, 20.0).fill(crate::over(k.c.hover, k.c.bg_base));
            let overlay_pressed = el().key("o").size(40.0, 20.0).fill(k.c.pressed);
            let focused = el().key("f").size(40.0, 20.0).fill(k.c.bg_base).focus_ring(2.0, 1.0, k.c.border_focus).outline(2.0, 1.0, k.c.border_focus);
            let dimmed = el().key("d").size(40.0, 20.0).fill(k.c.bg_base).child(el().size(10.0, 10.0).fill(k.c.text_base)).layer_opacity(0.5);
            col().child(hovered).child(hovered_only).child(overlay_pressed).child(focused).child(dimmed)
        }

        let mut a = Runtime::new((), build_helpers, (200.0, 200.0), Env::new(true, 1.0));
        let mut b = Runtime::new((), build_manual, (200.0, 200.0), Env::new(true, 1.0));
        a.frame(0.0);
        b.frame(0.0);
        assert_eq!(a.instances.len(), b.instances.len());
        for (ia, ib) in a.instances.iter().zip(&b.instances) {
            assert_eq!((ia.rect, ia.fill, ia.border, ia.params), (ib.rect, ib.fill, ib.border, ib.params));
        }
        let opens = a.instances.iter().filter(|i| i.params[1] == KIND_LAYER).count();
        let closes = a.instances.iter().filter(|i| i.params[1] == KIND_LAYER_END).count();
        assert!(opens >= 1 && opens == closes, "disabled_dim balances compositing layers");
    }

    #[test]
    fn elevation_input_distinguishes_unset_from_empty() {
        let ring = Shadow { spread: 0.5, color: Color::WHITE.alpha(0.2), ..Shadow::default() };
        let drop = Shadow { y: 1.0, blur: 2.0, color: Color::BLACK.alpha(0.3), ..Shadow::default() };

        let mut e = Elevation::default();
        e.button_neutral = vec![ring];
        assert_eq!(e.input(), &[ring]);

        let cleared = e.clone().with_input(Vec::new());
        assert_eq!(cleared.input(), &[] as &[Shadow]);
        assert_eq!(cleared.button_neutral, vec![ring]);

        let custom = vec![ring, drop];
        let overridden = e.with_input(custom.clone());
        assert_eq!(overridden.input(), custom.as_slice());
    }

    #[test]
    fn text_input_with_empty_input_elevation_emits_no_box_shadow() {
        use rune::render::{KIND_INSET, KIND_SHADOW};
        use rune::{Cx, Env, Runtime, TextEdit, col};

        struct State {
            kit: Kit,
            edit: TextEdit,
        }

        fn view(s: &State, _: &mut Cx<State>) -> El {
            col().padding(16.0).child(crate::TextInput::new(&s.edit).build(&s.kit).key("field"))
        }

        let default_kit = Kit::neutral(true);
        assert!(!default_kit.elevation.button_neutral.is_empty());
        let expected_default: Vec<Shadow> = default_kit.shadow_layers(default_kit.elevation.input()).collect();
        assert!(!expected_default.is_empty());

        let mut rt_default = Runtime::new(
            State { kit: default_kit, edit: TextEdit::new("") },
            view,
            (320.0, 80.0),
            Env::new(true, 1.0),
        );
        rt_default.frame(0.0);
        assert_eq!(rt_default.presented_pose("field").unwrap().shadows(), expected_default.as_slice());

        let mut cleared_kit = Kit::neutral(true);
        cleared_kit.elevation = cleared_kit.elevation.with_input(vec![]);
        assert!(!cleared_kit.elevation.button_neutral.is_empty());
        assert!(cleared_kit.elevation.input().is_empty());

        let mut rt_cleared = Runtime::new(
            State { kit: cleared_kit, edit: TextEdit::new("") },
            view,
            (320.0, 80.0),
            Env::new(true, 1.0),
        );
        rt_cleared.frame(0.0);
        assert!(rt_cleared.presented_pose("field").unwrap().shadows().is_empty());
        assert!(!rt_cleared.instances.iter().any(|i| i.params[1] == KIND_SHADOW || i.params[1] == KIND_INSET));
    }

    #[test]
    fn hash_anim_covers_reduced_easing_and_rest_within() {
        use rune::AnimExt as _;
        use std::hash::Hasher as _;

        let s = RandomState::new();
        let hash = |a: Anim| {
            let mut h = s.build_hasher();
            hash_anim(&a, &mut h);
            h.finish()
        };
        let base = Anim::new(Curve::tween(0.18, Easing::EASE_OUT));
        assert_eq!(hash(base), hash(base));
        assert_ne!(hash(base), hash(base.preserve_reduced_easing()));
        assert_ne!(hash(base), hash(base.rest_within(0.25)));
        assert_ne!(hash(base.rest_within(0.25)), hash(base.rest_within(0.5)));

        let pos_zero = Anim { rest_within: Some(0.0), ..base };
        let neg_zero = Anim { rest_within: Some(-0.0), ..base };
        assert_eq!(pos_zero, neg_zero);
        assert_eq!(hash(pos_zero), hash(neg_zero));
        assert_ne!(hash(base), hash(pos_zero));

        let nan_a = Anim { rest_within: Some(f32::NAN), ..base };
        let nan_b = Anim { rest_within: Some(f32::NAN), ..base };
        assert_eq!(hash(nan_a), hash(nan_b));

        let m_base = Motion::default().hover_motion(base, base);
        let m_reduced = Motion::default().hover_motion(base.preserve_reduced_easing(), base);
        let m_rest = Motion::default().hover_motion(base, base.rest_within(0.25));
        assert_ne!(s.hash_one(m_base), s.hash_one(m_reduced));
        assert_ne!(s.hash_one(m_base), s.hash_one(m_rest));
    }
}
