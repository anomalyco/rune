//! Segmented local time input ([`TimeField`]) and combined date-time input ([`DateTimeField`]).
//!
//! Each editable part (hour, minute, optional second, optional AM/PM, and year/month/day in
//! `DateTimeField`) is a focusable `role="spinbutton"` inside a `role="group"` field shell
//! styled with [`Kit::field_metrics`](crate::Kit). Supports direct digit typing with
//! auto-advance and clamping, `Up`/`Down`/`PageUp`/`PageDown`/`Home`/`End` stepping,
//! `Left`/`Right` and `Tab`/`Shift+Tab` segment navigation, optional `min`/`max` bounds, and
//! AccessKit `Increment`/`Decrement`/`SetValue` actions.

pub(crate) mod bind;
mod date_time;
mod dt_state;
pub(crate) mod machine;
mod picker;
pub(crate) mod segment_ui;
mod state;
pub(crate) mod value;
mod wiring;

use std::ops::RangeInclusive;
use std::rc::Rc;

use rune::{Direction, El, Key, KeyEvent, TextStyle, Tx, el, row};

use self::bind::{Bind, Erased, FocusFn, KeyFn, LensFn, ValueFn, erase_lens, state, typed};
use self::machine::{EditEffect, EditEvent, TimeSegment, TimeSpec, neighbor, step, time_segments};
use self::segment_ui::{SegmentProps, build_segment, field_colors_and_height, leading_icon, seg_key, separator};
use crate::controls::text_input::field_shell;
use crate::{Kit, State, glyphs};

pub use date_time::DateTimeField;
pub use dt_state::DateTimeFieldState;
pub use state::TimeFieldState;
pub use value::{DateOrder, DateTimeValue, DateValue, HourCycle, ParseDateTimeError, TimeValue, Weekday};

/// Segmented local time field (`role="group"` containing `role="spinbutton"` parts), styled with
/// [`Kit::field_metrics`](crate::Kit).
///
/// Supports 24-hour (`00:00`) and 12-hour (`12:00 AM`) modes, optional seconds, direct digit
/// typing with auto-advance and clamping, `Up`/`Down`/`PageUp`/`PageDown`/`Home`/`End` stepping,
/// `Left`/`Right` and `Tab`/`Shift+Tab` segment navigation, optional `min`/`max` bounds, and
/// AccessKit `SpinButton` semantics.
///
/// Wrap in [`crate::Field`] and pass `.width(None)` for a visible form label and help text;
/// [`Self::label`] and [`Self::description`] are accessibility-only, matching [`crate::TextInput`]
/// and [`crate::NumberField`].
///
/// ```
/// # use rune_kit::{HourCycle, Kit, TimeField, TimeFieldState, TimeValue};
/// struct App { start: TimeFieldState }
/// # let s = App { start: TimeFieldState::new(TimeValue::hm(9, 30)) };
/// # let k = &Kit::neutral(true);
/// let el = TimeField::new(&s.start)
///     .label("Start time")
///     .hour_cycle(HourCycle::H12)
///     .on_edit(|s: &mut App| &mut s.start)
///     .build(k);
/// # let _ = el;
/// ```
pub struct TimeField {
    state: TimeFieldState,
    key: Option<String>,
    cycle: HourCycle,
    show_seconds: bool,
    minute_step: u8,
    second_step: u8,
    min: Option<TimeValue>,
    max: Option<TimeValue>,
    allow_empty: bool,
    leading_icon: bool,
    label: Option<String>,
    description: Option<String>,
    large: bool,
    style: Option<TextStyle>,
    height: Option<f32>,
    width: Option<f32>,
    plain: bool,
    invalid: bool,
    read_only: bool,
    visual_state: State,
    lens: Option<LensFn<TimeFieldState>>,
    on_change: Option<ValueFn<TimeValue>>,
    on_commit: Option<ValueFn<TimeValue>>,
    on_focus_change: Option<FocusFn>,
    on_key: Option<KeyFn>,
    bind: Option<Rc<dyn Bind>>,
}

