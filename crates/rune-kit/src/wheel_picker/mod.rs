//! Touch-friendly snapping vertical scroll wheel ([`WheelPicker`]) and calendar/clock composites
//! ([`DateWheel`], [`TimeWheel`]) backed by [`DateValue`](crate::DateValue) and
//! [`TimeValue`](crate::TimeValue).
//!
//! Each wheel stores its scroll offset, drag tracking, momentum glide, and typeahead buffer in an
//! explicit app-owned state struct ([`WheelPickerState`], [`DateWheelState`], [`TimeWheelState`])
//! bound with `.on_edit(..)`, avoiding hidden `thread_local!` caches.
//!
//! - **Touch and pointer physics:** vertical drags are claimed via
//!   [`El::claims_drag_axis(false)`](rune::El::claims_drag_axis) so dragging a wheel inside a
//!   vertical scroll view turns the wheel instead of scrolling the page, while horizontal pans pass
//!   through. Tapping a visible row selects it.
//! - **Momentum and snap:** by default (`momentum_poll(false)`), drag releases project the fling
//!   landing row from pointer velocity, snap to the nearest enabled option, emit
//!   [`Haptic::Selection`](rune::Haptic::Selection) when crossing rows, and fire `on_change`
//!   without requiring an app `poll` hook. Opt into `.momentum_poll(true)` and call
//!   [`WheelPickerState::poll`] (or [`DateWheelState::poll`] / [`TimeWheelState::poll`]) on frame
//!   wakes for per-frame glides driven by [`Tx::wake_at`](rune::Tx::wake_at) with per-row haptics
//!   and settle-time callbacks.
//! - **2D cylinder look and fades:** rows fade and shrink with distance from the center band (with
//!   optional `.tilt(true)` cosine vertical foreshortening for an iOS-style drum without 3D shader
//!   changes). Top and bottom edge fades default to alpha
//!   [`El::clip_fade_linear`](rune::El::clip_fade_linear) so wheels sit over any surface or frosted
//!   sheet, with optional `.fade_surface(color)` opaque gradient masks.
//! - **Accessibility and contrast:** defaults to `role="spinbutton"` (`Increment` / `Decrement` /
//!   `SetValue` actions, value text, label) for VoiceOver/TalkBack/AccessKit adjustable controls,
//!   or `role="listbox"` with `role="option"` children via `.role(WheelRole::ListBox)`. Under
//!   [`Kit::increased_contrast`](crate::Kit::increased_contrast) or forced-colors themes
//!   ([`Kit::forced`](crate::Kit::forced)), row opacity floors, indicator borders, and selected
//!   label contrast automatically adapt.

mod date;
mod handlers;
mod math;
mod picker;
mod state;
mod time;

#[cfg(test)]
mod tests;

use rune::{Color, TextStyle};

pub use date::{DateWheel, DateWheelState, clamp_date_to_range};
pub use picker::WheelPicker;
pub use math::{
    circular_delta, edge_enabled_index, project_landing_offset, snap_nearest_index,
    step_enabled_index, wrap_offset,
};
pub use state::{WheelPhase, WheelPickerState};
pub use time::{
    TimeWheel, TimeWheelState, minute_options, normalize_minute_step, snap_minute_step,
};

/// Default row height in logical points (`44.0`, matching standard touch target size).
pub const DEFAULT_ITEM_HEIGHT: f32 = 44.0;

/// Default number of visible rows in a wheel (odd so one row centers cleanly in the band).
pub const DEFAULT_VISIBLE_COUNT: usize = 5;

/// Default inclusive minimum year used by [`DateWheel`] when no explicit bound is provided.
pub const DEFAULT_MIN_YEAR: i32 = 1900;

/// Default inclusive maximum year used by [`DateWheel`] when no explicit bound is provided.
pub const DEFAULT_MAX_YEAR: i32 = 2100;

/// One selectable entry inside a [`WheelPicker`].
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct WheelOption<T> {
    /// Domain value emitted by `on_change` when this row is selected.
    pub value: T,
    /// Display and accessibility label shown for this row.
    pub label: String,
    /// When `true`, the row renders dimmed and is skipped by snapping, keyboard stepping,
    /// wheel scrolling, typeahead, and pointer taps.
    pub disabled: bool,
}

impl<T> WheelOption<T> {
    /// Creates an enabled wheel option with `value` and `label`.
    pub fn new(value: T, label: impl Into<String>) -> Self {
        Self { value, label: label.into(), disabled: false }
    }

    /// Marks this option disabled (`true`) or enabled (`false`).
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
}

