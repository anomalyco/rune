//! Button and IconButton (`@opencode/ui` actions/button, actions/icon-button).

use rune::{Color, El, Icon, IntoPressHandler, TextStyle, icon, row, text};

use crate::overlays::combobox::builder_setters;
use crate::{Acts, ControlSize, Kit, RollingText, State, headless};

/// The older button sizes. A `Button` is 24, 28 or 32 points tall and an `IconButton` 20, 24
/// or 28. For a `Button`, `Small` is `ControlSize::Regular`, `Normal` is `ControlSize::Large`
/// and `Large` sits between `Large` (28) and `ExtraLarge` (36). For an `IconButton` the names
/// match: `Small`, `Regular` and `Large`.
#[deprecated(note = "use `control_size(ControlSize::..)`: for a Button, Small → Regular, Normal → Large, Large → Large or ExtraLarge; for an IconButton, Small → Small, Normal → Regular, Large → Large")]
#[allow(deprecated)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ButtonSize {
    Small,
    #[default]
    Normal,
    Large,
}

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
/// [`ButtonSkin::for_variant`] and apply to any custom element via [`ButtonSkin::paint`].
#[derive(Clone, Debug)]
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
    pub disabled_opacity: f32,
}

impl ButtonSkin {
    /// Resolves the kit's surface tokens for `variant`.
    pub fn for_variant(k: &Kit, variant: ButtonVariant) -> ButtonSkin {
        let (c, e) = (&k.c, &k.elevation);
        let neutral = |ink: Color| ButtonSkin {
            fill: c.bg_button_neutral, sheen: None, shadows: e.button_neutral.clone(), ring: None,
            hover: c.hover, pressed: c.pressed, ink, icon: ink, disabled_opacity: 0.5,
        };
        let ghost = |ink: Color, icon: Color| ButtonSkin {
            fill: Color::TRANSPARENT, sheen: None, shadows: Vec::new(), ring: None,
            hover: c.hover, pressed: c.pressed, ink, icon, disabled_opacity: 0.5,
        };
        let solid = |fill: Color, sheen_top: Color, hover: Color, ink: Color| ButtonSkin {
            fill, sheen: Some([sheen_top, k.light(0.0)]), shadows: e.button_contrast.clone(), ring: None,
            hover, pressed: k.on(c.contrast_pressed, fill), ink, icon: ink, disabled_opacity: 0.4,
        };
        match variant {
            ButtonVariant::Neutral => neutral(c.text_base),
            ButtonVariant::Danger => neutral(c.danger.fg),
            ButtonVariant::Warning => neutral(c.warning.fg),
            ButtonVariant::Outline => ButtonSkin { ring: Some((1.0, c.border_muted)), ..ghost(c.text_base, c.text_base) },
            ButtonVariant::Contrast => solid(c.bg_contrast, k.light_on(0.2, c.bg_contrast), k.on(c.contrast_hover, c.bg_contrast), c.text_contrast),
            ButtonVariant::Submit => solid(c.bg_icon_button_contrast, k.on(c.submit_highlight, c.bg_icon_button_contrast), k.on(c.submit_hover, c.bg_icon_button_contrast), c.submit_fg),
            ButtonVariant::Ghost => ghost(c.text_base, c.text_base),
            ButtonVariant::GhostMuted => ghost(c.text_muted, c.icon_muted),
            ButtonVariant::GhostFaint => ghost(c.text_faint, c.icon_faint),
            ButtonVariant::Loading => ButtonSkin {
                fill: c.layer_02, ring: Some((0.5, c.border_muted)), hover: Color::TRANSPARENT,
                pressed: Color::TRANSPARENT, disabled_opacity: 1.0, ..ghost(c.text_base, c.text_base)
            },
        }
    }

    /// Paints this button skin onto `e` for `state`. `State::Rest` leaves live hover/press
    /// overlays to the runtime when `interactive` is true.
    pub fn paint(&self, k: &Kit, e: El, state: State, interactive: bool) -> El {
        let fr = k.focus_ring_metrics();
        let e = k.focus_ring_state(
            e.focusable(interactive && state != State::Disabled),
            fr.width,
            fr.offset,
            state == State::Focus && interactive,
        );
        let mut e = k.elevate(k.surface_state(e, state, self.fill, self.hover, self.pressed, interactive), &self.shadows);
        if let Some([top, bottom]) = self.sheen {
            e = e.gradient(top, bottom);
        }
        if let Some((w, c)) = self.ring {
            e = e.box_shadow(rune::Shadow { spread: w, color: c, inset: true, ..rune::Shadow::default() });
        }
        e
    }
}

