//! Standalone inline [`Link`] control (`role("link")`, pointer cursor, accent ink,
//! underline-on-hover, focus ring, optional icons, `href` / `on_press`).

use rune::{Color, Cursor, El, Icon, IntoPressHandler, Span, TextStyle, el, icon, row, text};

use crate::{Acts, ControlSize, Kit, State, TextRole, nonblank, overlays::combobox::builder_setters};

/// Visual tone of a standalone [`Link`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum LinkVariant {
    /// Accent ink (`k.c.text_accent` / `k.c.icon_accent`).
    #[default]
    Accent,
    /// Primary text ink (`k.c.text_base` / `k.c.icon_base`).
    Neutral,
    /// Secondary text ink (`k.c.text_muted` / `k.c.icon_muted`), brightening to `text_base` on hover.
    Muted,
    /// Danger ink (`k.c.danger.fg` / `k.c.danger.icon`).
    Danger,
}

/// When a [`Link`] draws its underline.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum LinkUnderline {
    /// Draw the underline while hovered, pressed, or focused.
    #[default]
    Hover,
    /// Always draw the underline.
    Always,
    /// Never draw an underline.
    None,
}

enum Slot {
    Icon(&'static Icon),
    Custom(El),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
enum LabelFlow {
    #[default]
    SingleLine,
    Truncate,
    Wrap,
    WrapAnywhere,
}

/// A standalone inline link control: `Link::new("See all").trailing_icon(&glyphs::ARROW_RIGHT).build(&kit)`.
///
/// Renders `role("link")` with [`Cursor::Pointer`], accent ink, underline on hover/focus, and
/// keyboard activation on Enter and Space. Set [`Self::href`] to open a URL and emit a real
/// `<a href>` in the web mirror, or attach [`Self::on_press`] for in-app
/// navigation (attaching both keeps the URL metadata while running the press handler).
///
/// ```
/// # use rune_kit_core::{Kit, Link, glyphs};
/// # let k = Kit::neutral(true);
/// # let _ =
/// Link::new("See all")
///     .trailing_icon(&glyphs::ARROW_RIGHT)
///     .href("https://example.com/all")
///     .build(&k)
/// # ;
/// ```
pub struct Link {
    label: String,
    variant: LinkVariant,
    underline: LinkUnderline,
    size: ControlSize,
    font: Option<TextStyle>,
    color: Option<Color>,
    leading: Option<Slot>,
    trailing: Option<Slot>,
    href: Option<String>,
    help: Option<String>,
    flow: LabelFlow,
    label_el: Option<Box<dyn FnOnce(TextStyle, Color) -> El>>,
    a11y_label: Option<String>,
    state: State,
    aria_disabled: bool,
    acts: Acts,
}

impl Link {
    /// Creates an enabled accent link with `label` as both its visible text and accessible name.
    #[inline]
    pub fn new(label: impl Into<String>) -> Link {
        Self::new_inner(label.into())
    }

    fn new_inner(label: String) -> Link {
        Link {
            label,
            variant: LinkVariant::Accent,
            underline: LinkUnderline::Hover,
            size: ControlSize::Regular,
            font: None,
            color: None,
            leading: None,
            trailing: None,
            href: None,
            help: None,
            flow: LabelFlow::default(),
            label_el: None,
            a11y_label: None,
            state: State::Rest,
            aria_disabled: false,
            acts: Acts::default(),
        }
    }

    builder_setters! {
        /// Sets the link's ink tone ([`LinkVariant::Accent`] by default).
        [set] variant(v: LinkVariant) => variant;
        /// Controls when the underline is drawn ([`LinkUnderline::Hover`] by default).
        [set] underline(u: LinkUnderline) => underline;
        /// Sets the link's text and icon scale ([`ControlSize::Regular`] by default).
        [set] control_size(s: ControlSize) => size;
        /// Overrides the label's typography (`k.ty.ui` at [`ControlSize::Regular`] by default).
        [some] font(style: TextStyle) => font;
        /// Overrides both text and icon ink with `c`.
        [some] color(c: Color) => color;
        /// Sets a destination URL via [`El::href`]: pressing opens the URL unless [`Self::on_press`]
        /// overrides the press handler, and the web mirror exposes `<a href>`.
        [some_into] href(url: impl Into<String>) => href;
        /// Tooltip text shown after the hover delay (`El::help`), and the accessible description.
        [some_into] help(text: impl Into<String>) => help;
        /// Overrides the accessible name exposed to assistive technology (defaults to the label
        /// passed to [`Self::new`]).
        [some_into] a11y_label(label: impl Into<String>) => a11y_label;
        /// Marks the link `aria-disabled` while keeping it keyboard-focusable with its focus ring
        /// and tooltip discovery (WAI-ARIA focusable disabled pattern). Applies disabled dimming
        /// and suppresses pointer cursor, hover underline, `href`, and press handlers.
        [set] aria_disabled(disabled: bool) => aria_disabled;
    }

    /// Truncates the label with an ellipsis when constrained horizontally.
    pub fn truncate(mut self) -> Self {
        self.flow = LabelFlow::Truncate;
        self
    }

    /// Wraps the label at word boundaries when constrained horizontally.
    pub fn wrap(mut self) -> Self {
        self.flow = LabelFlow::Wrap;
        self
    }

    /// Wraps the label at word boundaries and breaks long unbroken tokens (such as URLs or file
    /// paths) anywhere when constrained horizontally.
    pub fn wrap_anywhere(mut self) -> Self {
        self.flow = LabelFlow::WrapAnywhere;
        self
    }

    /// Replaces the built-in text label with a custom element built from the link's resolved
    /// typography and text ink.
    ///
    /// The returned element is marked [`El::inert`] and [`El::a11y_hidden`] so custom content
    /// cannot introduce hidden focus stops or intercept pointer input, and assistive technology
    /// reads only the link's accessible name (see [`Self::a11y_label`]) without duplicating child
    /// text.
    pub fn label_with(mut self, f: impl FnOnce(TextStyle, Color) -> El + 'static) -> Self {
        self.label_el = Some(Box::new(f));
        self
    }

    /// Places a leading vector icon before the label, tinted with the link's icon ink.
    pub fn leading_icon(mut self, i: &'static Icon) -> Self {
        self.leading = Some(Slot::Icon(i));
        self
    }

    /// Places a trailing vector icon after the label, tinted with the link's icon ink.
    pub fn trailing_icon(mut self, i: &'static Icon) -> Self {
        self.trailing = Some(Slot::Icon(i));
        self
    }

    /// Places an arbitrary leading element before the label.
    pub fn leading(mut self, e: El) -> Self {
        self.leading = Some(Slot::Custom(e));
        self
    }

    /// Places an arbitrary trailing element after the label.
    pub fn trailing(mut self, e: El) -> Self {
        self.trailing = Some(Slot::Custom(e));
        self
    }

    crate::controls::state_setters!();

    /// Attaches a press handler accepting any [`IntoPressHandler`] (dropped when disabled).
    pub fn on_press<M>(mut self, handler: impl IntoPressHandler<M>) -> Self {
        self.acts.press_handler(handler.into_tx_handler());
        self
    }

    /// Builds the link element. The root is unkeyed; key the result (`.build(k).key(id)`) when
    /// siblings can reorder or when referencing it by key.
    pub fn build(self, k: &Kit) -> El {
        let (default_font, icon_size, gap) = match self.size {
            ControlSize::Mini => (TextStyle { size: 9.0, ..k.ty.small }, 10.0, 3.0),
            ControlSize::Small => (k.ty.small, 12.0, 4.0),
            ControlSize::Regular => (k.ty.ui, 14.0, 4.0),
            ControlSize::Large => (k.ty.body, 15.0, 5.0),
            ControlSize::ExtraLarge => (k.ty.body_medium, 16.0, 6.0),
        };
        let font = self.font.unwrap_or(default_font);
        let (rest_ink, rest_icon, hover_ink, hover_icon) = match (self.color, self.variant) {
            (Some(custom), _) => (custom, custom, None, None),
            (_, LinkVariant::Accent) => {
                (k.role_color(TextRole::Link), k.roles.link.unwrap_or(k.c.icon_accent), None, None)
            }
            (_, LinkVariant::Neutral) => (k.c.text_base, k.c.icon_base, None, None),
            (_, LinkVariant::Muted) => (k.c.text_muted, k.c.icon_muted, Some(k.c.text_base), Some(k.c.icon_base)),
            (_, LinkVariant::Danger) => (k.c.danger.fg, k.c.danger.icon, None, None),
        };

        let hard_disabled = self.state == State::Disabled;
        let focusable = !hard_disabled;
        let interactive = !hard_disabled && !self.aria_disabled;
        let live = self.state == State::Rest && interactive;
        let forced_active = interactive && matches!(self.state, State::Hover | State::Pressed | State::Focus);
        let ink = if forced_active { hover_ink.unwrap_or(rest_ink) } else { rest_ink };
        let icon_ink = if forced_active { hover_icon.unwrap_or(rest_icon) } else { rest_icon };
        let ul_color = hover_ink.unwrap_or(ink);

        let a11y_name = self.a11y_label.unwrap_or_else(|| self.label.clone());
        let wrapped = matches!(self.flow, LabelFlow::Wrap | LabelFlow::WrapAnywhere);

        let mut e = row().role("link").label(a11y_name).center_y().gap(gap).radius(k.radius.xs);
        if wrapped || self.label_el.is_some() {
            e = e.shrink().min_w(0.0).max_w_full();
        } else if self.flow == LabelFlow::Truncate {
            e = e.shrink().min_w(0.0);
        }
        if let Some(h) = self.help.and_then(nonblank) {
            e = e.help(h.clone()).description(h);
        }
        let fr = k.focus_ring_metrics();
        e = k.focus_ring_state(e.focusable(focusable), fr.width, fr.offset, self.state == State::Focus && focusable);
        if interactive {
            e = e.press_on_return().cursor(Cursor::Pointer);
            e = k.apply_interaction_motion(e);
            if live {
                e = e.hover_group().press_brightness(0.85);
            } else if self.state == State::Pressed {
                e = e.brightness(0.85);
            }
            if let Some(url) = self.href.and_then(nonblank) {
                e = e.href(url);
            }
        }

        let build_slot = |slot: Slot, key: &'static str| match slot {
            Slot::Icon(i) => {
                let mut ic = icon(i, icon_size).key(key).color(icon_ink).a11y_hidden();
                if live && let Some(hi) = hover_icon {
                    ic = ic.group_color(hi);
                }
                ic
            }
            Slot::Custom(custom) => row().key(key).center_y().a11y_hidden().child(custom),
        };

        if let Some(leading) = self.leading {
            e = e.child(build_slot(leading, "leading"));
        }

        if let Some(build_label) = self.label_el {
            e = e.child(build_label(font, ink).inert().a11y_hidden());
        } else {
            let mut label_el = text(self.label.clone()).key("label").font(font).color(ink);
            if self.underline == LinkUnderline::Always && !self.label.is_empty() {
                label_el = label_el.spans([Span::new(0, self.label.len()).underline(ink)]);
            }
            if live && let Some(hi) = hover_ink {
                label_el = label_el.group_color(hi);
            }
            label_el = match self.flow {
                LabelFlow::SingleLine => label_el,
                LabelFlow::Truncate => label_el.truncate(),
                LabelFlow::Wrap => label_el.wrap().shrink().min_w(0.0),
                LabelFlow::WrapAnywhere => label_el.wrap_anywhere().shrink().min_w(0.0),
            };

            let mut label_wrap = el().key("label-wrap").a11y_hidden().child(label_el);
            if self.flow != LabelFlow::SingleLine {
                label_wrap = label_wrap.shrink().min_w(0.0);
            }
            if self.underline == LinkUnderline::Hover && !self.label.is_empty() && interactive {
                let mut ul = if wrapped {
                    let ul = text(self.label.clone())
                        .key("underline")
                        .font(font)
                        .color(Color::TRANSPARENT)
                        .text_decoration(rune::TextDecoration::underline(0..self.label.len()).color(ul_color))
                        .pin(Some(0.0), Some(0.0), Some(0.0), None)
                        .inert()
                        .a11y_hidden();
                    match self.flow {
                        LabelFlow::Wrap => ul.wrap(),
                        LabelFlow::WrapAnywhere => ul.wrap_anywhere(),
                        LabelFlow::SingleLine | LabelFlow::Truncate => ul,
                    }
                } else {
                    let ul_bottom = ((font.line_height - font.size) * 0.5 - 1.0).max(0.0);
                    el()
                        .key("underline")
                        .pin(Some(0.0), None, Some(0.0), Some(ul_bottom))
                        .h(1.0)
                        .fill(ul_color)
                        .a11y_hidden()
                };
                if live {
                    ul = ul.group_opacity(0.0, 1.0);
                }
                label_wrap = label_wrap.child(ul);
            }
            e = e.child(label_wrap);
        }

        if let Some(trailing) = self.trailing {
            e = e.child(build_slot(trailing, "trailing"));
        }

        e = k.disabled_dim(e, !interactive);
        e = if hard_disabled {
            e.disabled(true)
        } else if self.aria_disabled {
            e.aria_disabled(true)
        } else {
            e.disabled(false)
        };
        self.acts.apply(e, interactive)
    }
}

#[cfg(test)]
#[path = "link_tests.rs"]
mod tests;
