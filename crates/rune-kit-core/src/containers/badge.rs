//! Badge / tag (`@opencode/ui` data-display/badge) and Divider (`layout/divider`).

use rune::{Color, Direction, El, Icon, Orientation, TextStyle, el, icon, row, text};

use crate::Kit;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum BadgeVariant {
    #[default]
    Neutral,
    Accent,
    Subtle,
    /// Warning status surface (`c.warning.bg`, `c.warning.fg`, `c.warning.border`).
    Warning,
    /// Danger / error status surface (`c.danger.bg`, `c.danger.fg`, `c.danger.border`).
    Danger,
    /// Success status surface (`c.success.bg`, `c.success.fg`, `c.success.border`).
    Success,
}

const BADGE_GAP: f32 = 4.0;

struct BadgeLayout {
    height: f32,
    padding_x: f32,
    radius: f32,
    border_width: f32,
    font: TextStyle,
    icon_size: f32,
}

enum BadgeLeading {
    Icon(&'static Icon),
    El(El),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum BadgeTextMode {
    #[default]
    SingleLine,
    Truncate,
    WrapAnywhere,
}

pub struct Badge {
    label: String,
    variant: BadgeVariant,
    standard: bool,
    high_contrast: bool,
    mono: bool,
    font_override: Option<TextStyle>,
    text_mode: BadgeTextMode,
    dir: Option<Direction>,
    role: Option<&'static str>,
    a11y_label: Option<String>,
    a11y_children: bool,
    leading: Option<BadgeLeading>,
    trailing: Option<El>,
    fill_override: Option<Color>,
    fg_override: Option<Color>,
    border_override: Option<Option<Color>>,
}

impl Badge {
    pub fn new(label: impl Into<String>) -> Badge {
        Badge {
            label: label.into(),
            variant: BadgeVariant::Neutral,
            standard: false,
            high_contrast: false,
            mono: false,
            font_override: None,
            text_mode: BadgeTextMode::SingleLine,
            dir: None,
            role: None,
            a11y_label: None,
            a11y_children: true,
            leading: None,
            trailing: None,
            fill_override: None,
            fg_override: None,
            border_override: None,
        }
    }
    pub fn variant(mut self, v: BadgeVariant) -> Self {
        self.variant = v;
        self
    }
    /// The older, larger tag (`appearance="standard"`).
    pub fn standard(mut self) -> Self {
        self.standard = true;
        self
    }
    /// A stronger border (`data-high-contrast`).
    pub fn high_contrast(mut self) -> Self {
        self.high_contrast = true;
        self
    }
    /// Leading vector icon before the label, sized for the badge (12 pt compact, 14 pt standard)
    /// and tinted in the variant's foreground colour. Replaces any prior [`Self::leading`] element.
    pub fn icon(mut self, i: &'static Icon) -> Self {
        self.leading = Some(BadgeLeading::Icon(i));
        self
    }
    /// Leading element before the label (a status dot, swatch, or custom glyph). Exposed to
    /// assistive technology by default so semantic controls remain reachable; mark decorative
    /// slots with [`El::a11y_hidden`] or pass [`Self::a11y_children`]`(false)`. Replaces any prior
    /// [`Self::icon`].
    pub fn leading(mut self, el: El) -> Self {
        self.leading = Some(BadgeLeading::El(el));
        self
    }
    /// Trailing element after the label (a count, dismiss button, or custom glyph). Exposed to
    /// assistive technology by default so interactive controls (such as dismiss buttons) remain
    /// reachable; pass [`Self::a11y_children`]`(false)` to hide decorative slots.
    pub fn trailing(mut self, el: El) -> Self {
        self.trailing = Some(el);
        self
    }
    /// Overrides the badge's fill colour.
    pub fn fill(mut self, color: Color) -> Self {
        self.fill_override = Some(color);
        self
    }
    /// Overrides the badge's label and icon ink colour.
    pub fn color(mut self, color: Color) -> Self {
        self.fg_override = Some(color);
        self
    }
    /// Overrides the badge's border colour (`Color::TRANSPARENT` omits the border).
    pub fn border_color(mut self, color: Color) -> Self {
        self.border_override = Some((color.a > 0.0).then_some(color));
        self
    }
    /// Overrides fill, foreground ink, and optional border colour in one call.
    pub fn colors(mut self, fill: Color, fg: Color, border: Option<Color>) -> Self {
        self.fill_override = Some(fill);
        self.fg_override = Some(fg);
        self.border_override = Some(border.filter(|c| c.a > 0.0));
        self
    }
    /// Set the label in the theme's monospace face (`k.ty.mono`), keeping the badge's size,
    /// weight and line height (for codes, versions and counts).
    pub fn mono(mut self) -> Self {
        self.mono = true;
        self
    }
    /// Overrides the label's [`TextStyle`]. Reflected in both [`Self::size`] /
    /// [`Self::measure_width`] and the built element.
    pub fn font(mut self, style: TextStyle) -> Self {
        self.font_override = Some(style);
        self
    }
    /// Sets the badge's accessible role (default `None` so static badges and tags do not announce
    /// as polite live regions). Pass `Some("status")` to opt in to a polite live status region.
    pub fn role(mut self, role: Option<&'static str>) -> Self {
        self.role = role.and_then(|r| (!r.trim().is_empty()).then_some(r));
        self
    }
    /// Shorthand for `.role(None)`: clears any accessible role so static chips and tags expose
    /// their text without live-region announcements (also the default).
    pub fn non_live(mut self) -> Self {
        self.role = None;
        self
    }
    /// Overrides the badge's accessible label. Blank strings clear the override. When set, the
    /// inner label text stays hidden from assistive technology to prevent duplicate announcements.
    pub fn a11y_label(mut self, label: impl Into<String>) -> Self {
        self.a11y_label = crate::nonblank(label);
        self
    }
    /// Controls whether custom [`Self::leading`] and [`Self::trailing`] elements stay visible to
    /// assistive technology (default `true`, so dismiss buttons remain reachable). Leading vector
    /// [`Self::icon`] glyphs always remain decorative and hidden.
    pub fn a11y_children(mut self, exposed: bool) -> Self {
        self.a11y_children = exposed;
        self
    }
    /// Truncates the label with an ellipsis (`…`) on a single line when the badge is constrained
    /// below its natural width.
    pub fn truncate(mut self) -> Self {
        self.text_mode = BadgeTextMode::Truncate;
        self
    }
    /// Wraps long or unbroken labels across lines using [`El::wrap_anywhere`] and lets the badge
    /// grow vertically past its minimum height.
    pub fn wrap_anywhere(mut self) -> Self {
        self.text_mode = BadgeTextMode::WrapAnywhere;
        self
    }
    /// Sets the explicit layout direction ([`Direction::Ltr`], [`Direction::Rtl`], or
    /// [`Direction::Auto`]) on the badge.
    pub fn dir(mut self, dir: Direction) -> Self {
        self.dir = Some(dir);
        self
    }

    fn layout_metrics(&self, k: &Kit) -> BadgeLayout {
        let bm = k.badge_metrics();
        let (height, padding_x, radius, base_font, icon_size) = if self.standard {
            (k.text_size(18.0), 6.0, bm.radius, k.ty.text_small_medium, k.text_size(14.0))
        } else {
            (
                bm.height,
                bm.padding_x,
                bm.radius,
                TextStyle { line_height: k.text_size(11.0), ..k.ty.small_medium },
                k.text_size(12.0),
            )
        };
        let font = if let Some(custom) = self.font_override {
            custom
        } else if self.mono {
            TextStyle {
                size: base_font.size,
                weight: base_font.weight,
                line_height: base_font.line_height,
                ..k.ty.mono
            }
        } else {
            base_font
        };
        BadgeLayout { height, padding_x, radius, border_width: bm.border_width, font, icon_size }
    }

    /// Pre-layout `[width, height]` in logical points under `k` (honouring
    /// [`Kit::with_text_scale`], [`Kit::metrics`](crate::Kit::metrics)'s `badge`,
    /// [`Self::standard`], [`Self::mono`], [`Self::font`], and [`Self::icon`]).
    ///
    /// Borders are inset and take no layout space. Custom [`Self::leading`] and [`Self::trailing`]
    /// elements have unknown pre-layout width and contribute `0.0` (while keeping the 4 pt gap
    /// between adjacent slots); add their widths when budgeting a bar.
    pub fn size(&self, k: &Kit) -> [f32; 2] {
        let m = self.layout_metrics(k);
        let has_leading = self.leading.is_some();
        let has_trailing = self.trailing.is_some();
        let show_label = !self.label.is_empty() || (!has_leading && !has_trailing);
        let leading_w = match self.leading {
            Some(BadgeLeading::Icon(_)) => m.icon_size,
            Some(BadgeLeading::El(_)) | None => 0.0,
        };
        let label_w = if show_label {
            let w = rune::text::measure(&self.label, &[], m.font, None).0;
            if w.is_finite() { w.max(0.0) } else { 0.0 }
        } else {
            0.0
        };
        let slots = usize::from(has_leading) + usize::from(show_label) + usize::from(has_trailing);
        let gap_w = if slots > 1 { BADGE_GAP * (slots - 1) as f32 } else { 0.0 };
        [m.padding_x * 2.0 + leading_w + gap_w + label_w, m.height]
    }

    /// Pre-layout width in logical points under `k` (equivalent to `self.size(k)[0]`).
    pub fn measure_width(&self, k: &Kit) -> f32 {
        self.size(k)[0]
    }

    pub fn build(self, k: &Kit) -> El {
        let c = &k.c;
        let (default_fill, default_ink, default_border) = match self.variant {
            BadgeVariant::Neutral if self.standard => (c.surface_raised_base, c.std_text, Some(c.border_weak)),
            BadgeVariant::Neutral => {
                (c.layer_02, c.text_muted, Some(if self.high_contrast { c.border_strong } else { c.border_base }))
            }
            BadgeVariant::Accent => (c.bg_accent, c.text_contrast, None),
            BadgeVariant::Subtle => (c.layer_03, c.text_muted, None),
            BadgeVariant::Warning => (c.warning.bg, c.warning.fg, Some(c.warning.border)),
            BadgeVariant::Danger => (c.danger.bg, c.danger.fg, Some(c.danger.border)),
            BadgeVariant::Success => (c.success.bg, c.success.fg, Some(c.success.border)),
        };
        let fill = self.fill_override.unwrap_or(default_fill);
        let ink = self.fg_override.unwrap_or(default_ink);
        let border = self.border_override.unwrap_or(default_border);
        let m = self.layout_metrics(k);
        let mut e = row().center().gap(BADGE_GAP).px(m.padding_x).radius(m.radius).fill(fill);
        e = match self.text_mode {
            BadgeTextMode::SingleLine => e.h(m.height),
            BadgeTextMode::Truncate => e.h(m.height).min_w(0.0),
            BadgeTextMode::WrapAnywhere => {
                e.min_h(m.height).min_w(0.0).py(((m.height - m.font.line_px()).max(0.0)) * 0.5)
            }
        };
        if let Some(dir) = self.dir {
            e = e.dir(dir);
        }
        if let Some(role) = self.role {
            e = e.role(role);
        }
        // Prevent duplicate announcements and stop content-named roles (like `status`) from
        // smashing exposed trailing button labels into the badge's own accessible name.
        let outer_has_label =
            self.a11y_label.is_some() || (self.role.is_some() && (!self.a11y_children || !self.label.is_empty()));
        if let Some(a11y_label) = self.a11y_label {
            e = e.label(a11y_label);
        } else if outer_has_label {
            e = e.label(self.label.clone());
        }
        let has_leading = self.leading.is_some();
        let has_trailing = self.trailing.is_some();
        // Leading vector icons stay decorative; custom leading/trailing slots follow `a11y_children`.
        if let Some(leading) = self.leading {
            let lead_el = match leading {
                BadgeLeading::Icon(i) => icon(i, m.icon_size).key("icon").color(ink).a11y_hidden(),
                BadgeLeading::El(el) => if self.a11y_children { el } else { el.a11y_hidden() },
            };
            e = e.child(lead_el);
        }
        if !self.label.is_empty() || (!has_leading && !has_trailing) {
            let mut label_el = text(self.label).key("label").font(m.font).color(ink);
            label_el = match self.text_mode {
                BadgeTextMode::SingleLine => label_el,
                BadgeTextMode::Truncate => label_el.truncate(),
                BadgeTextMode::WrapAnywhere => label_el.wrap_anywhere().shrink().min_w(0.0),
            };
            if outer_has_label {
                label_el = label_el.a11y_hidden();
            }
            e = e.child(label_el);
        }
        if let Some(trailing) = self.trailing {
            let trailing = if self.a11y_children { trailing } else { trailing.a11y_hidden() };
            e = e.child(trailing);
        }
        match border {
            Some(b) if m.border_width > 0.0 && b.a > 0.0 => e.border(m.border_width, b),
            _ => e,
        }
    }
}

/// A 1 point rule (`Divider`), horizontal unless `vertical`.
pub struct Divider {
    vertical: bool,
}

impl Divider {
    pub fn horizontal() -> Divider {
        Divider { vertical: false }
    }
    pub fn vertical() -> Divider {
        Divider { vertical: true }
    }
    pub fn build(self, k: &Kit) -> El {
        let thickness = k.divider_thickness();
        let e = el().role("separator").fill(k.c.border_base);
        if self.vertical {
            e.orientation(Orientation::Vertical).w(thickness).h_full()
        } else {
            e.h(thickness).w_full()
        }
    }
}

#[cfg(test)]
#[path = "badge_tests.rs"]
mod tests;