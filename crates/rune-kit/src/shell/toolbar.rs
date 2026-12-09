//! A window's toolbar: leading, centre and trailing slots in a band the window drags by.

use rune::{El, SystemMaterial, row, text};

use crate::Kit;

/// The toolbar band's height, macOS 26's unified toolbar. The traffic lights centre in it when
/// the window places them at y = (48 - 14) / 2 = 17.
pub const TOOLBAR_HEIGHT: f32 = 48.0;

const CONTROL: f32 = 28.0;

/// The toolbar band's height under `k`: [`TOOLBAR_HEIGHT`] at the theme's text size, growing
/// by as much as a regular control grows with [`Kit::text_scale`].
pub fn toolbar_height(k: &Kit) -> f32 {
    TOOLBAR_HEIGHT + k.text_size(CONTROL) - CONTROL
}
/// Padding at the band's ends.
const PAD: f32 = 12.0;
const GAP: f32 = 8.0;
const LEADING_MIN: f32 = 96.0;
const TRAILING_FADE: f32 = 16.0;
const RING_ROOM: f32 = 4.0;
/// High shrink weight paired with `1.0` on the trailing slot: leading yields first down to
/// `LEADING_MIN`, and once it freezes the trailing slot's unit factor keeps the unfrozen shrink
/// sum at `1.0` so Flexbox absorbs the entire remaining overflow without running off the band.
const LEADING_SHRINK: f32 = 16_384.0;

/// A toolbar: `Toolbar::new().leading(..).title("..").trailing(..).build(&kit)`. The band is a
/// window drag region (buttons in it keep their presses) and its centre slot sits in the
/// middle of the band whatever the sides hold.
///
/// When the sides don't fit, a long leading title truncates down to 96 points (scaled by
/// [`Kit::text_scale`]) and keeps that much; past it the trailing slot gives way: items in it
/// that shrink do, and the rest clip at the leading slot's end under a linear fade.
pub struct Toolbar {
    leading: Vec<El>,
    center: Option<El>,
    title: Option<String>,
    trailing: Vec<El>,
    pad: Option<f32>,
    material: Option<SystemMaterial>,
}

impl Toolbar {
    pub fn new() -> Toolbar {
        Toolbar { leading: Vec::new(), center: None, title: None, trailing: Vec::new(), pad: None, material: None }
    }
    pub fn leading(mut self, e: El) -> Self {
        self.leading.push(e);
        self
    }
    pub fn trailing(mut self, e: El) -> Self {
        self.trailing.push(e);
        self
    }
    /// The centre slot. Replaces a [`Toolbar::title`].
    pub fn center(mut self, e: El) -> Self {
        self.center = Some(e);
        self.title = None;
        self
    }
    /// A centred title in the kit's medium UI type.
    pub fn title(mut self, t: impl Into<String>) -> Self {
        self.title = Some(t.into());
        self.center = None;
        self
    }
    /// Backs the band with a system material (macOS blurs what's behind a transparent
    /// window). Elsewhere, and headless, the kit's base background draws instead.
    pub fn material(mut self, m: SystemMaterial) -> Self {
        self.material = Some(m);
        self
    }

    /// The leading padding a `SplitView` works out (traffic lights and its sidebar toggle).
    pub(super) fn padding(mut self, points: f32) -> Self {
        self.pad = Some(points);
        self
    }

    pub fn build(self, k: &Kit) -> El {
        let c = &k.c;
        let pl = self.pad.unwrap_or(PAD);
        let mut band =
            row().key("toolbar").role("toolbar").w_full().h(toolbar_height(k)).pl(pl).pr(PAD).gap(GAP).center_y().window_drag();
        if let Some(t) = &self.title {
            band = band.label(t.clone());
        }
        let center = match (self.center, self.title) {
            (Some(e), _) => Some(e),
            (None, Some(t)) => Some(text(t).key("title").font(k.ty.ui_medium).color(c.text_base).truncate()),
            _ => None,
        };
        if let Some(center) = center {
            // Across the whole band and centred in it, so the sides can differ in width. First,
            // so the side slots draw and take presses above it.
            band = band.child(
                row().key("center").pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)).center().px(96.0).child(center),
            );
        }
        let leading_min = if self.leading.is_empty() { 0.0 } else { k.text_size(LEADING_MIN) };
        let trailing = if self.trailing.is_empty() {
            row().key("trailing").gap(4.0).center_y()
        } else {
            let fade = k.text_size(TRAILING_FADE).max(2.0 * GAP);
            row()
                .key("trailing")
                .gap(4.0)
                .center_y()
                .justify_end()
                .self_stretch()
                .shrink()
                .min_w(0.0)
                .pl(fade)
                .ml(-2.0 * GAP)
                .pr(RING_ROOM)
                .mr(-RING_ROOM)
                .clip_fade_linear(fade, 0.0, 0.0, 0.0)
                .children(self.trailing)
        };
        band = band
            .child(
                row()
                    .key("leading")
                    .gap(4.0)
                    .center_y()
                    .shrink_by(LEADING_SHRINK)
                    .min_w(leading_min)
                    .children(self.leading),
            )
            .child(row().key("spacer").grow(1.0).a11y_hidden())
            .child(trailing);
        if let Some(m) = self.material {
            band = band.system_material(m).fill(c.bg_base);
        }
        band
    }
}

impl Default for Toolbar {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
#[path = "toolbar_tests.rs"]
mod tests;
