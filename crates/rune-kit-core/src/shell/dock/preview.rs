//! [`DockDropPreview`]: the standalone `Kit`-styled drop-zone overlay for a [`DockEdge`].

use rune::{Color, El, Transition, el};

use super::{
    DEFAULT_LEAF_SPLIT_RATIO, DEFAULT_PREVIEW_BORDER_WIDTH, DEFAULT_PREVIEW_INSET, DockEdge, clamp_dock_ratio,
    sanitize_nonneg,
};
use crate::Kit;

const DEFAULT_PREVIEW_FILL_ALPHA: f32 = 0.14;
const DEFAULT_PREVIEW_KEY: &str = "dock-drop-preview";


/// Standalone `Kit`-styled drop-zone preview overlay for a [`DockEdge`].
///
/// Mount inside any pane or workspace wrapper after its content child. Uses physical edge pinning
/// and fractional sizing so it paints accurately on the first frame without RTL inversion, and
/// takes no ordinary pointer hits (`a11y_hidden`).
pub struct DockDropPreview {
    edge: DockEdge,
    fraction: f32,
    inset: f32,
    fill: Option<Color>,
    border_color: Option<Color>,
    border_width: f32,
    radius: Option<f32>,
    key: Option<String>,
}

impl DockDropPreview {
    /// Creates a drop-zone preview overlay highlighting `edge`.
    pub fn new(edge: DockEdge) -> Self {
        Self {
            edge,
            fraction: DEFAULT_LEAF_SPLIT_RATIO,
            inset: DEFAULT_PREVIEW_INSET,
            fill: None,
            border_color: None,
            border_width: DEFAULT_PREVIEW_BORDER_WIDTH,
            radius: None,
            key: None,
        }
    }
    /// Sets the element key of the overlay wrapper (default `"dock-drop-preview"`).
    pub fn key(mut self, key: impl Into<String>) -> Self { self.key = Some(key.into()); self }
    /// Sets the fractional width (`Left`/`Right`) or height (`Top`/`Bottom`) covered (`0.0..=1.0`).
    pub fn fraction(mut self, fraction: f32) -> Self { self.fraction = clamp_dock_ratio(fraction, 0.0, 1.0); self }
    /// Sets the inner padding inset in logical points around the highlight box (default `4.0`).
    pub fn inset(mut self, points: f32) -> Self { self.inset = sanitize_nonneg(points, DEFAULT_PREVIEW_INSET); self }
    /// Overrides the translucent fill colour (default `kit.c.bg_accent.alpha(0.14)`).
    pub fn fill(mut self, color: Color) -> Self { self.fill = Some(color); self }
    /// Overrides the border colour (default `kit.c.border_focus`).
    pub fn border_color(mut self, color: Color) -> Self { self.border_color = Some(color); self }
    /// Overrides the border thickness in logical points (default `2.0`).
    pub fn border_width(mut self, points: f32) -> Self {
        self.border_width = sanitize_nonneg(points, DEFAULT_PREVIEW_BORDER_WIDTH);
        self
    }
    /// Overrides the corner radius in logical points (default `kit.radius.md`).
    pub fn radius(mut self, points: f32) -> Self { self.radius = Some(sanitize_nonneg(points, 0.0)); self }

    /// Builds the non-hit-tested preview overlay element using semantic tokens from `k`.
    pub fn build(self, k: &Kit) -> El {
        let key = self.key.unwrap_or_else(|| DEFAULT_PREVIEW_KEY.to_owned());
        let fill = self.fill.unwrap_or_else(|| k.c.bg_accent.alpha(DEFAULT_PREVIEW_FILL_ALPHA));
        let border_color = self.border_color.unwrap_or(k.c.border_focus);
        let radius = self.radius.unwrap_or(k.radius.md);
        let frac = self.fraction;

        let slot = match self.edge {
            DockEdge::Left => el().pin(Some(0.0), Some(0.0), None, Some(0.0)).w_frac(frac),
            DockEdge::Right => el().pin(None, Some(0.0), Some(0.0), Some(0.0)).w_frac(frac),
            DockEdge::Top => el().pin(Some(0.0), Some(0.0), Some(0.0), None).h_frac(frac),
            DockEdge::Bottom => el().pin(Some(0.0), None, Some(0.0), Some(0.0)).h_frac(frac),
            DockEdge::Center => el().pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)),
        };

        let mut highlight = el()
            .key([key.as_str(), "-fill"].concat())
            .w_full()
            .h_full()
            .fill(fill)
            .radius(radius)
            .a11y_hidden()
            .transition(Transition::none());
        if self.border_width > 0.0 {
            highlight = highlight.border(self.border_width, border_color);
        }
        slot.key(key).padding(self.inset).a11y_hidden().transition(Transition::none()).child(highlight)
    }
}