/// Per-row visual metrics passed to custom [`WheelPicker::render_item`] callbacks.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RowLook {
    /// Signed distance from the center band in row units (`0.0` = centered, negative = above,
    /// positive = below).
    pub distance: f32,
    /// Unsigned distance from the center band in row units (`distance.abs()`).
    pub abs_distance: f32,
    /// Normalized distance across the visible half-span (`0.0` at center, `1.0` at outer visible
    /// edge, `> 1.0` inside the overscan row).
    pub normalized: f32,
    /// Whether this row is currently the centered active item.
    pub selected: bool,
    /// Whether this option is disabled.
    pub disabled: bool,
    /// Resolved row opacity (`0.0..=1.0`), respecting Increase Contrast floors.
    pub opacity: f32,
    /// Resolved uniform scale factor (`<= 1.0`).
    pub scale: f32,
    /// Resolved vertical compression factor (`1.0` without `.tilt(true)`, cosine-foreshortened
    /// toward the edges when `.tilt(true)` is enabled).
    pub vertical_scale: f32,
}

/// Accessibility role exposed by a [`WheelPicker`] column.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum WheelRole {
    /// `role="spinbutton"` with `a11y_value`, numeric index range, and AccessKit `Increment` /
    /// `Decrement` / `SetValue` actions (wired to iOS UIKit adjustable traits). Default.
    #[default]
    SpinButton,
    /// `role="listbox"` containing `role="option"` visible rows with selected and disabled states.
    ListBox,
}

/// Optional styling overrides for the center selection band behind the active row.
///
/// Unset fields read semantic tokens from [`Kit`](crate::Kit) (`c.layer_02`, `c.border_muted`,
/// `radius.md`), and automatically strengthen under Increase Contrast and forced-colors themes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WheelIndicatorStyle {
    /// Background fill for the selection band (`None` uses `Kit::c.layer_02`).
    pub fill: Option<Color>,
    /// Border stroke colour (`None` uses `Kit::c.border_muted`, or `c.border_strong` under Increase
    /// Contrast).
    pub border: Option<Color>,
    /// Border stroke width in logical points (default `1.0`).
    pub border_width: f32,
    /// Corner radius in logical points (`None` uses `Kit::radius.md`).
    pub radius: Option<f32>,
    /// Optional backdrop blur sigma in logical points for frosted/glass indicators (default `0.0`).
    pub backdrop_blur: f32,
    /// Horizontal inset from the wheel's left and right edges in logical points (default `2.0`).
    pub inset_x: f32,
}

impl Default for WheelIndicatorStyle {
    fn default() -> Self {
        Self {
            fill: None,
            border: None,
            border_width: 1.0,
            radius: None,
            backdrop_blur: 0.0,
            inset_x: 2.0,
        }
    }
}

impl WheelIndicatorStyle {
    /// Default theme-derived indicator style.
    pub fn new() -> Self {
        Self::default()
    }

    /// Convenience preset enabling a frosted backdrop blur behind the center band.
    pub fn glass(sigma: f32) -> Self {
        Self { backdrop_blur: sigma.max(0.0), ..Self::default() }
    }

    pub fn fill(mut self, color: Color) -> Self {
        self.fill = Some(color);
        self
    }

    pub fn border(mut self, color: Color) -> Self {
        self.border = Some(color);
        self
    }

    pub fn border_width(mut self, width: f32) -> Self {
        self.border_width = if width.is_finite() { width.max(0.0) } else { 1.0 };
        self
    }

    pub fn radius(mut self, radius: f32) -> Self {
        self.radius = radius.is_finite().then_some(radius.max(0.0));
        self
    }

    pub fn backdrop_blur(mut self, sigma: f32) -> Self {
        self.backdrop_blur = if sigma.is_finite() { sigma.max(0.0) } else { 0.0 };
        self
    }

    pub fn inset_x(mut self, inset: f32) -> Self {
        self.inset_x = if inset.is_finite() { inset.max(0.0) } else { 0.0 };
        self
    }
}

pub(crate) fn sanitize_item_height(h: f32) -> f32 {
    if h.is_finite() { h.clamp(16.0, 200.0) } else { DEFAULT_ITEM_HEIGHT }
}

pub(crate) fn sanitize_visible_count(count: usize) -> usize {
    let clamped = count.clamp(1, 15);
    if clamped & 1 == 0 { clamped + 1 } else { clamped }
}

pub(crate) fn tabular(t: TextStyle) -> TextStyle {
    if t.features.is_empty() { t.features("'tnum' 1") } else { t }
}

pub(crate) fn is_unmodified_text(mods: rune::Mods) -> bool {
    !mods.cmd && !mods.ctrl && !mods.alt && !mods.logo
}