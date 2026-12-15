//! Semantic [`Callout`] banner: tinted status fill and border from [`crate::StateColors`],
//! optional leading icon, title, wrapped description, custom body children, actions, and dismiss
//! button.

use rune::{Color, El, Icon, TextStyle, Tx, col, el, icon, row, text};

use crate::{Acts, Kit, glyphs, nonblank};

/// Semantic severity tone of a [`Callout`] banner.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum CalloutVariant {
    /// Informational notice (`k.c.info`).
    #[default]
    Info,
    /// Warning notice (`k.c.warning`).
    Warning,
    /// Error or destructive notice (`k.c.danger`).
    Danger,
    /// Positive confirmation notice (`k.c.success`).
    Success,
    /// Neutral surface notice (`k.c.layer_02`, `k.c.border_base`, `k.c.icon_muted`).
    Neutral,
}

/// Visual framing of a [`Callout`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum CalloutAppearance {
    /// Rounded card framed by a border on all four sides (the default).
    #[default]
    Card,
    /// Full-bleed edge-to-edge banner with square (`0.0`) corners and a bottom divider rule.
    Banner,
}

enum Leading {
    Default,
    Icon(&'static Icon),
    Custom(El),
    Hidden,
}

/// A rounded, tinted semantic banner for info, warning, danger, success, and neutral messages.
///
/// Defaults to `role("note")` so static banners in dialogs and inspectors do not interrupt screen
/// readers on mount; call `.role("alert")` for assertive live error banners or `.role("status")`
/// for polite status updates.
///
/// ```
/// # use rune_kit_core::{Callout, CalloutVariant, Kit};
/// # let k = Kit::neutral(true);
/// # let _ =
/// Callout::new()
///     .variant(CalloutVariant::Warning)
///     .title("Unsaved changes")
///     .description("Save before closing to keep your edits.")
///     .build(&k)
/// # ;
/// ```
pub struct Callout {
    variant: CalloutVariant,
    appearance: CalloutAppearance,
    leading: Leading,
    title: Option<String>,
    description: Option<String>,
    description_font: Option<TextStyle>,
    description_color: Option<Color>,
    wrap_anywhere: bool,
    children: Vec<El>,
    actions: Vec<El>,
    trailing: Option<El>,
    close: Option<Acts>,
    role: &'static str,
    label: Option<String>,
}

impl Callout {
    /// Creates an informational callout (`CalloutVariant::Info`).
    pub fn new() -> Callout {
        Callout {
            variant: CalloutVariant::Info,
            appearance: CalloutAppearance::Card,
            leading: Leading::Default,
            title: None,
            description: None,
            description_font: None,
            description_color: None,
            wrap_anywhere: false,
            children: Vec::new(),
            actions: Vec::new(),
            trailing: None,
            close: None,
            role: "note",
            label: None,
        }
    }

    /// Shorthand for `Callout::new().variant(CalloutVariant::Info)`.
    pub fn info() -> Callout {
        Callout::new().variant(CalloutVariant::Info)
    }

    /// Shorthand for `Callout::new().variant(CalloutVariant::Warning)`.
    pub fn warning() -> Callout {
        Callout::new().variant(CalloutVariant::Warning)
    }

    /// Shorthand for `Callout::new().variant(CalloutVariant::Danger)`.
    pub fn danger() -> Callout {
        Callout::new().variant(CalloutVariant::Danger)
    }

    /// Shorthand for `Callout::new().variant(CalloutVariant::Success)`.
    pub fn success() -> Callout {
        Callout::new().variant(CalloutVariant::Success)
    }

    /// Shorthand for `Callout::new().variant(CalloutVariant::Neutral)`.
    pub fn neutral() -> Callout {
        Callout::new().variant(CalloutVariant::Neutral)
    }

    /// Sets the semantic severity variant ([`CalloutVariant::Info`] by default).
    pub fn variant(mut self, v: CalloutVariant) -> Self {
        self.variant = v;
        self
    }

    /// Sets the visual framing ([`CalloutAppearance::Card`] by default).
    pub fn appearance(mut self, appearance: CalloutAppearance) -> Self {
        self.appearance = appearance;
        self
    }

