//! Anchored overlays: Popover, Tooltip, HoverCard (`@opencode/ui` components/popover,
//! overlays/tooltip, components/hover-card), plus the shared placement and outside-press scrim.
//!
//! Overlays render in two parts: the trigger stays where the view puts it (wrapped in a keyed
//! anchor), and the content goes into the `layer` vector the view mounts at the root with
//! [`crate::root`]. Content is `El::anchored` to the trigger, so it follows layout, flips when
//! it doesn't fit, and paints above everything mounted before it.

use rune::{Align, Color, El, Shadow, Side, TextStyle, Transition, Tx, TxHandler, row, text};
use rune_motion::{Spring, Vec2};

#[cfg(test)]
use super::popover::{PopupSurface, raised_with};
use super::popover::fit;
pub use super::popover_widget::Popover;
use crate::Kit;

#[cfg(test)]
pub(crate) use rune_headless::{dismissal, dismissal_tx};
pub use rune_headless::{Placement, scrim, scrim_tx};
#[cfg(any(test, feature = "menu"))]
pub(crate) use rune_headless::Modal;
pub(crate) use rune_headless::{anchor_trigger, content_key, scrim_key, trigger_key};

pub(crate) fn anchor_origin(side: Side, align: Align) -> Vec2 {
    let along = match align {
        Align::Start => 0.0,
        Align::Center => 0.5,
        Align::End => 1.0,
    };
    match side {
        Side::Top => Vec2::new(along, 1.0),
        Side::Bottom => Vec2::new(along, 0.0),
        Side::Left => Vec2::new(1.0, along),
        Side::Right => Vec2::new(0.0, along),
    }
}