impl TimeField {
    /// Creates a time field displaying `state`. Defaults to [`HourCycle::H24`], minute precision
    /// (`show_seconds(false)`), `allow_empty(true)`, and width `None` (hug/fill container; pass
    /// `.width(Some(pts))` for a fixed width).
    pub fn new(state: &TimeFieldState) -> TimeField {
        TimeField {
            state: state.clone(),
            key: None,
            cycle: HourCycle::H24,
            show_seconds: false,
            minute_step: 1,
            second_step: 1,
            min: None,
            max: None,
            allow_empty: true,
            leading_icon: true,
            label: None,
            description: None,
            large: false,
            style: None,
            height: None,
            width: Some(140.0),
            plain: false,
            invalid: false,
            read_only: false,
            visual_state: State::Rest,
            lens: None,
            on_change: None,
            on_commit: None,
            on_focus_change: None,
            on_key: None,
            bind: None,
        }
    }

    /// Sets an explicit key prefix for this field and its inner segments (`"{key}-hour"`,
    /// `"{key}-minute"`, `"{key}-second"`, `"{key}-period"`).
    pub fn key(mut self, key: impl Into<String>) -> Self {
        self.key = Some(key.into());
        self
    }

    /// Sets the 12-hour or 24-hour display and entry cycle (default [`HourCycle::H24`]).
    /// Switching cycles preserves the underlying [`TimeValue`].
    pub fn hour_cycle(mut self, cycle: HourCycle) -> Self {
        self.cycle = cycle;
        self
    }

    /// Shorthand for selecting 12-hour (`true`) vs 24-hour (`false`) mode.
    pub fn hour_12(mut self, use_12_hour: bool) -> Self {
        self.cycle = if use_12_hour { HourCycle::H12 } else { HourCycle::H24 };
        self
    }

    /// Shows or hides the seconds segment (`HH:MM:SS`). Default `false`.
    pub fn show_seconds(mut self, show: bool) -> Self {
        self.show_seconds = show;
        self
    }

    /// Sets the minute increment used by `Up`/`Down` stepping (clamped to `1..=59`, default `1`).
    pub fn minute_step(mut self, step: u8) -> Self {
        self.minute_step = step;
        self
    }

    /// Sets the second increment used by `Up`/`Down` stepping (clamped to `1..=59`, default `1`).
    pub fn second_step(mut self, step: u8) -> Self {
        self.second_step = step;
        self
    }

    /// Sets the inclusive minimum valid time.
    pub fn min(mut self, min: TimeValue) -> Self {
        self.min = Some(min);
        self
    }

    /// Sets the inclusive maximum valid time.
    pub fn max(mut self, max: TimeValue) -> Self {
        self.max = Some(max);
        self
    }

    /// Sets both inclusive minimum and maximum time bounds.
    pub fn range(mut self, range: RangeInclusive<TimeValue>) -> Self {
        self.min = Some(*range.start());
        self.max = Some(*range.end());
        self
    }

    /// Whether clearing a segment produces `None` (default `true`). When `false`, committing an
    /// incomplete field restores the last accepted time.
    pub fn allow_empty(mut self, allow: bool) -> Self {
        self.allow_empty = allow;
        self
    }

    /// Shows or hides the leading clock icon (default `true`).
    pub fn leading_icon(mut self, show: bool) -> Self {
        self.leading_icon = show;
        self
    }

