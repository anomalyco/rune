//! Headless segmented local time field ([`TimeField`]) primitive (`role="group"` containing
//! `role="spinbutton"` segments) with zero default visual chrome.

use rune::{El, StateAccess, el, text};

use super::bind::erase_lens;
use super::machine::{
    Change, SegmentEditEvent, TimeSegment, TimeSeparator, TimeSpec, apply_no_effect, time_segments,
};
use super::time_state::TimeFieldState;
use super::value::{HourCycle, TimeValue};
use super::wiring::{
    FieldBackend, FieldCommon, Outcome, SegmentFieldWiring, impl_common_backend_ops,
    impl_segmented_field_builders, segments_row,
};
use crate::Lens;

pub(super) type RenderTimeSepFn = Box<dyn Fn(TimeSeparator) -> El>;

pub(super) struct TimeFieldConfig {
    pub(super) explicit_cycle: Option<HourCycle>,
    pub(super) locale_cycle: Option<HourCycle>,
    pub(super) show_seconds: bool,
    pub(super) minute_step: u8,
    pub(super) second_step: u8,
}

impl Default for TimeFieldConfig {
    fn default() -> Self {
        Self {
            explicit_cycle: None,
            locale_cycle: None,
            show_seconds: false,
            minute_step: 1,
            second_step: 1,
        }
    }
}

impl TimeFieldConfig {
    pub(super) fn apply_locale(&mut self, locale: &str) {
        self.locale_cycle = rune::hour_cycle::from_locale_tag(locale);
    }

    pub(super) fn resolved_cycle(&self) -> HourCycle {
        self.explicit_cycle
            .or(self.locale_cycle)
            .unwrap_or(HourCycle::H24)
    }

    pub(super) fn has_cycle_override(&self) -> bool {
        self.explicit_cycle.is_some() || self.locale_cycle.is_some()
    }
}

macro_rules! impl_time_config_builders {
    ($field:ident) => {
        /// Sets the 12-hour or 24-hour display and entry cycle (overrides any [`Self::locale`]).
        pub fn hour_cycle(mut self, cycle: $crate::date_time::HourCycle) -> Self {
            self.$field.explicit_cycle = Some(cycle);
            self
        }
        /// Shorthand for selecting 12-hour (`true`) vs 24-hour (`false`) mode.
        pub fn hour_12(mut self, use_12_hour: bool) -> Self {
            self.$field.explicit_cycle = Some(if use_12_hour {
                $crate::date_time::HourCycle::H12
            } else {
                $crate::date_time::HourCycle::H24
            });
            self
        }
        /// Whether an explicit `hour_cycle` / `hour_12` or a recognized `locale` set the clock
        /// cycle (used by styled wrappers to decide whether to apply `Kit::hour_cycle()`).
        pub fn has_hour_cycle_override(&self) -> bool {
            self.$field.has_cycle_override()
        }
        /// Shows or hides the seconds segment (`HH:MM:SS`). Default `false`.
        pub fn show_seconds(mut self, show: bool) -> Self {
            self.$field.show_seconds = show;
            self
        }
        /// Sets the minute increment used by `Up`/`Down` stepping (clamped to `1..=59`, default `1`).
        pub fn minute_step(mut self, step: u8) -> Self {
            self.$field.minute_step = step;
            self
        }
        /// Sets the second increment used by `Up`/`Down` stepping (clamped to `1..=59`, default `1`).
        pub fn second_step(mut self, step: u8) -> Self {
            self.$field.second_step = step;
            self
        }
    };
}

pub(super) use impl_time_config_builders;

pub(super) fn render_time_sep(render: Option<&RenderTimeSepFn>, seg: TimeSegment) -> Option<El> {
    let kind = match seg {
        TimeSegment::Minute | TimeSegment::Second => TimeSeparator::Colon,
        TimeSegment::Period => TimeSeparator::Space,
        TimeSegment::Hour => return None,
    };
    Some(match render {
        Some(f) => f(kind),
        None => match kind {
            TimeSeparator::Colon => text(":").unselectable().a11y_hidden(),
            TimeSeparator::Space => el().a11y_hidden(),
        },
    })
}

