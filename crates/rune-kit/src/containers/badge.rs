//! Badge / tag (`@opencode/ui` data-display/badge) and Divider (`layout/divider`).

use rune::{El, Icon, TextStyle, el, icon, row, text};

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
    font: TextStyle,
    icon_size: f32,
}

enum BadgeLeading {
    Icon(&'static Icon),
    El(El),
}

pub struct Badge {
    label: String,
    variant: BadgeVariant,
    standard: bool,
    high_contrast: bool,
    mono: bool,
    leading: Option<BadgeLeading>,
}

impl Badge {
    pub fn new(label: impl Into<String>) -> Badge {
        Badge {
            label: label.into(),
            variant: BadgeVariant::Neutral,
            standard: false,
            high_contrast: false,
            mono: false,
            leading: None,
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
    /// Leading element before the label (a status dot, swatch, or custom glyph). Hidden from
    /// assistive technology so the status node reads its label cleanly. Replaces any prior
    /// [`Self::icon`].
    pub fn leading(mut self, el: El) -> Self {
        self.leading = Some(BadgeLeading::El(el));
        self
    }
    /// Set the label in the theme's monospace face (`k.ty.mono`), keeping the badge's size,
    /// weight and line height (for codes, versions and counts).
    pub fn mono(mut self) -> Self {
        self.mono = true;
        self
    }

    fn layout_metrics(&self, k: &Kit) -> BadgeLayout {
        let (height, padding_x, radius, base_font, icon_size) = if self.standard {
            (k.text_size(18.0), 6.0, k.radius.xs, k.ty.text_small_medium, k.text_size(14.0))
        } else {
            (
                k.text_size(16.0),
                4.0,
                2.0,
                TextStyle { line_height: k.text_size(11.0), ..k.ty.small_medium },
                k.text_size(12.0),
            )
        };
        let font = if self.mono {
            TextStyle {
                size: base_font.size,
                weight: base_font.weight,
                line_height: base_font.line_height,
                ..k.ty.mono
            }
        } else {
            base_font
        };
        BadgeLayout { height, padding_x, radius, font, icon_size }
    }

    /// Pre-layout `[width, height]` in logical points under `k` (honouring
    /// [`Kit::with_text_scale`], [`Self::standard`], [`Self::mono`], and [`Self::icon`]).
    ///
    /// Borders are inset and take no layout space. A custom [`Self::leading`] element has unknown
    /// pre-layout width and contributes `0.0` (while keeping the 4 pt gap when a non-empty label
    /// is present); add that element's width when budgeting a bar.
    pub fn size(&self, k: &Kit) -> [f32; 2] {
        let m = self.layout_metrics(k);
        let has_leading = self.leading.is_some();
        let show_label = !self.label.is_empty() || !has_leading;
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
        let gap_w = if has_leading && show_label { BADGE_GAP } else { 0.0 };
        [m.padding_x * 2.0 + leading_w + gap_w + label_w, m.height]
    }

    /// Pre-layout width in logical points under `k` (equivalent to `self.size(k)[0]`).
    pub fn measure_width(&self, k: &Kit) -> f32 {
        self.size(k)[0]
    }

    pub fn build(self, k: &Kit) -> El {
        let c = &k.c;
        let (fill, ink, border) = match self.variant {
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
        let m = self.layout_metrics(k);
        let mut e = row()
            .role("status")
            .label(self.label.clone())
            .center()
            .gap(BADGE_GAP)
            .h(m.height)
            .px(m.padding_x)
            .radius(m.radius)
            .fill(fill);
        let has_leading = self.leading.is_some();
        // A status: assistive technology announces a change to its label, politely.
        if let Some(leading) = self.leading {
            let lead_el = match leading {
                BadgeLeading::Icon(i) => icon(i, m.icon_size).key("icon").color(ink).a11y_hidden(),
                BadgeLeading::El(el) => el.a11y_hidden(),
            };
            e = e.child(lead_el);
        }
        if !self.label.is_empty() || !has_leading {
            e = e.child(text(self.label).key("label").font(m.font).color(ink).a11y_hidden());
        }
        match border {
            Some(b) => e.border(0.5, b),
            None => e,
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
        if self.vertical { e.w(thickness).h_full() } else { e.h(thickness).w_full() }
    }
}

#[cfg(test)]
#[path = "badge_tests.rs"]
mod tests;