    /// Shorthand for `self.appearance(CalloutAppearance::Banner)`: edge-to-edge square banner
    /// with a bottom rule instead of an all-around border.
    pub fn banner(mut self) -> Self {
        self.appearance = CalloutAppearance::Banner;
        self
    }

    /// Sets an optional bold title line above the description and children.
    pub fn title(mut self, t: impl Into<String>) -> Self {
        self.title = Some(t.into());
        self
    }

    /// Sets an optional wrapped description paragraph.
    pub fn description(mut self, d: impl Into<String>) -> Self {
        self.description = Some(d.into());
        self
    }

    /// Overrides the typography of [`Self::description`] (defaults to `k.ty.ui`).
    pub fn description_font(mut self, style: TextStyle) -> Self {
        self.description_font = Some(style);
        self
    }

    /// Alias for [`Self::description_font`]: overrides the typography of [`Self::description`].
    pub fn description_style(self, style: TextStyle) -> Self {
        self.description_font(style)
    }

    /// Overrides the text ink of [`Self::description`] (defaults to `k.c.text_base`).
    pub fn description_color(mut self, color: Color) -> Self {
        self.description_color = Some(color);
        self
    }

    /// Breaks long unbroken tokens (such as URLs, hashes, or file paths) anywhere in
    /// [`Self::title`] and [`Self::description`] via [`El::wrap_anywhere`](rune::El::wrap_anywhere)
    /// while preserving normal word breaks for prose.
    pub fn wrap_anywhere(mut self) -> Self {
        self.wrap_anywhere = true;
        self
    }

    /// Overrides the variant's default leading icon, tinted with the variant's icon colour.
    pub fn icon(mut self, i: &'static Icon) -> Self {
        self.leading = Leading::Icon(i);
        self
    }

    /// Omits the default leading icon.
    pub fn hide_icon(mut self) -> Self {
        self.leading = Leading::Hidden;
        self
    }

    /// Replaces the leading icon slot with an arbitrary element (such as a spinner or badge).
    pub fn leading(mut self, e: El) -> Self {
        self.leading = Leading::Custom(e);
        self
    }

    /// Places a trailing element at the end of the banner (such as an action link or button).
    pub fn trailing(mut self, e: El) -> Self {
        self.trailing = Some(e);
        self
    }

    /// Appends a custom body child below the title and description.
    pub fn child(mut self, c: El) -> Self {
        self.children.push(c);
        self
    }

    /// Appends multiple custom body children below the title and description.
    pub fn children(mut self, iter: impl IntoIterator<Item = El>) -> Self {
        self.children.extend(iter);
        self
    }

    /// Appends an action element (e.g. a [`Button`](crate::Button) or [`Link`](crate::Link)) to
    /// the wrapping actions row below the body.
    pub fn action(mut self, a: El) -> Self {
        self.actions.push(a);
        self
    }

    /// Shows a dismiss button that invokes `f`.
    pub fn on_close<S: 'static>(mut self, f: impl Fn(&mut S) + 'static) -> Self {
        let mut a = Acts::default();
        a.press(f);
        self.close = Some(a);
        self
    }