    /// Accessible name for the outer `group` (not drawn; wrap in [`crate::Field`] for a visible
    /// label).
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// Accessible description for the outer `group` (not drawn).
    pub fn description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }

    /// Uses the large field height (`FieldMetrics::large_height`, 32 pt by default).
    pub fn large(mut self) -> Self {
        self.large = true;
        self
    }

    /// Overrides the segment text style (defaults to `k.ty.ui_compact`).
    pub fn text_style(mut self, style: TextStyle) -> Self {
        self.style = Some(style);
        self
    }

    /// Overrides the box height in points (clamped to at least the text style's line height).
    pub fn height(mut self, points: f32) -> Self {
        self.height = Some(points.max(1.0));
        self
    }

    /// Width in points (default `Some(140.0)`); pass `None` to fill the parent.
    pub fn width(mut self, width: Option<f32>) -> Self {
        self.width = width;
        self
    }

    /// Borderless appearance with no fill, shadow, hover tint, or focus outline.
    pub fn plain(mut self) -> Self {
        self.plain = true;
        self
    }

    /// Marks the field invalid in addition to internal out-of-range validation.
    pub fn invalid(mut self, invalid: bool) -> Self {
        self.invalid = invalid;
        self
    }

    /// Keeps focus and navigation while refusing digit typing, stepping, clearing, and assistive
    /// `SetValue`.
    pub fn read_only(mut self, read_only: bool) -> Self {
        self.read_only = read_only;
        self
    }

    crate::controls::state_setters!(
        visual_state;
        /// Forces a visual state for galleries and stories (`State::Rest` uses live interaction).
        ;
        /// Disables the field, dimming it and stripping all input and assistive handlers.
    );

    /// Binds this field to its [`TimeFieldState`] in the application state.
    pub fn on_edit<S: 'static>(
        mut self,
        f: impl for<'a> Fn(&'a mut S) -> &'a mut TimeFieldState + 'static,
    ) -> Self {
        self.lens = Some(erase_lens::<S, TimeFieldState>(f));
        self.bind = Some(typed::<S>());
        self
    }

    /// Called whenever the accepted [`TimeValue`] changes.
    pub fn on_change<S: 'static>(self, f: impl Fn(&mut S, Option<TimeValue>) + 'static) -> Self {
        self.on_change_tx(move |s: &mut S, v, _| f(s, v))
    }

    /// [`Self::on_change`] with access to [`Tx`].
    pub fn on_change_tx<S: 'static>(mut self, f: impl Fn(&mut S, Option<TimeValue>, &mut Tx) + 'static) -> Self {
        self.on_change = Some(Rc::new(move |s: &mut Erased, v, tx: &mut Tx| f(state::<S>(s), v, tx)));
        self.bind = Some(typed::<S>());
        self
    }

    /// Called when the user commits a value via Enter, blur, stepping, or assistive `SetValue`.
    pub fn on_commit<S: 'static>(self, f: impl Fn(&mut S, Option<TimeValue>) + 'static) -> Self {
        self.on_commit_tx(move |s: &mut S, v, _| f(s, v))
    }

    /// [`Self::on_commit`] with access to [`Tx`].
    pub fn on_commit_tx<S: 'static>(mut self, f: impl Fn(&mut S, Option<TimeValue>, &mut Tx) + 'static) -> Self {
        self.on_commit = Some(Rc::new(move |s: &mut Erased, v, tx: &mut Tx| f(state::<S>(s), v, tx)));
        self.bind = Some(typed::<S>());
        self
    }

    /// Called with `true` when focus enters the field and `false` when focus leaves it.
    pub fn on_focus_change<S: 'static>(mut self, f: impl Fn(&mut S, bool, &mut Tx) + 'static) -> Self {
        self.on_focus_change = Some(Rc::new(move |s: &mut Erased, focused, tx: &mut Tx| f(state::<S>(s), focused, tx)));
        self.bind = Some(typed::<S>());
        self
    }

    /// Intercepts keys while any segment inside the field has focus (`El::on_key`).
    pub fn on_key<S: 'static>(mut self, f: impl Fn(&mut S, &KeyEvent, &mut Tx) -> bool + 'static) -> Self {
        self.on_key = Some(Rc::new(move |s: &mut Erased, ev, tx: &mut Tx| f(state::<S>(s), ev, tx)));
        self.bind = Some(typed::<S>());
        self
    }

    /// Builds the segmented time field element using semantic tokens from `k`.
    pub fn build(self, k: &Kit) -> El {
        let disabled = self.visual_state == State::Disabled;
        let spec = TimeSpec::normalized(
            self.cycle,
            self.show_seconds,
            self.minute_step,
            self.second_step,
            self.min,
            self.max,
            self.allow_empty,
        );
        let show_invalid = (self.invalid || self.state.is_invalid()) && !disabled;
        let (style, height, ink, hint) = field_colors_and_height(
            k,
            self.large,
            self.style,
            self.height,
            self.plain,
            self.visual_state,
            show_invalid,
        );
        let m = k.field_metrics();
        let prefix = self.key.clone().unwrap_or_else(|| format!("time-{}", self.state.id));
        let segments = time_segments(spec.cycle, spec.show_seconds);

        let wire = (!disabled)
            .then(|| {
                let bind = self.bind.as_ref()?;
                let lens = self.lens.as_ref()?;
                Some(TimeWiring {
                    bind: Rc::clone(bind),
                    lens: Rc::clone(lens),
                    on_change: self.on_change.clone(),
                    on_commit: self.on_commit.clone(),
                    on_key: self.on_key.clone(),
                    spec,
                    prefix: Rc::from(prefix.as_str()),
                    read_only: self.read_only,
                })
            })
            .flatten();

        let mut seg_row = row().key("segments").center_y().gap(1.0);
        for (idx, &seg) in segments.iter().enumerate() {
            if idx > 0 {
                match seg {
                    TimeSegment::Minute | TimeSegment::Second => {
                        seg_row = seg_row.child(separator(k, ":", style, disabled));
                    }
                    TimeSegment::Period => {
                        seg_row = seg_row.child(el().w(4.0).a11y_hidden());
                    }
                    TimeSegment::Hour => {}
                }
            }
            let fmt = self.state.format_segment(seg, spec.cycle, self.state.phase.typing_for(seg));
            let active = !disabled && self.state.phase.active_segment() == Some(seg);
            let min_width = if seg == TimeSegment::Period { 28.0 } else { 22.0 };
            let mut seg_el = build_segment(
                k,
                SegmentProps {
                    key: seg_key(&prefix, seg.key_suffix()),
                    label: seg.label(),
                    display: fmt.display,
                    placeholder: fmt.placeholder,
                    active,
                    invalid: show_invalid,
                    read_only: self.read_only,
                    disabled,
                    min_width,
                    range: fmt.range,
                    a11y_value: fmt.a11y_value,
                    style,
                    ink,
                    hint,
                },
            );
            if let Some(w) = &wire {
                seg_el = w.bind_segment(seg_el, seg);
            }
            seg_row = seg_row.child(seg_el);
        }

        let mut box_el = row()
            .role("group")
            .h(height)
            .px(m.padding_x)
            .gap(6.0)
            .center_y()
            .invalid(show_invalid)
            .disabled(disabled);
        if let Some(key) = self.key {
            box_el = box_el.key(key);
        }
        if let Some(label) = self.label.filter(|l| !l.trim().is_empty()) {
            box_el = box_el.label(label);
        }
        if let Some(desc) = self.description.filter(|d| !d.trim().is_empty()) {
            box_el = box_el.description(desc);
        }
        box_el = match self.width {
            Some(w) => box_el.w(w),
            None => box_el.w_full(),
        };
        if self.leading_icon {
            box_el = box_el.child(leading_icon(k, &glyphs::CLOCK, 14.0));
        }
        box_el = box_el.child(seg_row);

        if let Some(w) = &wire {
            box_el = w.bind_container(box_el, self.on_focus_change);
        }

        field_shell(k, box_el, self.plain, self.visual_state, show_invalid, self.state.is_focused())
    }
}

