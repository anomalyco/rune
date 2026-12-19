//! Interactive form and action controls.

use rune::{Color, El, TextStyle, col, text};

/// Generates inherent `state` and `disabled` setters for controls backed by a [`crate::State`]
/// field. Keeps exact inherent method signatures, doc comments, and zero trait imports for callers.
macro_rules! state_setters {
    ($(#[$state_doc:meta])*) => {
        $(#[$state_doc])*
        pub fn state(mut self, s: State) -> Self {
            self.state = s;
            self
        }
        pub fn disabled(mut self, d: bool) -> Self {
            if d {
                self.state = State::Disabled;
            }
            self
        }
    };
    ($field:ident; $(#[$state_doc:meta])* ; $(#[$disabled_doc:meta])*) => {
        $(#[$state_doc])*
        pub fn state(mut self, state: State) -> Self {
            self.$field = state;
            self
        }
        $(#[$disabled_doc])*
        pub fn disabled(mut self, disabled: bool) -> Self {
            if disabled {
                self.$field = State::Disabled;
            }
            self
        }
    };
}
pub(crate) use state_setters;

/// Accessibility and typography settings for a choice or toggle control's label and description.
pub(crate) struct LabelSpec<'a> {
    pub(crate) label: Option<(&'a str, TextStyle, Color)>,
    pub(crate) hide_label: bool,
    pub(crate) desc: Option<(&'a str, TextStyle, Color)>,
}

/// Attaches accessible `label` / `description` to `root` and returns the optional visible
/// `(label, description)` text elements (before layout wrapping or `a11y_hidden`).
pub(crate) fn label_texts(mut root: El, spec: LabelSpec<'_>) -> (El, Option<El>, Option<El>) {
    if let Some((l, ..)) = spec.label {
        root = root.label(l);
    }
    if let Some((d, ..)) = spec.desc {
        root = root.description(d);
    }
    let label_el = spec
        .label
        .filter(|_| !spec.hide_label)
        .map(|(l, font, color)| text(l).key("label").font(font).color(color));
    let desc_el = spec
        .desc
        .map(|(d, font, color)| text(d).key("description").font(font).color(color).wrap());
    (root, label_el, desc_el)
}

/// Attaches accessible `label` / `description` to `root` and builds a stacked
/// `col().key(key).shrink().a11y_hidden()` containing any visible label and description texts.
pub(crate) fn label_block(root: El, key: &'static str, gap: f32, spec: LabelSpec<'_>) -> (El, El) {
    let (root, label_el, desc_el) = label_texts(root, spec);
    let mut block = col().key(key).shrink().a11y_hidden();
    if gap > 0.0 {
        block = block.gap(gap);
    }
    if let Some(l) = label_el {
        block = block.child(l);
    }
    if let Some(d) = desc_el {
        block = block.child(d);
    }
    (root, block)
}

/// Returns `Some(points.max(1.0))` for finite values, or `None` for `NaN` / `±inf`.
#[inline]
pub(crate) fn finite_pos(points: f32) -> Option<f32> {
    points.is_finite().then_some(points.max(1.0))
}

/// Sanitizes an optional point width: finite `Some(w)` clamps to at least `1.0`, non-finite
/// `Some(w)` falls back to `fallback`, and `None` stays `None` to fill the parent.
#[inline]
pub(crate) fn sanitize_opt_width(width: Option<f32>, fallback: Option<f32>) -> Option<f32> {
    match width {
        Some(w) => finite_pos(w).or(fallback),
        None => None,
    }
}

pub(crate) mod actions;
pub(crate) mod checkbox;
#[cfg(feature = "extra-widgets")]
pub(crate) mod color_picker;
#[cfg(feature = "extra-widgets")]
pub(crate) mod copy_button;
pub(crate) mod date_picker;
pub(crate) mod field;
#[cfg(feature = "extra-widgets")]
pub(crate) mod find_bar;
pub(crate) mod link;
pub(crate) mod number_field;
pub(crate) mod radio;
#[cfg(feature = "extra-widgets")]
pub(crate) mod range_slider;
pub(crate) mod segmented;
#[cfg(feature = "extra-widgets")]
pub(crate) mod shortcut_recorder;
pub(crate) mod slider;
pub(crate) mod switch;
pub(crate) mod text_input;
pub(crate) mod time_field;

#[cfg(test)]
mod disabled_cursor_tests;
#[cfg(test)]
mod text_drag_tests;