    /// Shows a dismiss button that invokes `f` with [`Tx`].
    pub fn on_close_tx<S: 'static>(mut self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        let mut a = Acts::default();
        a.press_tx(f);
        self.close = Some(a);
        self
    }

    /// Shows the dismiss button without a handler (for galleries and stories).
    pub fn closable(mut self) -> Self {
        self.close.get_or_insert_with(Acts::default);
        self
    }

    /// Overrides the accessibility role (`"note"` by default; pass `"alert"` for assertive live
    /// error banners or `"status"` for polite status announcements).
    pub fn role(mut self, role: &'static str) -> Self {
        self.role = role;
        self
    }

    /// Overrides the accessible name (defaults to the title when set).
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// Builds the callout element. The root is unkeyed; inner keys (`icon`, `body`, `title`,
    /// `description`, `actions`, `trailing`, `close`) are scoped under it, so key the result
    /// (`.build(k).key(id)`) when sibling callouts can reorder.
    pub fn build(self, k: &Kit) -> El {
        let c = &k.c;
        let cm = k.callout_metrics();
        let (fill, border, icon_color, title_color, default_icon) = match self.variant {
            CalloutVariant::Info => (c.info.bg, c.info.border, c.info.icon, c.info.fg, Some(&glyphs::INFO)),
            CalloutVariant::Warning => {
                (c.warning.bg, c.warning.border, c.warning.icon, c.warning.fg, Some(&glyphs::WARNING))
            }
            CalloutVariant::Danger => (c.danger.bg, c.danger.border, c.danger.icon, c.danger.fg, Some(k.glyph.circle_x)),
            CalloutVariant::Success => {
                (c.success.bg, c.success.border, c.success.icon, c.success.fg, Some(&glyphs::CIRCLE_CHECK))
            }
            CalloutVariant::Neutral => (
                cm.neutral_fill.unwrap_or(c.layer_02),
                cm.neutral_border.unwrap_or(c.border_base),
                c.icon_muted,
                c.text_base,
                None,
            ),
        };

        let title = self.title.and_then(nonblank);
        let accessible_label = self.label.and_then(nonblank).or_else(|| title.clone());

        let lead = match self.leading {
            Leading::Default => default_icon.map(|g| {
                el().key("icon").size(k.text_size(16.0), k.text_size(20.0)).center().child(icon(g, k.text_size(16.0)).color(icon_color)).a11y_hidden()
            }),
            Leading::Icon(g) => {
                Some(el().key("icon").size(k.text_size(16.0), k.text_size(20.0)).center().child(icon(g, k.text_size(16.0)).color(icon_color)).a11y_hidden())
            }
            Leading::Custom(e) => Some(el().key("leading").min_h(k.text_size(20.0)).center().child(e)),
            Leading::Hidden => None,
        };

        let mut body = col().key("body").grow(1.0).shrink().min_w(0.0).gap(4.0);
        if let Some(t) = title {
            let t = text(t).key("title").font(k.ty.ui_medium).color(title_color);
            let t = if self.wrap_anywhere { t.wrap_anywhere() } else { t.wrap() };
            body = body.child(t.w_full());
        }
        if let Some(d) = self.description.and_then(nonblank) {
            let desc_font = self.description_font.unwrap_or(k.ty.ui);
            let desc_color = self.description_color.unwrap_or(c.text_base);
            let d = text(d).key("description").font(desc_font).color(desc_color);
            let d = if self.wrap_anywhere { d.wrap_anywhere() } else { d.wrap() };
            body = body.child(d.w_full());
        }
        body = body.children(self.children);
        if !self.actions.is_empty() {
            body = body.child(row().key("actions").pt(4.0).gap(8.0).flex_wrap().children(self.actions));
        }

        let radius = match self.appearance {
            CalloutAppearance::Card => cm.radius,
            CalloutAppearance::Banner => 0.0,
        };
        let mut root = row()
            .role(self.role)
            .w_full()
            .items_start()
            .px(cm.padding_x)
            .py(cm.padding_y)
            .gap(cm.gap)
            .radius(radius)
            .fill(fill);
        if cm.border_width > 0.0 {
            root = match self.appearance {
                CalloutAppearance::Card => root.border(cm.border_width, border).border_layout(),
                CalloutAppearance::Banner => root.border_sides([0.0, 0.0, cm.border_width, 0.0], border).border_layout(),
            };
        }
        if let Some(l) = accessible_label {
            root = root.label(l);
        }
        if let Some(lead) = lead {
            root = root.child(lead);
        }
        root = root.child(body);
        if let Some(trailing) = self.trailing {
            root = root.child(row().key("trailing").center_y().child(trailing));
        }
        if let Some(a) = self.close {
            let b = k.interactive(k.focus_ring(
                row()
                    .key("close")
                    .role("button")
                    .label(rune::labels::label(rune::Label::Close))
                    .size(k.text_size(20.0), k.text_size(20.0))
                    .center()
                    .radius(k.radius.sm)
                    .focusable(true)
                    .child(icon(k.glyph.close, k.text_size(16.0)).color(c.icon_muted).a11y_hidden()),
                2.0,
                0.0,
            ));
            root = root.child(a.apply(b, true));
        }
        root
    }
}

impl Default for Callout {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
#[path = "callout_tests.rs"]
mod tests;