struct TimeWiring {
    bind: Rc<dyn Bind>,
    lens: LensFn<TimeFieldState>,
    on_change: Option<ValueFn<TimeValue>>,
    on_commit: Option<ValueFn<TimeValue>>,
    on_key: Option<KeyFn>,
    spec: TimeSpec,
    prefix: Rc<str>,
    read_only: bool,
}

impl TimeWiring {
    fn bind_container(&self, mut e: El, on_focus_change: Option<FocusFn>) -> El {
        let first_key = seg_key(&self.prefix, TimeSegment::Hour.key_suffix());
        let (lens, prefix) = (Rc::clone(&self.lens), Rc::clone(&self.prefix));
        e = self.bind.press(
            e.hit(),
            Rc::new(move |s: &mut Erased, tx: &mut Tx| {
                let target = lens(s)
                    .phase
                    .active_segment()
                    .map(|seg| seg_key(&prefix, seg.key_suffix()))
                    .unwrap_or_else(|| first_key.clone());
                tx.focus(target, false);
            }),
        ).role("group");

        let (lens, on_change, on_commit, spec) = (
            Rc::clone(&self.lens),
            self.on_change.clone(),
            self.on_commit.clone(),
            self.spec,
        );
        let read_only = self.read_only;
        self.bind.focus_within_change(
            e,
            Rc::new(move |s: &mut Erased, within: bool, tx: &mut Tx| {
                if !within {
                    let effects = step(&mut lens(s).phase, EditEvent::FieldBlurred);
                    if !read_only && !effects.is_empty() {
                        let (changed, committed) = lens(s).commit(&spec);
                        if let Some(v) = changed && let Some(cb) = &on_change {
                            cb(s, v, tx);
                        }
                        if let Some(cb) = &on_commit {
                            cb(s, committed, tx);
                        }
                    }
                }
                if let Some(cb) = &on_focus_change {
                    cb(s, within, tx);
                }
            }),
        )
    }

