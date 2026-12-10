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
pub use math::{
    circular_delta, edge_enabled_index, project_landing_offset, snap_nearest_index, step_enabled_index, wrap_offset,
};
pub use picker::WheelPicker;
pub use state::{WheelPhase, WheelPickerState};
pub use time::{TimeWheel, TimeWheelState, minute_options, normalize_minute_step, snap_minute_step};

#[inline]
pub(crate) fn format_two_digits(n: u8) -> String {
    if n < 100 {
        let mut s = String::with_capacity(2);
        s.push((b'0' + n / 10) as char);
        s.push((b'0' + n % 10) as char);
        s
    } else {
        format!("{n:02}")
    }
}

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
        Self { fill: None, border: None, border_width: 1.0, radius: None, backdrop_blur: 0.0, inset_x: 2.0 }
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

/// Shared visual and interaction options forwarded across [`WheelPicker`], [`DateWheel`], and
/// [`TimeWheel`].
#[derive(Clone, Copy, Debug)]
pub(super) struct WheelChrome {
    pub(super) item_height: f32,
    pub(super) visible_count: usize,
    pub(super) haptics: bool,
    pub(super) tilt: bool,
    pub(super) fade: bool,
    pub(super) fade_surface: Option<Color>,
    pub(super) indicator: WheelIndicatorStyle,
    pub(super) momentum_poll: bool,
    pub(super) reduced_motion: bool,
    pub(super) role: WheelRole,
    pub(super) visual_state: crate::State,
}

impl Default for WheelChrome {
    fn default() -> Self {
        Self {
            item_height: DEFAULT_ITEM_HEIGHT,
            visible_count: DEFAULT_VISIBLE_COUNT,
            haptics: true,
            tilt: false,
            fade: true,
            fade_surface: None,
            indicator: WheelIndicatorStyle::default(),
            momentum_poll: false,
            reduced_motion: false,
            role: WheelRole::SpinButton,
            visual_state: crate::State::Rest,
        }
    }
}

impl WheelChrome {
    pub(super) fn apply_to_picker<'a, T: Clone + PartialEq + 'static>(
        &self,
        mut picker: WheelPicker<'a, T>,
    ) -> WheelPicker<'a, T> {
        picker.chrome = *self;
        picker
    }
}