/// A size set with `control_size`, or with the deprecated `size`, which keeps its old metrics.
#[derive(Clone, Copy)]
#[allow(deprecated)]
enum Size {
    Control(ControlSize),
    Legacy(ButtonSize),
}

/// What a [`Button`] draws for its label.
enum Label {
    Text,
    Rolling(String),
    Custom(Box<dyn FnOnce(TextStyle, Color) -> El>),
}

/// Custom element for a [`Button`]'s leading or trailing slot: a fixed [`El`] or a closure
/// producing an [`El`] from the button's resolved icon colour.
enum Slot {
    El(El),
    With(Box<dyn FnMut(Color) -> El>),
}

impl Slot {
    fn build(self, color: Color, rolling: bool) -> El {
        let mut el = match self { Slot::El(e) => e, Slot::With(mut f) => f(color) }.a11y_hidden();
        if rolling { el = el.width_leads(); }
        el
    }
}

pub(crate) use rune_headless::format_shortcut;

fn join_help_shortcut(prefix: &str, shortcut: &str) -> String {
    let mut out = String::with_capacity(prefix.len() + 2 + shortcut.len());
    out.push_str(prefix);
    out.push_str("  ");
    out.push_str(shortcut);
    out
}

pub(crate) fn compose_help_with_shortcut(
    help: Option<&str>,
    label: Option<&str>,
    formatted_shortcut: Option<String>,
) -> Option<String> {
    match (help, label, formatted_shortcut) {
        (Some(h), _, Some(s)) if !h.is_empty() => Some(join_help_shortcut(h, &s)),
        (None, Some(l), Some(s)) if !l.is_empty() => Some(join_help_shortcut(l, &s)),
        (_, _, Some(s)) => Some(s),
        (Some(h), _, None) if !h.is_empty() => Some(h.to_owned()),
        _ => None,
    }
}

/// Shared sizing, state, ARIA, tooltip, shortcut, and press-handler fields for [`Button`] and
/// [`IconButton`], delegating accessibility and activation to [`headless::Toggle`] (for plain
/// toggle buttons) and [`headless::Button`]. Styled buttons leave `press_on_return(false)` so
/// `Return` stays routed to `El::default_button` unless the window opts into `Cx::press_on_return`
/// or the caller chains `.press_on_return()`.
struct ActionCommon {
    size: Size,
    state: State,
    expanded: Option<bool>,
    pressed: Option<bool>,
    help: Option<String>,
    shortcut: Option<String>,
    acts: Acts,
}

impl Default for ActionCommon {
    fn default() -> Self {
        Self {
            size: Size::Control(ControlSize::Regular),
            state: State::Rest,
            expanded: None,
            pressed: None,
            help: None,
            shortcut: None,
            acts: Acts::default(),
        }
    }
}

impl ActionCommon {
    fn is_active(&self) -> bool { self.expanded == Some(true) || self.pressed == Some(true) }

    fn finish(self, k: &Kit, e: El, label: Option<String>, enabled: bool, disabled_alpha: f32) -> El {
        let formatted_shortcut = self.shortcut.as_deref().map(format_shortcut).filter(|s| !s.is_empty());
        self.finish_with_shortcut(k, e, label, enabled, disabled_alpha, formatted_shortcut)
    }

    fn finish_with_shortcut(
        self,
        k: &Kit,
        mut e: El,
        label: Option<String>,
        enabled: bool,
        disabled_alpha: f32,
        formatted_shortcut: Option<String>,
    ) -> El {
        let Self { state, expanded, pressed, help, shortcut, acts, .. } = self;
        if let Some(t) = compose_help_with_shortcut(help.as_deref(), label.as_deref(), formatted_shortcut) {
            e = e.help(t);
        }
        e = k.disabled_dim_alpha(e, state == State::Disabled, disabled_alpha);
        // A help text that names an unlabelled icon button isn't read twice as its description.
        let (a11y_label, description) = match label {
            Some(lbl) => (Some(lbl), help),
            None => (help, None),
        };
        if let (Some(on), None, None) = (pressed, expanded, shortcut.as_deref()) {
            let mut toggle = headless::Toggle::new(on, e)
                .description(description.unwrap_or_default())
                .disabled(!enabled)
                .press_on_return(false)
                .with_acts(acts);
            if let Some(label) = a11y_label {
                toggle = toggle.label(label);
            }
            return toggle.build();
        }
        let mut btn = headless::Button::new(e)
            .description(description.unwrap_or_default())
            .disabled(!enabled)
            .press_on_return(false)
            .with_acts(acts);
        if let Some(label) = a11y_label { btn = btn.label(label); }
        if let Some(shortcut) = shortcut { btn = btn.shortcut(shortcut); }
        if let Some(open) = expanded { btn = btn.expanded(open); }
        if let Some(on) = pressed { btn = btn.pressed(on); }
        btn.build()
    }
}