pub(super) fn time_digit_bounds(
    seg: TimeSegment,
    cycle: HourCycle,
) -> Option<(u8, u32, u32, bool)> {
    Some(match (seg, cycle) {
        (TimeSegment::Hour, HourCycle::H24) => (2, 0, 23, false),
        (TimeSegment::Hour, HourCycle::H12) => (2, 1, 12, true),
        (TimeSegment::Minute | TimeSegment::Second, _) => (2, 0, 59, false),
        (TimeSegment::Period, _) => return None,
    })
}

pub(super) fn parse_period_key(text: &str, current_pm: Option<bool>) -> Option<bool> {
    match text.chars().next() {
        Some('a' | 'A') => Some(false),
        Some('p' | 'P') => Some(true),
        Some(' ') => Some(!current_pm.unwrap_or(false)),
        _ => None,
    }
}

/// Headless segmented local time field (`role="group"` containing `role="spinbutton"` parts) with
/// zero default visual chrome.
pub struct TimeField {
    common: FieldCommon<TimeFieldState, TimeValue, TimeSegment>,
    time_cfg: TimeFieldConfig,
    trailing: Option<El>,
    render_separator: Option<RenderTimeSepFn>,
}

impl TimeField {
    /// Creates a headless time field displaying `state` (defaults to [`HourCycle::H24`], minute
    /// precision, `allow_empty(true)`).
    pub fn new(state: &TimeFieldState) -> TimeField {
        TimeField {
            common: FieldCommon::new(state.clone()),
            time_cfg: TimeFieldConfig::default(),
            trailing: None,
            render_separator: None,
        }
    }

    impl_segmented_field_builders!(TimeFieldState, TimeValue, TimeSegment);
    impl_time_config_builders!(time_cfg);

    /// Derives the 12-hour vs. 24-hour clock cycle from a BCP 47 or POSIX locale tag (honoring
    /// `-u-hc-*`). Explicit [`Self::hour_cycle`] / [`Self::hour_12`] calls take precedence
    /// regardless of call order.
    pub fn locale(mut self, locale: &str) -> Self {
        self.time_cfg.apply_locale(locale);
        self
    }

    /// Binds this field to its [`TimeFieldState`] in the application state.
    pub fn on_edit<S: 'static>(
        self,
        f: impl for<'a> Fn(&'a mut S) -> &'a mut TimeFieldState + 'static,
    ) -> Self {
        self.on_edit_lens(erase_lens::<S, TimeFieldState>(f))
    }

    /// Installs a pre-erased [`Lens<TimeFieldState>`].
    pub fn on_edit_lens(mut self, lens: Lens<TimeFieldState>) -> Self {
        self.common.lens = Some(lens);
        self
    }

    /// Optional trailing slot placed after the segments row.
    pub fn trailing(mut self, trailing: El) -> Self {
        self.trailing = Some(trailing);
        self
    }

    /// Render-prop slot invoked for separators between adjacent segments.
    pub fn render_separator(mut self, render: impl Fn(TimeSeparator) -> El + 'static) -> Self {
        self.render_separator = Some(Box::new(render));
        self
    }

    /// Builds the headless time field [`El`] with `role="group"` and `role="spinbutton"` parts.
    pub fn build(mut self) -> El {
        let spec = TimeSpec::normalized(
            self.time_cfg.resolved_cycle(),
            self.time_cfg.show_seconds,
            self.time_cfg.minute_step,
            self.time_cfg.second_step,
            self.common.min,
            self.common.max,
            self.common.allow_empty,
        );
        let show_invalid =
            (self.common.invalid || self.common.state.is_invalid()) && !self.common.disabled;
        let prefix = self
            .common
            .key
            .clone()
            .unwrap_or_else(|| format!("time-{}", self.common.state.id));
        let wire = SegmentFieldWiring::from_common(&self.common, &prefix, TimeBackend { spec });

        let mut seg_row = segments_row(self.common.segments_container.take());
        let active_seg = self.common.state.phase.active_segment();
        for (idx, seg) in time_segments(spec.cycle, spec.show_seconds)
            .into_iter()
            .enumerate()
        {
            if idx > 0
                && let Some(sep_el) = render_time_sep(self.render_separator.as_ref(), seg)
            {
                seg_row = seg_row.child(sep_el);
            }
            let fmt = self.common.state.format_segment(
                seg,
                spec.cycle,
                self.common.state.phase.typing_for(seg),
                self.common.labels.as_ref(),
            );
            let seg_el = self.common.build_segment(
                wire.as_ref(),
                seg,
                fmt,
                &prefix,
                active_seg,
                show_invalid,
            );
            seg_row = seg_row.child(seg_el);
        }

        self.common
            .finish_container(&prefix, show_invalid, seg_row, self.trailing, wire.as_ref())
    }
}