macro_rules! wheel_chrome_setters {
    ($field:ident; $(#[$state_doc:meta])* ; $(#[$disabled_doc:meta])*) => {
        /// Height of each row in logical points (default `44.0`, clamped to `16.0..=200.0`).
        pub fn item_height(mut self, height: f32) -> Self {
            self.$field.item_height = super::sanitize_item_height(height);
            self
        }

        /// Number of visible rows (default `5`; even values are rounded up to the next odd count
        /// in `1..=15` so one row sits cleanly centered in the band).
        pub fn visible_count(mut self, count: usize) -> Self {
            self.$field.visible_count = super::sanitize_visible_count(count);
            self
        }

        /// Enables `Haptic::Selection` ticks when crossing rows (default `true`).
        pub fn haptics(mut self, enabled: bool) -> Self {
            self.$field.haptics = enabled;
            self
        }

        /// Enables a 2D cylinder tilt approximation (cosine vertical foreshortening and curved
        /// spacing) for an iOS drum feel without requiring 3D shaders. Default `false`.
        pub fn tilt(mut self, enabled: bool) -> Self {
            self.$field.tilt = enabled;
            self
        }

        /// Enables top and bottom edge fade masks (default `true`, alpha `clip_fade_linear`
        /// unless [`Self::fade_surface`] is set).
        pub fn fade(mut self, enabled: bool) -> Self {
            self.$field.fade = enabled;
            self
        }

        /// Draws top and bottom opaque-to-transparent fade gradients in `surface` colour instead
        /// of the default alpha `clip_fade_linear` mask.
        pub fn fade_surface(mut self, surface: rune::Color) -> Self {
            self.$field.fade_surface = Some(surface);
            self.$field.fade = true;
            self
        }

        /// Customizes the center selection indicator band (radius, fill, border, optional glass
        /// blur).
        pub fn indicator(mut self, style: super::WheelIndicatorStyle) -> Self {
            self.$field.indicator = style;
            self
        }

        /// When `true`, drag releases and trackpad ends leave state in
        /// [`WheelPhase::Settling`](crate::WheelPhase::Settling) and schedule
        /// [`Tx::wake_at`](rune::Tx::wake_at) for per-frame `poll` glides. When `false`
        /// (default), releases snap directly to the projected fling row and fire `on_change` at
        /// once.
        pub fn momentum_poll(mut self, enabled: bool) -> Self {
            self.$field.momentum_poll = enabled;
            self
        }

        /// Disables settling animations (snapping directly even when `momentum_poll` is `true`).
        pub fn reduced_motion(mut self, reduced: bool) -> Self {
            self.$field.reduced_motion = reduced;
            self
        }

        /// Sets the AccessKit role (`SpinButton` by default, or `ListBox`).
        pub fn role(mut self, role: super::WheelRole) -> Self {
            self.$field.role = role;
            self
        }

        $(#[$state_doc])*
        pub fn state(mut self, state: crate::State) -> Self {
            self.$field.visual_state = state;
            self
        }

        $(#[$disabled_doc])*
        pub fn disabled(mut self, disabled: bool) -> Self {
            if disabled {
                self.$field.visual_state = crate::State::Disabled;
            }
            self
        }
    };
}
pub(super) use wheel_chrome_setters;

macro_rules! wheel_callback_setters {
    (
        state: $StateTy:ty,
        value: $ValueTy:ty;
        edit_doc: $(#[$edit_doc:meta])*;
        change_doc: $(#[$change_doc:meta])*;
    ) => {
        $(#[$edit_doc])*
        pub fn on_edit<S: 'static>(
            mut self,
            f: impl for<'s> Fn(&'s mut S) -> &'s mut $StateTy + 'static,
        ) -> Self {
            self.lens = Some(std::rc::Rc::new(move |s: rune::StateAccess<'_>| {
                s.cast::<S>().map(&f)
            }));
            self
        }

        $(#[$change_doc])*
        pub fn on_change<S: 'static>(self, f: impl Fn(&mut S, $ValueTy) + 'static) -> Self {
            self.on_change_tx(move |s: &mut S, v, _| f(s, v))
        }

        /// [`Self::on_change`] with access to [`Tx`](rune::Tx).
        pub fn on_change_tx<S: 'static>(
            mut self,
            f: impl Fn(&mut S, $ValueTy, &mut rune::Tx) + 'static,
        ) -> Self {
            self.on_change = Some(std::rc::Rc::new(
                move |s: rune::StateAccess<'_>, v: $ValueTy, tx: &mut rune::Tx| {
                    if let Some(app) = s.cast::<S>() {
                        f(app, v, tx);
                    }
                },
            ));
            self
        }
    };
}
pub(super) use wheel_callback_setters;

macro_rules! wheel_composite_setters {
    (
        value: $ValueTy:ty;
        min_doc: $(#[$min_doc:meta])*;
        max_doc: $(#[$max_doc:meta])*;
        range_doc: $(#[$range_doc:meta])*;
        nonblank: [ $( $(#[$nb_doc:meta])* $nb_name:ident ),* $(,)? ]
    ) => {
        $(#[$min_doc])*
        pub fn min(mut self, min: $ValueTy) -> Self {
            self.min = Some(min);
            self
        }

        $(#[$max_doc])*
        pub fn max(mut self, max: $ValueTy) -> Self {
            self.max = Some(max);
            self
        }

        $(#[$range_doc])*
        pub fn range(mut self, range: std::ops::RangeInclusive<$ValueTy>) -> Self {
            self.min = Some(*range.start());
            self.max = Some(*range.end());
            self
        }

        /// Horizontal gap between wheel columns in logical points.
        pub fn gap(mut self, gap: f32) -> Self {
            if gap.is_finite() {
                self.gap = gap.max(0.0);
            }
            self
        }

        $(
            $(#[$nb_doc])*
            pub fn $nb_name(mut self, value: impl Into<String>) -> Self {
                if let Some(v) = crate::nonblank(value) {
                    self.$nb_name = v;
                }
                self
            }
        )*
    };
}
pub(super) use wheel_composite_setters;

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