/// Shared builder setters for [`Button`] and [`IconButton`] backed by `self.common: ActionCommon`.
macro_rules! action_button_setters {
    (size_doc: $size_doc:literal, legacy_note: $legacy_note:literal) => {
        #[doc = $size_doc]
        pub fn control_size(mut self, s: ControlSize) -> Self { self.common.size = Size::Control(s); self }
        #[deprecated(note = $legacy_note)]
        #[allow(deprecated)]
        pub fn size(mut self, s: ButtonSize) -> Self { self.common.size = Size::Legacy(s); self }
        pub fn state(mut self, s: State) -> Self { self.common.state = s; self }
        pub fn disabled(mut self, d: bool) -> Self { if d { self.common.state = State::Disabled; } self }
        /// The trigger of a menu or popover (`data-expanded`), open or not: ghost variants hold
        /// the pressed fill while open, and assistive technology reads it as expanded or collapsed.
        pub fn expanded(mut self, on: bool) -> Self { self.common.expanded = Some(on); self }
        /// A toggle, on or not (ARIA `aria-pressed`): ghost variants hold the pressed fill while
        /// on, as an open menu's trigger does, and assistive technology reads it as pressed, never
        /// as expanded. For a tool that stays on, or a mode.
        pub fn pressed(mut self, on: bool) -> Self { self.common.pressed = Some(on); self }
        /// Tooltip text shown after the hover delay (`El::help`), and the accessible description
        /// (or accessible label on an unlabelled [`IconButton`]).
        pub fn help(mut self, text: impl Into<String>) -> Self { self.common.help = Some(text.into()); self }
        /// A shortcut hint appended to the button's tooltip (e.g. `"Lock  ⌘L"`), formatted like
        /// [`MenuItem::shortcut`](crate::MenuItem::shortcut), and read by assistive technology.
        /// Accepts display strings (`"⌘L"`) or accelerator strings (`"cmd+l"`).
        pub fn shortcut(mut self, s: impl Into<String>) -> Self { self.common.shortcut = Some(s.into()); self }
        pub fn on_press<M>(mut self, handler: impl IntoPressHandler<M>) -> Self {
            self.common.acts.press_handler(handler.into_tx_handler());
            self
        }
    };
}

/// A text button: `Button::new("Save").variant(ButtonVariant::Contrast).build(&kit)`.
pub struct Button {
    label: String,
    look: Label,
    variant: ButtonVariant,
    icon: Option<&'static Icon>,
    leading: Option<Slot>,
    trailing: Option<Slot>,
    show_shortcut: bool,
    common: ActionCommon,
}

