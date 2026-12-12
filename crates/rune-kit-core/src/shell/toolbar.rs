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
/// window drag region (buttons in it keep their presses).
///
/// When [`Toolbar::title`] or [`Toolbar::center`] is set, the centre slot stays geometrically
/// centred across the band whenever room allows, shifts gently into open space when one side is
/// wider, and shrinks cleanly between the leading and trailing groups instead of overlapping
/// controls or pushing them off the band. Use [`Toolbar::label`] to set the toolbar landmark's
/// accessible name when providing a custom centre element (or overriding [`Toolbar::title`]).
///
/// Without a centre slot, when the sides don't fit, a long leading title truncates down to 96
/// points (scaled by [`Kit::text_scale`]) and keeps that much; past it the trailing slot gives
/// way: items in it that shrink do, and the rest clip at the leading slot's end under a linear
/// fade.
pub struct Toolbar {
    leading: Vec<El>,
    center: Option<El>,
    title: Option<String>,
    label: Option<String>,
    trailing: Vec<El>,
    pad: Option<f32>,
    material: Option<SystemMaterial>,
}

impl Toolbar {
    pub fn new() -> Toolbar {
        Toolbar {
            leading: Vec::new(),
            center: None,
            title: None,
            label: None,
            trailing: Vec::new(),
            pad: None,
            material: None,
        }
    }
    pub fn leading(mut self, e: El) -> Self {
        self.leading.push(e);
        self
    }
    pub fn trailing(mut self, e: El) -> Self {
        self.trailing.push(e);
        self
    }
    /// The centre slot, placed in the flexible space between the leading and trailing groups:
    /// centred geometrically across the band whenever room allows, then shrinking cleanly instead
    /// of overlapping side controls or pushing them off the band. Replaces a [`Toolbar::title`].
    ///
    /// Pair with [`Toolbar::label`] to keep an accessible name on the toolbar landmark.
    pub fn center(mut self, e: El) -> Self {
        self.center = Some(e);
        self.title = None;
        self
    }
    /// A centred title in the kit's medium UI type that clears the leading and trailing groups
    /// and truncates when squeezed. Also supplies the toolbar's accessible name unless
    /// [`Toolbar::label`] is set. Replaces a [`Toolbar::center`].
    pub fn title(mut self, t: impl Into<String>) -> Self {
        self.title = Some(t.into());
        self.center = None;
        self
    }
    /// Sets the accessible name on the toolbar landmark (`role("toolbar")`).
    ///
    /// Use this when [`Toolbar::center`] supplies a custom element (replacing [`Toolbar::title`])
    /// or to override the title's spoken name. Blank strings clear the explicit label so any
    /// [`Toolbar::title`] supplies the fallback name.
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = crate::nonblank(label);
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
        let a11y_label = self.label.or_else(|| self.title.clone());
        let center = match (self.center, self.title) {
            (Some(e), _) => Some(e),
            (None, Some(t)) => Some(text(t).key("title").font(k.ty.ui_medium).color(c.text_base).truncate()),
            _ => None,
        };
        let mut band = if let Some(center) = center {
            // Equal-growing, non-shrinking wings with zero padding of their own (so both flex
            // from base size 0 while their inner `leading` / `trailing` rows enforce
            // `min-width: auto` for edge padding and side controls). The centre sits at W / 2
            // whenever room allows, yields gently when one side is wider, and shrinks cleanly
            // without overlapping or pushing side controls off the band.
            let leading_wing = row()
                .grow(1.0)
                .shrink_by(0.0)
                .h_full()
                .center_y()
                .child(row().key("leading").h_full().pl(pl).gap(4.0).center_y().children(self.leading));
            let center_slot = row()
                .key("center")
                .shrink()
                .min_w(0.0)
                .h_full()
                .center()
                .child(center.shrink());
            let trailing_wing = row()
                .grow(1.0)
                .shrink_by(0.0)
                .h_full()
                .justify_end()
                .center_y()
                .child(row().key("trailing").h_full().pr(PAD).gap(4.0).center_y().children(self.trailing));
            row()
                .key("toolbar")
                .role("toolbar")
                .w_full()
                .h(toolbar_height(k))
                .gap(GAP)
                .center_y()
                .window_drag()
                .child(leading_wing)
                .child(center_slot)
                .child(trailing_wing)
        } else {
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
            row()
                .key("toolbar")
                .role("toolbar")
                .w_full()
                .h(toolbar_height(k))
                .pl(pl)
                .pr(PAD)
                .gap(GAP)
                .center_y()
                .window_drag()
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
                .child(trailing)
        };
        if let Some(label) = a11y_label {
            band = band.label(label);
        }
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