    fn bind_segment(&self, mut e: El, seg: TimeSegment) -> El {
        let lens = Rc::clone(&self.lens);
        e = self.bind.focus_change(
            e,
            Rc::new(move |s: &mut Erased, focused: bool, _tx: &mut Tx| {
                let ev = if focused { EditEvent::SegmentFocused(seg) } else { EditEvent::SegmentBlurred(seg) };
                let _ = step(&mut lens(s).phase, ev);
            }),
        );



        let (lens, on_change, on_commit, on_key, spec, prefix, read_only) = (
            Rc::clone(&self.lens),
            self.on_change.clone(),
            self.on_commit.clone(),
            self.on_key.clone(),
            self.spec,
            Rc::clone(&self.prefix),
            self.read_only,
        );
        e = self.bind.key(
            e,
            Rc::new(move |s: &mut Erased, ev: &KeyEvent, tx: &mut Tx| {
                if let Some(hook) = &on_key && hook(s, ev, tx) {
                    return true;
                }
                handle_time_key(s, ev, tx, seg, &lens, &on_change, &on_commit, &spec, &prefix, read_only)
            }),
        );

        if !self.read_only {
            let (lens, on_change, on_commit, spec) = (
                Rc::clone(&self.lens),
                self.on_change.clone(),
                self.on_commit.clone(),
                self.spec,
            );
            e = self.bind.step(
                e,
                Rc::new(move |s: &mut Erased, delta: i32, tx: &mut Tx| {
                    let (changed, committed) = lens(s).apply_step_and_clamp(seg, delta, &spec);
                    if let Some(v) = changed && let Some(cb) = &on_change {
                        cb(s, v, tx);
                    }
                    if let Some(cb) = &on_commit {
                        cb(s, committed, tx);
                    }
                }),
            );

            let (lens, on_change, on_commit, spec) = (
                Rc::clone(&self.lens),
                self.on_change.clone(),
                self.on_commit.clone(),
                self.spec,
            );
            e = self.bind.step_limit(
                e,
                Rc::new(move |s: &mut Erased, to_max: bool, tx: &mut Tx| {
                    let (changed, committed) = lens(s).apply_limit_and_clamp(seg, to_max, &spec);
                    if let Some(v) = changed && let Some(cb) = &on_change {
                        cb(s, v, tx);
                    }
                    if let Some(cb) = &on_commit {
                        cb(s, committed, tx);
                    }
                }),
            );

            if seg != TimeSegment::Period {
                let (lens, on_change, on_commit, spec) = (
                    Rc::clone(&self.lens),
                    self.on_change.clone(),
                    self.on_commit.clone(),
                    self.spec,
                );
                e = self.bind.set_value(
                    e,
                    Rc::new(move |s: &mut Erased, target: f64, tx: &mut Tx| {
                        if let Some((changed, committed)) = lens(s).apply_a11y_set(seg, target, &spec) {
                            if let Some(v) = changed && let Some(cb) = &on_change {
                                cb(s, v, tx);
                            }
                            if let Some(cb) = &on_commit {
                                cb(s, committed, tx);
                            }
                        }
                    }),
                );
            }
        }

        e
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_time_key(
    s: &mut Erased,
    ev: &KeyEvent,
    tx: &mut Tx,
    seg: TimeSegment,
    lens: &LensFn<TimeFieldState>,
    on_change: &Option<ValueFn<TimeValue>>,
    on_commit: &Option<ValueFn<TimeValue>>,
    spec: &TimeSpec,
    prefix: &str,
    read_only: bool,
) -> bool {
    if ev.mods.cmd || ev.mods.ctrl || ev.mods.alt || ev.mods.logo {
        return false;
    }
    let segs = time_segments(spec.cycle, spec.show_seconds);
    let rtl = tx.key_direction() == Direction::Rtl;
    match &ev.key {
        Key::Left => {
            let offset = if rtl { 1 } else { -1 };
            if let Some(next) = neighbor(&segs, seg, offset) {
                tx.focus(seg_key(prefix, next.key_suffix()), true);
            }
            true
        }
        Key::Right => {
            let offset = if rtl { -1 } else { 1 };
            if let Some(next) = neighbor(&segs, seg, offset) {
                tx.focus(seg_key(prefix, next.key_suffix()), true);
            }
            true
        }
        Key::Up | Key::Down | Key::PageUp | Key::PageDown => {
            if read_only {
                return true;
            }
            let delta = match ev.key {
                Key::Up => 1,
                Key::Down => -1,
                Key::PageUp => 10,
                Key::PageDown => -10,
                _ => 0,
            };
            let (changed, committed) = lens(s).apply_step_and_clamp(seg, delta, spec);
            if let Some(v) = changed && let Some(cb) = on_change {
                cb(s, v, tx);
            }
            if let Some(cb) = on_commit {
                cb(s, committed, tx);
            }
            true
        }
        Key::Home | Key::End => {
            if read_only {
                return true;
            }
            let (changed, committed) = lens(s).apply_limit_and_clamp(seg, ev.key == Key::End, spec);
            if let Some(v) = changed && let Some(cb) = on_change {
                cb(s, v, tx);
            }
            if let Some(cb) = on_commit {
                cb(s, committed, tx);
            }
            true
        }
        Key::Backspace | Key::Delete => {
            if read_only {
                return true;
            }
            let st = lens(s);
            let _ = step(&mut st.phase, EditEvent::Settled(seg));
            st.clear_segment(seg, spec.allow_empty, spec.cycle);
            let changed = st.sync_after_edit(spec);
            if let Some(v) = changed && let Some(cb) = on_change {
                cb(s, v, tx);
            }
            true
        }
        Key::Enter => {
            if read_only {
                return false;
            }
            let (changed, committed) = lens(s).commit(spec);
            if let Some(v) = changed && let Some(cb) = on_change {
                cb(s, v, tx);
            }
            if let Some(cb) = on_commit {
                cb(s, committed, tx);
            }
            true
        }
        Key::Text(txt) => {
            if txt == ":" {
                if let Some(next) = neighbor(&segs, seg, 1) {
                    tx.focus(seg_key(prefix, next.key_suffix()), true);
                }
                return true;
            }
            if read_only {
                return false;
            }
            if seg == TimeSegment::Period {
                let ch = txt.chars().next();
                let next_pm = match ch {
                    Some('a' | 'A') => Some(false),
                    Some('p' | 'P') => Some(true),
                    Some(' ') => Some(!lens(s).pm.unwrap_or(false)),
                    _ => None,
                };
                if let Some(pm) = next_pm {
                    let st = lens(s);
                    let _ = step(&mut st.phase, EditEvent::Settled(seg));
                    st.set_period(pm);
                    if spec.is_bounded() && let Some(t) = st.assembled(spec) {
                        let clamped = spec.clamp(t);
                        st.hour = Some(clamped.hour());
                        st.minute = Some(clamped.minute());
                        st.second = Some(clamped.second());
                        st.pm = Some(clamped.is_pm());
                    }
                    let changed = st.sync_after_edit(spec);
                    if let Some(v) = changed && let Some(cb) = on_change {
                        cb(s, v, tx);
                    }
                    return true;
                }
                return false;
            }
            let Some(digit) = txt.chars().next().filter(|c| txt.len() == 1 && c.is_ascii_digit()).and_then(|c| c.to_digit(10)) else {
                return false;
            };
            let (min, max, zero_to_max) = match (seg, spec.cycle) {
                (TimeSegment::Hour, HourCycle::H24) => (0, 23, false),
                (TimeSegment::Hour, HourCycle::H12) => (1, 12, true),
                (TimeSegment::Minute | TimeSegment::Second, _) => (0, 59, false),
                (TimeSegment::Period, _) => unreachable!(),
            };
            let effects = step(
                &mut lens(s).phase,
                EditEvent::Digit { segment: seg, digit, max_digits: 2, min, max, zero_to_max },
            );
            for eff in effects {
                if let EditEffect::ApplyDigit { segment, value, advance } = eff {
                    lens(s).apply_segment_number(segment, value, spec.cycle);
                    let changed = lens(s).sync_after_edit(spec);
                    if let Some(v) = changed && let Some(cb) = on_change {
                        cb(s, v, tx);
                    }
                    if advance && let Some(next) = neighbor(&segs, segment, 1) {
                        tx.focus(seg_key(prefix, next.key_suffix()), true);
                    }
                }
            }
            true
        }
        _ => false,
    }
}

#[cfg(test)]
#[path = "time_tests.rs"]
mod tests;
