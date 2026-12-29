//! Button and IconButton (`@opencode/ui` actions/button, actions/icon-button).

use rune::{Color, El, Icon, IntoPressHandler, TextStyle, icon, row, text};

use crate::overlays::combobox::builder_setters;
use crate::{Acts, ControlSize, Kit, RollingText, State, headless};

mod skin;

pub(crate) use skin::BorrowedButtonSkin;
pub use skin::{ButtonSkin, ButtonVariant};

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

/// Custom surface skin for a [`Button`] or [`IconButton`]: either a fixed [`ButtonSkin`]
/// replacing the variant's tokens, or a closure transforming the variant's resolved
/// [`ButtonSkin`].
enum SkinOverride {
    Fixed(ButtonSkin),
    With(Box<dyn FnOnce(ButtonSkin) -> ButtonSkin>),
}

/// Shared sizing, state, ARIA, tooltip, shortcut, skin, and press-handler fields for [`Button`]
/// and [`IconButton`], delegating accessibility and activation to [`headless::Toggle`] (for plain
/// toggle buttons) and [`headless::Button`]. Styled buttons default `press_on_return(false)` so
/// `Return` stays routed to `El::default_button` unless the window opts into `Cx::press_on_return`,
/// the builder sets `.press_on_return(true)`, or the caller chains `.press_on_return()`.
struct ActionCommon {
    size: Size,
    state: State,
    aria_disabled: bool,
    aria_disabled_pressable: bool,
    press_on_return: bool,
    expanded: Option<bool>,
    pressed: Option<bool>,
    help: Option<String>,
    shortcut: Option<String>,
    skin: Option<SkinOverride>,
    acts: Acts,
}

