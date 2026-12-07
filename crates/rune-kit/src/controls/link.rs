//! Standalone inline [`Link`] control (`role("link")`, pointer cursor, accent ink,
//! underline-on-hover, focus ring, optional icons, `href` / `on_press` / `on_press_tx`).

use rune::{Color, Cursor, El, Icon, Span, TextStyle, Tx, el, icon, row, text};

use crate::{Acts, ControlSize, Kit, State, nonblank};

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

/// A standalone inline link control: `Link::new("See all").trailing_icon(&glyphs::ARROW_RIGHT).build(&kit)`.
///
/// Renders `role("link")` with [`Cursor::Pointer`], accent ink, underline on hover/focus, and
/// keyboard activation on Enter and Space. Set [`Self::href`] to open a URL and emit a real
/// `<a href>` in the web mirror, or attach [`Self::on_press`] / [`Self::on_press_tx`] for in-app
/// navigation (attaching both keeps the URL metadata while running the press handler).
///
/// ```
/// # use rune_kit::{Kit, Link, glyphs};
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
    truncate: bool,
    state: State,
    acts: Acts,
}

impl Link {
    /// Creates an enabled accent link with `label` as both its visible text and accessible name.
    pub fn new(label: impl Into<String>) -> Link {
        Link {
            label: label.into(),
            variant: LinkVariant::Accent,
            underline: LinkUnderline::Hover,
            size: ControlSize::Regular,
            font: None,
            color: None,
            leading: None,
            trailing: None,
            href: None,
            help: None,
            truncate: false,
            state: State::Rest,
            acts: Acts::default(),
        }
    }

    /// Sets the link's ink tone ([`LinkVariant::Accent`] by default).
    pub fn variant(mut self, v: LinkVariant) -> Self {
        self.variant = v;
        self
    }

    /// Controls when the underline is drawn ([`LinkUnderline::Hover`] by default).
    pub fn underline(mut self, u: LinkUnderline) -> Self {
        self.underline = u;
        self
    }

    /// Sets the link's text and icon scale ([`ControlSize::Regular`] by default).
    pub fn control_size(mut self, s: ControlSize) -> Self {
        self.size = s;
        self
    }

    /// Overrides the label's typography (`k.ty.ui` at [`ControlSize::Regular`] by default).
    pub fn font(mut self, style: TextStyle) -> Self {
        self.font = Some(style);
        self
    }

    /// Overrides both text and icon ink with `c`.
    pub fn color(mut self, c: Color) -> Self {
        self.color = Some(c);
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

    /// Sets a destination URL via [`El::href`]: pressing opens the URL unless [`Self::on_press`]
    /// or [`Self::on_press_tx`] overrides the press handler, and the web mirror exposes `<a href>`.
    pub fn href(mut self, url: impl Into<String>) -> Self {
        self.href = Some(url.into());
        self
    }

    /// Tooltip text shown after the hover delay (`El::help`), and the accessible description.
    pub fn help(mut self, text: impl Into<String>) -> Self {
        self.help = Some(text.into());
        self
    }

    /// Truncates the label with an ellipsis when constrained horizontally.
    pub fn truncate(mut self) -> Self {
        self.truncate = true;
        self
    }

    crate::controls::state_setters!();

    /// Attaches a state-typed press handler (dropped when disabled).
    pub fn on_press<S: 'static>(mut self, f: impl Fn(&mut S) + 'static) -> Self {
        self.acts.press(f);
        self
    }

    /// Attaches a state-typed press handler receiving [`Tx`] (dropped when disabled).
    pub fn on_press_tx<S: 'static>(mut self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.acts.press_tx(f);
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
        let (rest_ink, rest_icon, hover_ink, hover_icon) = if let Some(custom) = self.color {
            (custom, custom, None, None)
        } else {
            match self.variant {
                LinkVariant::Accent => (k.role_color(crate::TextRole::Link), k.roles.link.unwrap_or(k.c.icon_accent), None, None),
                LinkVariant::Neutral => (k.c.text_base, k.c.icon_base, None, None),
                LinkVariant::Muted => (k.c.text_muted, k.c.icon_muted, Some(k.c.text_base), Some(k.c.icon_base)),
                LinkVariant::Danger => (k.c.danger.fg, k.c.danger.icon, None, None),
            }
        };

        let enabled = self.state != State::Disabled;
        let live = self.state == State::Rest && enabled;
        let forced_active = matches!(self.state, State::Hover | State::Pressed | State::Focus);
        let ink = if forced_active { hover_ink.unwrap_or(rest_ink) } else { rest_ink };
        let icon_ink = if forced_active { hover_icon.unwrap_or(rest_icon) } else { rest_icon };
        let ul_color = hover_ink.unwrap_or(ink);

        let mut e = row().role("link").label(self.label.clone()).center_y().gap(gap).radius(k.radius.xs);
        if self.truncate {
            e = e.shrink().min_w(0.0);
        }
        if let Some(h) = self.help.and_then(nonblank) {
            e = e.help(h.clone()).description(h);
        }
        e = k.focus_ring_state(e.focusable(enabled), 2.0, 2.0, self.state == State::Focus && enabled);
        if enabled {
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

        let mut label_el = text(self.label.clone()).key("label").font(font).color(ink);
        if self.underline == LinkUnderline::Always && !self.label.is_empty() {
            label_el = label_el.spans([Span::new(0, self.label.len()).underline(ink)]);
        }
        if live && let Some(hi) = hover_ink {
            label_el = label_el.group_color(hi);
        }
        if self.truncate {
            label_el = label_el.truncate();
        }

        let mut label_wrap = el().key("label-wrap").a11y_hidden().child(label_el);
        if self.truncate {
            label_wrap = label_wrap.shrink().min_w(0.0);
        }
        if self.underline == LinkUnderline::Hover && !self.label.is_empty() && enabled {
            let ul_bottom = ((font.line_height - font.size) * 0.5 - 1.0).max(0.0);
            let mut ul = el()
                .key("underline")
                .pin(Some(0.0), None, Some(0.0), Some(ul_bottom))
                .h(1.0)
                .fill(ul_color)
                .a11y_hidden();
            if live {
                ul = ul.group_opacity(0.0, 1.0);
            }
            label_wrap = label_wrap.child(ul);
        }
        e = e.child(label_wrap);

        if let Some(trailing) = self.trailing {
            e = e.child(build_slot(trailing, "trailing"));
        }

        e = k.disabled_dim(e, !enabled);
        self.acts.apply(e.disabled(!enabled), enabled)
    }
}