struct TimeBackend {
    spec: TimeSpec,
}

impl FieldBackend for TimeBackend {
    impl_common_backend_ops!(TimeFieldState, TimeValue, TimeSegment);

    fn first_segment(&self) -> TimeSegment {
        TimeSegment::Hour
    }
    fn segments(&self) -> Vec<TimeSegment> {
        time_segments(self.spec.cycle, self.spec.show_seconds)
    }
    fn supports_a11y_set(seg: TimeSegment) -> bool {
        seg != TimeSegment::Period
    }
    fn clear_segment(&self, state: &mut TimeFieldState, seg: TimeSegment) -> Change<TimeValue> {
        state.clear_segment(seg, self.spec.allow_empty, self.spec.cycle);
        state.sync_after_edit(&self.spec)
    }
    fn apply_digit(
        &self,
        state: &mut TimeFieldState,
        seg: TimeSegment,
        value: u32,
    ) -> Change<TimeValue> {
        state.apply_segment_number(seg, value, self.spec.cycle);
        state.sync_after_edit(&self.spec)
    }
    fn is_separator(&self, _seg: TimeSegment, text: &str) -> bool {
        text == ":"
    }
    fn digit_bounds(
        &self,
        _state: &TimeFieldState,
        seg: TimeSegment,
    ) -> Option<(u8, u32, u32, bool)> {
        time_digit_bounds(seg, self.spec.cycle)
    }
    fn period_text(
        &self,
        s: StateAccess<'_>,
        lens: &Lens<TimeFieldState>,
        seg: TimeSegment,
        text: &str,
    ) -> Option<Change<TimeValue>> {
        if seg != TimeSegment::Period {
            return None;
        }
        let st = lens(s);
        let pm = parse_period_key(text, st.pm_raw())?;
        apply_no_effect(&mut st.phase, SegmentEditEvent::Settled(seg));
        st.set_period(pm);
        if self.spec.is_bounded()
            && let Some(t) = st.assembled(&self.spec)
        {
            let clamped = self.spec.clamp(t);
            st.hour = Some(clamped.hour());
            st.minute = Some(clamped.minute());
            st.second = Some(clamped.second());
            st.pm = Some(clamped.is_pm());
        }
        Some(st.sync_after_edit(&self.spec))
    }
    fn apply_paste(&self, state: &mut TimeFieldState, text: &str) -> Outcome<TimeValue> {
        let parsed = TimeValue::parse_flexible(text)?;
        let normalized = if self.spec.show_seconds {
            parsed
        } else {
            TimeValue::new(parsed.hour(), parsed.minute(), 0).unwrap_or(parsed)
        };
        let clamped = self.spec.clamp(normalized);
        let previous = state.value();
        state.set_value(Some(clamped));
        Some((Change::between(previous, Some(clamped)), Some(clamped)))
    }
}