impl Default for ActionCommon {
    fn default() -> Self {
        Self {
            size: Size::Control(ControlSize::Regular),
            state: State::Rest,
            aria_disabled: false,
            aria_disabled_pressable: false,
            press_on_return: false,
            expanded: None,
            pressed: None,
            help: None,
            shortcut: None,
            skin: None,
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
        let Self { state, aria_disabled, aria_disabled_pressable, press_on_return, expanded, pressed, help, shortcut, acts, .. } = self;
        let has_help = if let Some(t) = compose_help_with_shortcut(help.as_deref(), label.as_deref(), formatted_shortcut) {
            e = e.help(t);
            true
        } else {
            false
        };
        e = k.disabled_dim_alpha(e, state == State::Disabled || aria_disabled, disabled_alpha);
        // A help text that names an unlabelled icon button isn't read twice as its description.
        // Leave `description` unset when no tooltip is attached so `El::described_by` still resolves.
        let (a11y_label, description) = match label {
            Some(lbl) => (Some(lbl), help),
            None => (help, None),
        };
        if !aria_disabled
            && let (Some(on), None, None) = (pressed, expanded, shortcut.as_deref())
        {
            let mut toggle = headless::Toggle::new(on, e)
                .disabled(!enabled)
                .press_on_return(press_on_return)
                .with_acts(acts);
            if let Some(desc) = description {
                toggle = toggle.description(desc);
            } else if has_help {
                toggle = toggle.description("");
            }
            if let Some(label) = a11y_label {
                toggle = toggle.label(label);
            }
            return toggle.build();
        }
        let mut btn = headless::Button::new(e)
            .disabled(!enabled)
            .aria_disabled(aria_disabled)
            .aria_disabled_pressable(aria_disabled_pressable)
            .press_on_return(press_on_return)
            .with_acts(acts);
        if let Some(desc) = description {
            btn = btn.description(desc);
        } else if has_help {
            btn = btn.description("");
        }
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
        /// Marks the button `aria-disabled` while keeping it keyboard-focusable and preserving
        /// tooltip discovery (WAI-ARIA focusable disabled pattern). Applies disabled visual
        /// styling and drops press handlers unless [`Self::aria_disabled_pressable`] opts them in.
        pub fn aria_disabled(mut self, d: bool) -> Self { self.common.aria_disabled = d; self }
        /// Opts an [`Self::aria_disabled`] button into delivering [`Self::on_press`] events while
        /// keeping disabled dimming, `aria-disabled="true"` semantics, and suppressed hover/press
        /// paint tracks. Has no effect when hard-disabled via [`Self::disabled`].
        pub fn aria_disabled_pressable(mut self, pressable: bool) -> Self {
            self.common.aria_disabled_pressable = pressable;
            self
        }
        /// Whether `Enter` activates this button while focused in addition to `Space` (default
        /// `false`, so `Return` stays routed to `El::default_button` unless the window opts into
        /// `Cx::press_on_return` or this is set to `true`).
        pub fn press_on_return(mut self, enabled: bool) -> Self { self.common.press_on_return = enabled; self }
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
        /// Replaces the button's variant colours (fill, hover/press overlays, sheen, shadows,
        /// inset ring, label/icon ink, and disabled opacity) with `skin` while keeping the kit's
        /// sizing, padding, corner radius, typography, focus ring, and state handling. Replaces
        /// any prior [`Self::skin`] or [`Self::skin_with`] override.
        pub fn skin(mut self, skin: ButtonSkin) -> Self {
            self.common.skin = Some(SkinOverride::Fixed(skin));
            self
        }
        /// Customizes the button's resolved variant [`ButtonSkin`] via `f` at build time while
        /// keeping the kit's sizing, padding, corner radius, typography, focus ring, and state
        /// handling. Replaces any prior [`Self::skin`] or [`Self::skin_with`] override.
        pub fn skin_with(mut self, f: impl FnOnce(ButtonSkin) -> ButtonSkin + 'static) -> Self {
            self.common.skin = Some(SkinOverride::With(Box::new(f)));
            self
        }
        pub fn on_press<M>(mut self, handler: impl IntoPressHandler<M>) -> Self {
            self.common.acts.press_handler(handler.into_tx_handler());
            self
        }
    };
}

// Declared after `action_button_setters!` so the macro is in scope there.
mod icon_button;

pub use icon_button::{IconButton, IconButtonVariant};

/// A text button: `Button::new("Save").variant(ButtonVariant::Contrast).build(&kit)`.
pub struct Button {
    label: String,
    look: Label,
    variant: ButtonVariant,
    icon: Option<&'static Icon>,
    mirror_icon_in_rtl: bool,
    leading: Option<Slot>,
    trailing: Option<Slot>,
    show_shortcut: bool,
    common: ActionCommon,
}

impl Button {
    pub fn new(label: impl Into<String>) -> Button {
        Button {
            label: label.into(), look: Label::Text, variant: ButtonVariant::Neutral,
            icon: None, mirror_icon_in_rtl: false, leading: None, trailing: None, show_shortcut: false, common: ActionCommon::default(),
        }
    }
    action_button_setters!(
        size_doc: "The button's size, as AppKit's: Regular (24 points tall) unless set.",
        legacy_note: "use `control_size`: Small → Regular, Normal → Large, Large → Large or ExtraLarge"
    );
    builder_setters! {
        [set] variant(v: ButtonVariant) => variant;
        [some] icon(i: &'static Icon) => icon;
        /// Horizontally mirrors the [`Self::icon`] glyph in right-to-left (`Direction::Rtl`)
        /// layouts via [`El::mirror_in_rtl`](rune::El::mirror_in_rtl) (default `false`), for
        /// directional glyphs such as back/forward arrows or chevrons.
        [set] mirror_icon_in_rtl(on: bool) => mirror_icon_in_rtl;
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

    pub fn build(mut self, k: &Kit) -> El {
        #[allow(deprecated)]
        let (h, px, radius, icon_size, gap, control) = match self.common.size {
            Size::Legacy(ButtonSize::Small) => (k.touch_floor(k.text_size(24.0)), 9.0, k.radius.sm, k.text_size(16.0), 6.0, None),
            Size::Legacy(ButtonSize::Normal) => (k.touch_floor(k.text_size(28.0)), 11.0, k.radius.md, k.text_size(16.0), 6.0, None),
            Size::Legacy(ButtonSize::Large) => (k.touch_floor(k.text_size(32.0)), 15.0, k.radius.md, k.text_size(16.0), 6.0, None),
            Size::Control(c) => {
                let m = k.button_metrics(c);
                (m.height, m.padding_x, m.radius, m.icon, if c == ControlSize::Mini { 4.0 } else { 6.0 }, Some(c))
            }
        };
        let ghostly = matches!(
            self.variant,
            ButtonVariant::Ghost | ButtonVariant::GhostMuted | ButtonVariant::GhostFaint
        );
        let ghost_active = self.common.is_active()
            && ghostly
            && self.common.state != State::Disabled
            && !self.common.aria_disabled;
        let mut font = if self.variant == ButtonVariant::GhostMuted { k.ty.ui } else { k.ty.ui_medium };
        // AppKit sets small buttons in 11 points and mini ones in 9.
        let small = if self.variant == ButtonVariant::GhostMuted { k.ty.small } else { k.ty.small_medium };
        match control {
            Some(ControlSize::Small) => font = small,
            Some(ControlSize::Mini) => font = TextStyle { size: k.text_size(9.0), ..small },
            _ => {}
        }
        let interactive = self.variant != ButtonVariant::Loading;
        let enabled = self.common.state != State::Disabled && interactive;
        let paint_interactive = interactive && (!self.common.aria_disabled || self.common.state == State::Focus);
        let mut base = row().h(h).px(px).gap(gap).center().radius(radius);
        if k.touch_controls() {
            base = base.min_w(crate::tokens::metrics::TOUCH_TARGET_MIN);
        }
        let (mut e, ink, mut icon_c, disabled_alpha, skin_icon_hover, skin_icon_pressed) = match self.common.skin.take() {
            None => {
                let mut s = BorrowedButtonSkin::for_variant(k, self.variant);
                if ghost_active {
                    s.fill = s.pressed;
                    if self.variant == ButtonVariant::GhostMuted {
                        (s.ink, s.icon) = (k.c.text_base, k.c.icon_base);
                    }
                }
                let el = s.paint(k, base, self.common.state, paint_interactive);
                (el, s.ink, s.icon, s.disabled_opacity, None, None)
            }
            Some(SkinOverride::Fixed(mut custom)) => {
                if ghost_active {
                    custom.fill = custom.pressed;
                }
                let el = custom.paint(k, base, self.common.state, paint_interactive);
                (el, custom.ink, custom.icon, custom.disabled_opacity, custom.icon_hover, custom.icon_pressed)
            }
            Some(SkinOverride::With(f)) => {
                let mut s = BorrowedButtonSkin::for_variant(k, self.variant);
                if ghost_active {
                    s.fill = s.pressed;
                    if self.variant == ButtonVariant::GhostMuted {
                        (s.ink, s.icon) = (k.c.text_base, k.c.icon_base);
                    }
                }
                let s = f(s.into_owned());
                let el = s.paint(k, base, self.common.state, paint_interactive);
                (el, s.ink, s.icon, s.disabled_opacity, s.icon_hover, s.icon_pressed)
            }
        };
        if !ghost_active {
            if self.common.state == State::Hover && let Some(c) = skin_icon_hover {
                icon_c = c;
            } else if self.common.state == State::Pressed && let Some(c) = skin_icon_pressed.or(skin_icon_hover) {
                icon_c = c;
            }
        }
        let live_icon_hover = (self.common.state == State::Rest && interactive && !self.common.aria_disabled && !self.common.is_active())
            .then(|| skin_icon_hover.filter(|&c| c != icon_c))
            .flatten();
        if self.icon.is_some() && live_icon_hover.is_some() {
            e = e.hover_group_pointer();
        }
        // The label says what the icon and text inside show: they stay out of the tree.
        let rolling = matches!(self.look, Label::Rolling(_));
        if let Some(lead) = self.leading {
            e = e.child(lead.build(icon_c, rolling));
        }
        if let Some(i) = self.icon {
            let mut ic = icon(i, icon_size).key("icon").color(icon_c).a11y_hidden();
            if let Some(hi) = live_icon_hover { ic = ic.group_color(hi); }
            if self.mirror_icon_in_rtl { ic = ic.mirror_in_rtl(); }
            if rolling { ic = ic.width_leads(); }
            e = e.child(ic);
        }
        let formatted_shortcut = self.common.shortcut.as_deref().map(format_shortcut).filter(|s| !s.is_empty());
        let (mut e, a11y_label) = match self.look {
            Label::Text => {
                let mut e = e.child(text(self.label.as_str()).key("label").font(font).color(ink).a11y_hidden());
                if self.show_shortcut
                    && let Some(sc) = &formatted_shortcut
                {
                    e = e.child(text(sc.as_str()).key("shortcut").font(font).color(ink.alpha(ink.a * 0.6)).dir(rune::Direction::Ltr).a11y_hidden());
                }
                (e, self.label)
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

#[cfg(test)]
#[path = "actions_skin_tests.rs"]
mod skin_tests;