/// Positions `content` next to the element keyed `anchor` via [`El::anchored_fit`] (so
/// overflowing overlays shrink inside the window) and gives it the overlay entrance: fade plus
/// 0.96 scale from the trigger side on `motion`.
pub(crate) fn anchor_at(motion: Spring, content: El, anchor: &str, side: Side, align: Align, gap: f32) -> El {
    fit(content, anchor, side, align, gap)
        .transition(Transition::scale_anchor(0.96, anchor_origin(side, align)))
        .token_motion(motion)
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn anchor_with(motion: Spring, content: El, anchor: &str, placement: Placement, gap: f32) -> El {
    let (side, align) = placement.split();
    anchor_at(motion, content, anchor, side, align, gap)
}

/// Mounts a dismissal's scrim into `layer` and hands back its modal wrapper.
#[cfg(any(test, feature = "menu"))]
fn mount_dismiss(dismiss: Option<(El, Modal)>, layer: &mut Vec<El>) -> Option<Modal> {
    dismiss.map(|(scrim, modal)| {
        layer.push(scrim);
        modal
    })
}

/// Mounts a modal dismissal's scrim, applies its modal trap to `surface`, and pushes the surface
/// anchored with [`super::popover::anchored`] (instant open, fade close).
#[cfg(any(test, feature = "menu"))]
#[allow(clippy::too_many_arguments)]
pub(crate) fn push_anchored_modal(
    k: &Kit,
    layer: &mut Vec<El>,
    dismiss: Option<(El, Modal)>,
    mut surface: El,
    anchor: &str,
    placement: Placement,
    gutter: f32,
    wheel_outside: bool,
) {
    if let Some(modal) = mount_dismiss(dismiss, layer) {
        surface = modal(surface);
        if wheel_outside {
            surface = surface.modal_wheel_outside(true);
        }
    }
    layer.push(super::popover::anchored(k, surface, anchor, placement, gutter));
}

/// Pushes an optional outside-press scrim and a raised surface anchored with [`anchor_at`]
/// (scale-and-fade entrance), with optional per-instance `(backdrop_blur, surface_fill)`
/// overrides for [`super::popover::raised_with`].
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn push_raised_anchored(
    k: &Kit,
    layer: &mut Vec<El>,
    dismiss: Option<El>,
    content: El,
    anchor: &str,
    side: Side,
    align: Align,
    gutter: f32,
    backdrop: (Option<f32>, Option<Color>),
) {
    if let Some(s) = dismiss {
        layer.push(s);
    }
    let surface = PopupSurface { backdrop_blur: backdrop.0, surface_fill: backdrop.1 };
    let surface = raised_with(k, content, k.radius.md, surface);
    layer.push(anchor_at(k.motion.overlay, surface, anchor, side, align, gutter));
}

/// Text that inherits the page's type (13 / 440 on a 24 line, `--text-base`).
pub fn body_text(k: &Kit, s: impl rune::IntoTextStr) -> El {
    text(s).font(TextStyle { tracking: 0.0, ..k.ty.ui }.lh(k.text_size(24.0))).color(k.c.std_text)
}

/// Text inside overlay surfaces, which inherit the document's strong text colour.
pub fn overlay_text(k: &Kit, s: impl rune::IntoTextStr) -> El {
    text(s).font(TextStyle { tracking: 0.0, ..k.ty.ui }.lh(k.text_size(24.0))).color(k.c.text_strong)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum TooltipAppearance {
    #[default]
    Compact,
    Standard,
    Large,
}

/// How a tooltip looks: its surface, padding, type and entrance spring. Built from a kit by
/// [`TooltipStyle::from_kit`], or without one by [`TooltipStyle::neutral`]; each builder
/// overrides one thing.
#[derive(Clone, Debug)]
pub struct TooltipStyle {
    fill: Color,
    border: Option<(f32, Color)>,
    radius: f32,
    padding: (f32, f32),
    max_w: Option<f32>,
    font: TextStyle,
    ink: Color,
    shadows: Vec<Shadow>,
    motion: Spring,
    /// A keybind's keys (`keybind-v2` neutral): their fill and label colour.
    keys: (Color, Color),
    /// The positioner's line it sits on, for the `inline-flex` appearances (`tooltip.css`).
    line: Option<TextStyle>,
    text_scale: f32,
}

/// Copy-only surface metrics for painting one [`Tooltip`] appearance without allocating a
/// `Vec<Shadow>` (shadows are streamed lazily from [`Kit::shadow_layers`] or `&[Shadow]`).
#[derive(Clone, Copy)]
struct TooltipMetrics {
    fill: Color,
    border: Option<(f32, Color)>,
    radius: f32,
    padding: (f32, f32),
    max_w: Option<f32>,
    font: TextStyle,
    ink: Color,
    motion: Spring,
}

#[inline]
fn tooltip_font_ink(k: &Kit, appearance: TooltipAppearance) -> (TextStyle, Color) {
    match appearance {
        TooltipAppearance::Compact => (tabular(k.ty.small_medium), k.c.text_base),
        TooltipAppearance::Large => (tabular(TextStyle { weight: 530.0, ..k.ty.ui_compact }), k.c.text_base),
        TooltipAppearance::Standard => (k.ty.text_small_medium, k.c.text_invert_strong),
    }
}

fn tooltip_metrics_from_kit(k: &Kit, appearance: TooltipAppearance) -> TooltipMetrics {
    let c = &k.c;
    let mm = k.menu_metrics();
    let radius = k.radius_sm();
    let (font, ink) = tooltip_font_ink(k, appearance);
    match appearance {
        TooltipAppearance::Compact | TooltipAppearance::Large => {
            let fill = super::popover::resolve_popup_fill(k, mm.fill.unwrap_or(c.layer_01), None);
            let border = (mm.border_width > 0.0)
                .then(|| mm.border_color.unwrap_or_else(|| k.alpha(c.std_border, 0.5)))
                .filter(|bc| bc.a > 0.0)
                .map(|bc| (mm.border_width, bc));
            TooltipMetrics {
                fill,
                border,
                radius,
                padding: if appearance == TooltipAppearance::Large { (12.0, 12.0) } else { (6.0, 5.0) },
                max_w: None,
                font,
                ink,
                motion: k.motion.overlay,
            }
        }
        TooltipAppearance::Standard => {
            let fill = super::popover::resolve_popup_fill(k, mm.fill.unwrap_or(c.surface_float), None);
            let border = (mm.standard_inner_border > 0.0)
                .then(|| mm.border_color.unwrap_or(c.border_weak))
                .filter(|bc| bc.a > 0.0)
                .map(|bc| (mm.standard_inner_border, bc));
            TooltipMetrics {
                fill,
                border,
                radius,
                padding: (8.0, 2.0),
                max_w: Some(320.0),
                font,
                ink,
                motion: k.motion.overlay,
            }
        }
    }
}

impl TooltipStyle {
    /// The kit's look for `appearance`.
    pub fn from_kit(k: &Kit, appearance: TooltipAppearance) -> TooltipStyle {
        let c = &k.c;
        let m = tooltip_metrics_from_kit(k, appearance);
        let elevation = match appearance {
            TooltipAppearance::Compact | TooltipAppearance::Large => &k.elevation.floating,
            TooltipAppearance::Standard => &k.elevation.md,
        };
        let line = match appearance {
            TooltipAppearance::Compact | TooltipAppearance::Large => {
                // The page's 13/24 line (`base.css` `html`, measured on the positioner).
                Some(k.text(TextStyle { family: k.ty.small_medium.family, ..TextStyle::new(13.0, 400.0).lh(24.0) }))
            }
            // `display: block`: it doesn't sit on the positioner's line.
            TooltipAppearance::Standard => None,
        };
        TooltipStyle {
            fill: m.fill,
            border: m.border,
            radius: m.radius,
            padding: m.padding,
            max_w: m.max_w,
            font: m.font,
            ink: m.ink,
            shadows: k.shadow_layers(elevation).collect(),
            motion: m.motion,
            keys: (c.layer_03, c.text_muted),
            line,
            text_scale: k.text_scale(),
        }
    }
    /// The compact tooltip on Rune's neutral light or dark tokens, for apps without a kit.
    pub fn neutral(dark: bool) -> TooltipStyle {
        TooltipStyle::from_kit(&Kit::neutral(dark), TooltipAppearance::Compact)
    }
    pub fn fill(mut self, c: Color) -> Self {
        self.fill = c;
        self
    }
    /// A ring inside the edge; `width` 0 removes it.
    pub fn border(mut self, width: f32, c: Color) -> Self {
        self.border = (width > 0.0).then_some((width, c));
        self
    }
    pub fn radius(mut self, r: f32) -> Self {
        self.radius = r;
        self
    }
    /// Horizontal and vertical padding.
    pub fn padding(mut self, x: f32, y: f32) -> Self {
        self.padding = (x, y);
        self
    }
    /// The widest the tooltip grows: [`Tooltip::label`], [`Tooltip::text`] and a
    /// `.wrap()` text [`Tooltip::child`] wrap at it. Wrapping text nested deeper in a child
    /// needs `.shrink()` on the child as well.
    pub fn max_width(mut self, w: f32) -> Self {
        self.max_w = Some(w);
        self
    }
    /// The type and colour of [`Tooltip::label`] text.
    pub fn font(mut self, f: TextStyle) -> Self {
        self.font = f;
        self
    }
    pub fn ink(mut self, c: Color) -> Self {
        self.ink = c;
        self
    }
    /// Box-shadow layers, painted in order; empty for none.
    pub fn shadows(mut self, layers: impl Into<Vec<Shadow>>) -> Self {
        self.shadows = layers.into();
        self
    }
    /// The spring the tooltip fades and scales in on.
    pub fn motion(mut self, s: Spring) -> Self {
        self.motion = s;
        self
    }
    pub fn text_style(&self) -> TextStyle {
        self.font
    }
    pub fn text_color(&self) -> Color {
        self.ink
    }
    /// This look for Rune's own [`El::help`](rune::El::help) tooltips
    /// ([`Cx::help_look`](rune::Cx::help_look)), placed and timed as `@opencode/ui`'s
    /// `Tooltip` sets Kobalte's: 4 pt from its element, 8 pt inside the window, after 600 ms,
    /// at once within 300 ms of the last one hiding, and at once when the keyboard focuses its
    /// element (opencode#63834); it fades and scales in from 0.96 over
    /// 120 ms ease-out and out over 80 ms ease-in (`tooltip.css`). Its keycaps are `keybind-v2`'s
    /// neutral keys: 14 pt, 4 pt in, 2 pt corners and 2 pt apart, 6 pt after the text, their
    /// labels in uppercase 11/530. Rows ([`El::help_row`](rune::El::help_row)) stack 6 pt apart,
    /// as a tooltip listing two commands does (`line-comment.tsx`, `flex-col gap-1.5`). Compact
    /// and large sit on their positioner's 13/24 line (`display: inline-flex` in a block,
    /// `tooltip.css`), so under its element one shows 1 or 2 pt lower than the 4 pt gap puts it.
    pub fn help_look(&self) -> rune::HelpLook {
        let (ring_w, ring) = self.border.unwrap_or((0.0, Color::TRANSPARENT));
        let s = self.text_scale;
        let key = TextStyle::new(11.0 * s, 530.0).lh(11.0 * s).tracking(0.05 * s).features("'tnum' 1, 'lnum' 1");
        let look = rune::HelpLook::system(false)
            .fill(self.fill)
            .ink(self.ink)
            .ring(ring_w, ring)
            .radius(self.radius)
            .padding(self.padding.0, self.padding.1)
            .font(self.font)
            .max_width(self.max_w)
            .shadows(self.shadows.iter().copied())
            .gap(4.0)
            .margin(8.0)
            .delay(0.6)
            .skip_delay(0.3)
            .on_focus(true)
            .fade(0.12, 0.08, 0.96)
            .keycaps(self.keys.0, self.keys.1, TextStyle { family: self.font.family, ..key }, true)
            .keycap_shape(14.0 * s, 4.0, 2.0, 2.0, 6.0)
            .row_gap(6.0);
        match self.line {
            Some(line) => look.sit_on_line(line),
            None => look,
        }
    }
}

/// Compact and large tooltips set their figures tabular (`tooltip.css`), unless the type
/// already sets its own features.
fn tabular(t: TextStyle) -> TextStyle {
    if t.features.is_empty() { t.features("'tnum' 1") } else { t }
}

#[derive(Clone, Debug, Default, PartialEq)]
enum TooltipAnchor {
    #[default]
    Trigger,
    Key(String),
    Rect([f32; 4]),
}

/// A tooltip: `Tooltip::new("save-tip").trigger(btn).text(&kit, "Save").open(hovered).build(&kit, &mut layer)`,
/// or without a kit `Tooltip::new("save-tip").trigger(btn).label("Save").open(hovered).render(&TooltipStyle::neutral(dark), &mut layer)`.
pub struct Tooltip {
    key: String,
    anchor: TooltipAnchor,
    trigger: Option<El>,
    value: Vec<Content>,
    appearance: TooltipAppearance,
    open: bool,
    placement: Placement,
    gutter: f32,
    boundary: Option<String>,
    escape: Option<TxHandler>,
}

enum Content {
    El(El),
    /// Text, in the given type and colour or else the building style's. It wraps at the
    /// style's max width.
    Text(String, Option<(TextStyle, Color)>),
}

impl Tooltip {
    pub fn new(key: impl Into<String>) -> Tooltip {
        Tooltip {
            key: key.into(),
            anchor: TooltipAnchor::Trigger,
            trigger: None,
            value: Vec::new(),
            appearance: TooltipAppearance::Compact,
            open: false,
            // Kobalte's tooltips in the kit open below their trigger (observed in Storybook).
            placement: Placement::Bottom,
            gutter: 4.0,
            boundary: None,
            escape: None,
        }
    }
    pub fn trigger(mut self, t: El) -> Self {
        self.trigger = Some(t);
        self
    }
    /// Anchors the open tooltip to an independently keyed element instead of `{key}-trigger`, for
    /// mounting via [`Self::build_overlay`] or [`Self::render_overlay`]. Passing an empty string
    /// restores `{key}-trigger`. Replaces any prior [`Self::anchor_rect`] (last call wins).
    pub fn anchor_key(mut self, key: impl Into<String>) -> Self {
        let key = key.into();
        self.anchor = if key.is_empty() { TooltipAnchor::Trigger } else { TooltipAnchor::Key(key) };
        self
    }
    /// Anchors the open tooltip to an explicit window-point rect `[x, y, w, h]` via
    /// [`El::anchored_rect_fit`](rune::El::anchored_rect_fit), for caret or canvas-anchored
    /// tooltips. Replaces any prior [`Self::anchor_key`] (last call wins).
    pub fn anchor_rect(mut self, rect: [f32; 4]) -> Self {
        self.anchor = TooltipAnchor::Rect(rect);
        self
    }
    /// Plain text content. It wraps at the style's [`max_width`](TooltipStyle::max_width).
    pub fn text(mut self, k: &Kit, s: impl Into<String>) -> Self {
        let look = tooltip_font_ink(k, self.appearance);
        self.value.push(Content::Text(s.into(), Some(look)));
        self
    }
    /// Plain text content in the style's font and ink, whichever style builds the tooltip. It
    /// wraps at the style's [`max_width`](TooltipStyle::max_width).
    pub fn label(mut self, s: impl Into<String>) -> Self {
        self.value.push(Content::Text(s.into(), None));
        self
    }
    /// Any content (keybinds, spans in other colours).
    pub fn child(mut self, c: El) -> Self {
        self.value.push(Content::El(c));
        self
    }
    pub fn appearance(mut self, a: TooltipAppearance) -> Self {
        self.appearance = a;
        self
    }
    pub fn open(mut self, o: bool) -> Self {
        self.open = o;
        self
    }
    pub fn placement(mut self, p: Placement) -> Self {
        self.placement = p;
        self
    }
    /// Gap in points between the anchor and the tooltip surface (default `4.0`).
    pub fn gutter(mut self, g: f32) -> Self {
        self.gutter = g;
        self
    }
    /// Keeps the open tooltip inside the element keyed `key` (intersected with the window) when it
    /// flips, aligns, clamps, and fits ([`El::anchored_in`](rune::El::anchored_in)). Passing an
    /// empty string clears any previously configured boundary and returns to clamping against the
    /// full window.
    pub fn boundary(mut self, key: impl Into<String>) -> Self {
        let key = key.into();
        self.boundary = (!key.is_empty()).then_some(key);
        self
    }
    /// Called when `Escape` is pressed while the tooltip is open, letting callers dismiss it
    /// without moving the pointer or keyboard focus (WCAG 1.4.13).
    pub fn on_escape<S: 'static>(self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.on_escape_handler(TxHandler::new(f))
    }
    /// Installs a pre-erased `Escape` dismissal [`TxHandler`].
    pub fn on_escape_handler(mut self, handler: TxHandler) -> Self {
        self.escape = Some(handler);
        self
    }

    /// The tooltip's type for its appearance (use it for extra spans).
    pub fn font(&self, k: &Kit) -> TextStyle {
        tooltip_font_ink(k, self.appearance).0
    }
    pub fn ink(&self, k: &Kit) -> Color {
        tooltip_font_ink(k, self.appearance).1
    }

    fn into_headless_inner(
        self,
        style: TooltipMetrics,
        shadows: impl IntoIterator<Item = Shadow>,
    ) -> crate::headless::Tooltip {
        let mut floating = crate::headless::FloatingPlacement::new(self.placement).gap(self.gutter);
        if let Some(boundary) = self.boundary {
            floating = floating.boundary(boundary);
        }
        let mut tip = crate::headless::Tooltip::new(self.key.as_str())
            .open(self.open)
            .floating(floating);
        tip = match self.anchor {
            TooltipAnchor::Trigger => tip,
            TooltipAnchor::Key(key) => tip.anchor_key(key),
            TooltipAnchor::Rect(rect) => tip.anchor_rect(rect),
        };
        if let Some(t) = self.trigger {
            tip = tip.trigger(t);
        }
        if !self.open {
            return tip;
        }
        if let Some(escape) = self.escape {
            tip = tip.on_escape_handler(escape);
        }
        // While it shows, the tooltip's text describes its trigger (ARIA `aria-describedby`).
        let mut text_count = 0usize;
        let mut text_bytes = 0usize;
        for c in &self.value {
            if let Content::Text(s, _) = c {
                text_count += 1;
                text_bytes += s.len();
            }
        }
        if text_count > 0 {
            let mut described = String::with_capacity(text_bytes + text_count - 1);
            let mut first = true;
            for c in &self.value {
                if let Content::Text(s, _) = c {
                    if !first {
                        described.push(' ');
                    }
                    described.push_str(s);
                    first = false;
                }
            }
            if !described.is_empty() {
                tip = tip.label(described);
            }
        }
        let value = self.value.into_iter().map(|c| match c {
            // Wrapping text may shrink below its one-line width, so it wraps inside the box.
            Content::El(e) if style.max_w.is_some() && e.wraps() => e.shrink(),
            Content::El(e) => e,
            Content::Text(s, look) => {
                let (font, ink) = look.unwrap_or((style.font, style.ink));
                // The tooltip's name reads it.
                let t = text(s).font(font).color(ink).a11y_hidden();
                if style.max_w.is_some() { t.wrap().shrink() } else { t }
            }
        });
        let mut body = row().center_y().gap(6.0).children(value);
        if let Some(w) = style.max_w {
            body = body.max_w(w);
        }
        body = body.px(style.padding.0).py(style.padding.1).radius(style.radius).fill(style.fill);
        if let Some((w, c)) = style.border {
            body = body.border(w, c);
        }
        for s in shadows {
            body = body.box_shadow(s);
        }
        let (side, align) = self.placement.split();
        body = body
            .transition(Transition::scale_anchor(0.96, anchor_origin(side, align)))
            .token_motion(style.motion);
        tip.content(body)
    }

    fn into_headless_from_kit(self, k: &Kit) -> crate::headless::Tooltip {
        let m = tooltip_metrics_from_kit(k, self.appearance);
        let elevation = match self.appearance {
            TooltipAppearance::Compact | TooltipAppearance::Large => &k.elevation.floating,
            TooltipAppearance::Standard => &k.elevation.md,
        };
        self.into_headless_inner(m, k.shadow_layers(elevation))
    }

    fn into_headless(self, style: &TooltipStyle) -> crate::headless::Tooltip {
        let m = TooltipMetrics {
            fill: style.fill,
            border: style.border,
            radius: style.radius,
            padding: style.padding,
            max_w: style.max_w,
            font: style.font,
            ink: style.ink,
            motion: style.motion,
        };
        self.into_headless_inner(m, style.shadows.iter().copied())
    }

    pub fn build(self, k: &Kit, layer: &mut Vec<El>) -> El {
        self.into_headless_from_kit(k).build(layer)
    }

    /// Builds with `style` instead of a kit's tokens (the appearance is then up to the style).
    pub fn render(self, style: &TooltipStyle, layer: &mut Vec<El>) -> El {
        self.into_headless(style).build(layer)
    }

    /// Pushes only the open tooltip surface into `layer` without rendering a trigger wrapper, for
    /// tooltips anchored via [`Self::anchor_key`] or [`Self::anchor_rect`]. Does nothing while
    /// closed.
    pub fn build_overlay(self, k: &Kit, layer: &mut Vec<El>) {
        if !self.open {
            return;
        }
        self.into_headless_from_kit(k).build_overlay(layer);
    }

    /// Pushes only the open tooltip surface into `layer` styled with `style`, without rendering a
    /// trigger wrapper. Does nothing while closed.
    pub fn render_overlay(self, style: &TooltipStyle, layer: &mut Vec<El>) {
        if !self.open {
            return;
        }
        self.into_headless(style).build_overlay(layer);
    }
}

#[cfg(test)]
#[path = "overlay_tests.rs"]
mod tests;