impl Button {
    pub fn new(label: impl Into<String>) -> Button {
        Button {
            label: label.into(), look: Label::Text, variant: ButtonVariant::Neutral,
            icon: None, leading: None, trailing: None, show_shortcut: false, common: ActionCommon::default(),
        }
    }
    action_button_setters!(
        size_doc: "The button's size, as AppKit's: Regular (24 points tall) unless set.",
        legacy_note: "use `control_size`: Small → Regular, Normal → Large, Large → Large or ExtraLarge"
    );
    builder_setters! {
        [set] variant(v: ButtonVariant) => variant;
        [some] icon(i: &'static Icon) => icon;
        /// Render the shortcut set with [`Button::shortcut`] inline beside a plain text label,
        /// formatted like [`MenuItem::shortcut`](crate::MenuItem::shortcut) in the label's font at
        /// 60% of the label ink's alpha. Off by default. Applies only to plain text labels (not
        /// [`Button::rolling`] or [`Button::label_with`]) and omits the inline text when no
        /// non-empty shortcut is set. The inline text is hidden from assistive technology because
        /// the button already exposes the shortcut through its shortcut hint.
        ///
        /// ```
        /// # use rune_kit_core::{Button, Kit};
        /// # let k = Kit::neutral(true);
        /// # let _ =
        /// Button::new("Save").shortcut("cmd+s").show_shortcut().build(&k)
        /// # ;
        /// ```
        [flag] show_shortcut() => show_shortcut;
    }
    /// Custom leading element placed before the label (e.g. a rasterized icon, brand logo, or
    /// colour swatch). Keeps its own colours (use [`Self::leading_with`] to tint with the
    /// button's resolved icon colour). Hidden from assistive technology because [`Button::new`]
    /// supplies the accessible label.
    pub fn leading(mut self, e: El) -> Self { self.leading = Some(Slot::El(e)); self }
    /// Custom leading element built from the button's resolved icon colour (matching
    /// [`Self::icon`] across variants, active `pressed`/`expanded` toggles, and states), laid out
    /// with the button's gap (4 pt for [`ControlSize::Mini`], 6 pt otherwise) and hidden from
    /// assistive technology.
    ///
    /// ```
    /// # use rune::{Pixels, el};
    /// # use rune_kit_core::{Button, ButtonVariant, Kit};
    /// # let k = Kit::neutral(true);
    /// let mask = Pixels::from_rgba(2, 2, vec![255; 16]);
    /// let _button = Button::new("Save")
    ///     .leading_with(move |color| el().size(14.0, 14.0).pixels(&mask).pixels_tint(color))
    ///     .variant(ButtonVariant::Contrast)
    ///     .build(&k);
    /// ```
    pub fn leading_with(mut self, f: impl FnMut(Color) -> El + 'static) -> Self { self.leading = Some(Slot::With(Box::new(f))); self }
    /// Custom trailing element placed after the label (e.g. a disclosure chevron, badge, or
    /// counter). Keeps its own colours (use [`Self::trailing_with`] to tint with the button's
    /// resolved icon colour) and is hidden from assistive technology.
    pub fn trailing(mut self, e: El) -> Self { self.trailing = Some(Slot::El(e)); self }
    /// Custom trailing element built from the button's resolved icon colour (matching
    /// [`Self::icon`] across variants, active `pressed`/`expanded` toggles, and states), laid out
    /// with the button's gap (4 pt for [`ControlSize::Mini`], 6 pt otherwise) and hidden from
    /// assistive technology.
    pub fn trailing_with(mut self, f: impl FnMut(Color) -> El + 'static) -> Self { self.trailing = Some(Slot::With(Box::new(f))); self }
    /// Draw the label as a [`RollingText`](crate::RollingText) keyed `key`: when the text
    /// changes ("Import 3 items" → "Importing…") only the changed characters roll, and the
    /// button's width springs with the label on its spring. `key` must be unique in the window
    /// and stay the same between builds. The accessible label is still the text.
    pub fn rolling(mut self, key: impl Into<String>) -> Self { self.look = Label::Rolling(key.into()); self }
    /// Draw the label with `f`, given the font and ink colour the button would set its text
    /// in: a label with styled spans, a count, or any element. The text given to
    /// [`Button::new`] stays the accessible label.
    ///
    /// ```
    /// # use rune::{row, text};
    /// # use rune_kit_core::{Badge, Button, Kit};
    /// # let k = Kit::neutral(true);
    /// let badge = Badge::new("3").build(&k);
    /// # let _ =
    /// Button::new("Import 3 items")
    ///     .label_with(move |font, ink| row().gap(4.0).child(text("Import").font(font).color(ink))
    ///         .child(badge))
    ///     .build(&k)
    /// # ;
    /// ```
    pub fn label_with(mut self, f: impl FnOnce(TextStyle, Color) -> El + 'static) -> Self { self.look = Label::Custom(Box::new(f)); self }

    pub fn build(self, k: &Kit) -> El {
        #[allow(deprecated)]
        let (h, px, radius, icon_size, gap, control) = match self.common.size {
            Size::Legacy(ButtonSize::Small) => (k.text_size(24.0), 9.0, k.radius.sm, k.text_size(16.0), 6.0, None),
            Size::Legacy(ButtonSize::Normal) => (k.text_size(28.0), 11.0, k.radius.md, k.text_size(16.0), 6.0, None),
            Size::Legacy(ButtonSize::Large) => (k.text_size(32.0), 15.0, k.radius.md, k.text_size(16.0), 6.0, None),
            Size::Control(c) => {
                let m = k.button_metrics(c);
                (m.height, m.padding_x, m.radius, m.icon, if c == ControlSize::Mini { 4.0 } else { 6.0 }, Some(c))
            }
        };
        let mut s = ButtonSkin::for_variant(k, self.variant);
        let ghostly = matches!(self.variant, ButtonVariant::Ghost | ButtonVariant::GhostMuted | ButtonVariant::GhostFaint);
        if self.common.is_active() && ghostly && self.common.state != State::Disabled {
            s.fill = s.pressed;
            if self.variant == ButtonVariant::GhostMuted {
                (s.ink, s.icon) = (k.c.text_base, k.c.icon_base);
            }
        }
        let mut font = if self.variant == ButtonVariant::GhostMuted { k.ty.ui } else { k.ty.ui_medium };
        // AppKit sets small buttons in 11 points and mini ones in 9.
        let small = if self.variant == ButtonVariant::GhostMuted { k.ty.small } else { k.ty.small_medium };
        match control {
            Some(ControlSize::Small) => font = small,
            Some(ControlSize::Mini) => font = TextStyle { size: k.text_size(9.0), ..small },
            _ => {}
        }
        let (ink, icon_c, disabled_alpha) = (s.ink, s.icon, s.disabled_opacity);
        let interactive = self.variant != ButtonVariant::Loading;
        let enabled = self.common.state != State::Disabled && interactive;
        let mut e = s.paint(k, row().h(h).px(px).gap(gap).center().radius(radius), self.common.state, interactive);
        // The label says what the icon and text inside show: they stay out of the tree.
        let rolling = matches!(self.look, Label::Rolling(_));
        if let Some(lead) = self.leading {
            e = e.child(lead.build(icon_c, rolling));
        }
        if let Some(i) = self.icon {
            let mut ic = icon(i, icon_size).key("icon").color(icon_c).a11y_hidden();
            if rolling { ic = ic.width_leads(); }
            e = e.child(ic);
        }
        let formatted_shortcut = self.common.shortcut.as_deref().map(format_shortcut).filter(|s| !s.is_empty());
        let (mut e, a11y_label) = match self.look {
            Label::Text => {
                let a11y_label = self.label.clone();
                let mut e = e.child(text(self.label).key("label").font(font).color(ink).a11y_hidden());
                if self.show_shortcut
                    && let Some(sc) = &formatted_shortcut
                {
                    e = e.child(text(sc.clone()).key("shortcut").font(font).color(ink.alpha(ink.a * 0.6)).dir(rune::Direction::Ltr).a11y_hidden());
                }
                (e, a11y_label)
            }
            // The button's edges spring on the label's own curve, so the padding holds while
            // the label grows or shrinks.
            Label::Rolling(key) => {
                let a11y_label = self.label.clone();
                let e = e.motion(RollingText::SPRING).width_leads()
                    .child(RollingText::new(key, self.label).font(font).color(ink).build(k).a11y_hidden());
                (e, a11y_label)
            }
            Label::Custom(f) => (e.child(f(font, ink).a11y_hidden()), self.label),
        };
        if let Some(trail) = self.trailing {
            e = e.child(trail.build(icon_c, rolling));
        }
        self.common.finish_with_shortcut(k, e, Some(a11y_label), enabled, disabled_alpha, formatted_shortcut)
    }
}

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
        let live_inactive = state == State::Rest && !active;
        let danger_live = self.variant == IconButtonVariant::GhostDanger && live_inactive;
        let muted_live = self.variant == IconButtonVariant::GhostMuted && live_inactive && has_hover_fill;
        let icon_hover_ink = match self.glyph {
            IconGlyph::Icon(_) if danger_live => Some(k.c.danger.fg),
            IconGlyph::Icon(_) if muted_live && ink != k.c.icon_base => Some(k.c.icon_base),
            _ => None,
        };
        let danger_custom_live = danger_live && ink != k.c.danger.fg && matches!(self.glyph, IconGlyph::ElWith(_));
        let mut e = s.paint(k, row().size(side, side).center().radius(radius), state, true);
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

#[cfg(test)]
#[path = "actions_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "actions_parity_tests.rs"]
mod parity_tests;

#[cfg(test)]
#[path = "actions_ghost_hover_tests.rs"]
mod ghost_hover_tests;

#[cfg(test)]
#[path = "actions_slot_tests.rs"]
mod slot_tests;