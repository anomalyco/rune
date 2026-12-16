//! Headless combined segmented date-time field ([`DateTimeField`]) primitive (`role="group"`
//! containing date and time `role="spinbutton"` parts) with optional calendar popover coordination.

use rune::{El, StateAccess, Tx, TxHandler, el};

use super::bind::erase_tx;
use super::date_field::{
    DatePickerConfig, PickerState, RenderDateSep, date_digit_bounds, impl_date_picker_builders,
    matches_date_separator, render_date_sep,
};
use super::dt_state::DateTimeFieldState;
use super::labels::DateLabels;
use super::machine::{
    Change, DateTimeSegment, DateTimeSpec, SegmentEditEvent, TimeSegment, TimeSeparator, TimeSpec,
    apply_no_effect, date_segments, date_time_segments, time_segments,
};
use super::picker::DatePickerPopover;
use super::picker_state::DatePopoverPhase;
use super::time_field::{
    RenderTimeSepFn, TimeFieldConfig, impl_time_config_builders, parse_period_key, render_time_sep,
    time_digit_bounds,
};
use super::value::{DateTimeValue, DateValue, TimeValue};
use super::wiring::{
    FieldBackend, FieldCommon, Outcome, SegmentFieldWiring, impl_common_backend_ops,
    impl_segmented_field_builders, segments_row,
};
use crate::{Lens, content_key};

/// Headless combined segmented local date and time field (`role="group"` containing
/// `role="spinbutton"` date and time parts) with zero default visual chrome.
pub struct DateTimeField {
    common: FieldCommon<DateTimeFieldState, DateTimeValue, DateTimeSegment>,
    picker: DatePickerConfig,
    time_cfg: TimeFieldConfig,
    date_picker_open: bool,
    date_picker_controls: Option<String>,
    on_date_picker_toggle: Option<TxHandler>,
    section_divider: Option<El>,
    render_date_separator: Option<RenderDateSep>,
    render_time_separator: Option<RenderTimeSepFn>,
}

impl DateTimeField {
    /// Creates a headless combined date-time field displaying `state`.
    pub fn new(state: &DateTimeFieldState) -> DateTimeField {
        DateTimeField {
            common: FieldCommon::new(state.clone()),
            picker: DatePickerConfig::default(),
            time_cfg: TimeFieldConfig::default(),
            date_picker_open: false,
            date_picker_controls: None,
            on_date_picker_toggle: None,
            section_divider: None,
            render_date_separator: None,
            render_time_separator: None,
        }
    }

    impl_segmented_field_builders!(DateTimeFieldState, DateTimeValue, DateTimeSegment);
    impl_date_picker_builders!(DateTimeFieldState);
    impl_time_config_builders!(time_cfg);

    /// Derives the date format, calendar `first_day_of_week`, and 12/24-hour clock cycle from a
    /// BCP 47 or POSIX locale tag. Explicit [`Self::format`], [`Self::date_order`],
    /// [`Self::first_day_of_week`], and [`Self::hour_cycle`] calls take precedence regardless of
    /// call order.
    pub fn locale(mut self, locale: &str) -> Self {
        self.picker.apply_locale(locale);
        self.time_cfg.apply_locale(locale);
        self
    }

    /// Whether a custom `on_date_picker_toggle` callback was attached.
    pub fn has_custom_picker_toggle(&self) -> bool {
        self.on_date_picker_toggle.is_some()
    }

    /// Reports whether an externally managed calendar popover is open (`aria-expanded`).
    pub fn date_picker_open(mut self, open: bool) -> Self {
        self.date_picker_open = open;
        self
    }

    /// Names an externally managed calendar popover's key for `aria-controls`.
    pub fn date_picker_controls(mut self, key: impl Into<String>) -> Self {
        self.date_picker_controls = Some(key.into());
        self
    }

    /// Displays a trailing calendar button (`role="button"`, `aria-haspopup="dialog"`) wired to `f`.
    pub fn on_date_picker_toggle<S: 'static>(self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.on_date_picker_toggle_handler(erase_tx(f))
    }

    /// Installs a pre-erased [`TxHandler`] for the custom trailing calendar toggle button.
    pub fn on_date_picker_toggle_handler(mut self, handler: TxHandler) -> Self {
        self.on_date_picker_toggle = Some(handler);
        self
    }

    /// Custom divider element placed between the date and time sections.
    pub fn section_divider(mut self, divider: El) -> Self {
        self.section_divider = Some(divider);
        self
    }

    /// Render-prop slot invoked for standard static separator literals between (and optionally
    /// after) date segments. Use [`Self::render_date_separator_str`] to handle arbitrary custom
    /// separator strings.
    pub fn render_date_separator(mut self, render: impl Fn(&'static str) -> El + 'static) -> Self {
        self.render_date_separator = Some(RenderDateSep::Static(Box::new(render)));
        self
    }

    /// Render-prop slot invoked for every separator literal (including arbitrary custom strings)
    /// between and optionally after date segments.
    pub fn render_date_separator_str(mut self, render: impl Fn(&str) -> El + 'static) -> Self {
        self.render_date_separator = Some(RenderDateSep::Dynamic(Box::new(render)));
        self
    }

    /// Render-prop slot invoked for separators between time segments.
    pub fn render_time_separator(mut self, render: impl Fn(TimeSeparator) -> El + 'static) -> Self {
        self.render_time_separator = Some(Box::new(render));
        self
    }

    /// Builds the combined date-time field without a built-in calendar popover.
    pub fn build(self) -> El {
        self.build_parts(false).0
    }

    /// Builds the combined date-time field and mounts its built-in unstyled calendar
    /// [`Popover`](crate::Popover) into `layer` when open.
    pub fn build_with_picker(self, layer: &mut Vec<El>) -> El {
        let (field_el, popover) = self.build_parts(true);
        match popover {
            Some(pop) => pop.build_popover(field_el, None, layer),
            None => field_el,
        }
    }

    /// Builds the field [`El`] and (when `with_picker` is true and no custom
    /// [`Self::on_date_picker_toggle`] is set) returns its pre-wired [`DatePickerPopover`].
    pub fn build_parts(mut self, with_picker: bool) -> (El, Option<DatePickerPopover>) {
        let time_spec = TimeSpec::normalized(
            self.time_cfg.resolved_cycle(),
            self.time_cfg.show_seconds,
            self.time_cfg.minute_step,
            self.time_cfg.second_step,
            None,
            None,
            self.common.allow_empty,
        );
        let spec = DateTimeSpec::normalized(
            self.picker.resolved_format(),
            time_spec,
            self.common.min,
            self.common.max,
        );
        let show_invalid =
            (self.common.invalid || self.common.state.is_invalid()) && !self.common.disabled;
        let prefix = self
            .common
            .key
            .clone()
            .unwrap_or_else(|| format!("datetime-{}", self.common.state.id));
        let built_in_picker = with_picker && self.on_date_picker_toggle.is_none();
        let has_picker = built_in_picker || self.on_date_picker_toggle.is_some();
        let picker_open = if built_in_picker {
            !self.common.disabled && !self.common.read_only && self.common.state.is_picker_open()
        } else {
            self.date_picker_open
        };

        let wire = SegmentFieldWiring::from_common(&self.common, &prefix, DateTimeBackend { spec });

        let mut seg_row = segments_row(self.common.segments_container.take());
        let active_seg = self.common.state.phase.active_segment();
        let make_seg = |seg: DateTimeSegment| {
            let fmt = self
                .common
                .state
                .format_segment(seg, &spec, self.common.labels.as_ref());
            self.common
                .build_segment(wire.as_ref(), seg, fmt, &prefix, active_seg, show_invalid)
        };
        for (idx, dseg) in date_segments(spec.format.order()).into_iter().enumerate() {
            if idx > 0 {
                let sep = spec.format.separator(idx - 1);
                if !sep.is_empty() {
                    seg_row = seg_row.child(render_date_sep(
                        self.render_date_separator.as_ref(),
                        sep,
                    ));
                }
            }
            seg_row = seg_row.child(make_seg(DateTimeSegment::Date(dseg)));
        }
        if !spec.format.trailing().is_empty() {
            seg_row = seg_row.child(render_date_sep(
                self.render_date_separator.as_ref(),
                spec.format.trailing(),
            ));
        }
        seg_row = seg_row.child(
            self.section_divider
                .take()
                .unwrap_or_else(|| el().key("divider").a11y_hidden()),
        );
        for (idx, tseg) in time_segments(spec.time.cycle, spec.time.show_seconds)
            .into_iter()
            .enumerate()
        {
            if idx > 0
                && let Some(sep_el) = render_time_sep(self.render_time_separator.as_ref(), tseg)
            {
                seg_row = seg_row.child(sep_el);
            }
            seg_row = seg_row.child(make_seg(DateTimeSegment::Time(tseg)));
        }

        let min_date = spec.min.map(DateTimeValue::date);
        let max_date = spec.max.map(DateTimeValue::date);
        let picker_btn = has_picker.then(|| {
            let controls = if built_in_picker {
                Some(content_key(&[prefix.as_str(), "-popover"].concat()))
            } else {
                self.date_picker_controls.take().filter(|s| !s.is_empty())
            };
            let choose_date_label = self
                .common
                .labels
                .as_ref()
                .map_or("Choose date", DateLabels::choose_date_label);
            self.picker.build_button(
                &prefix,
                choose_date_label,
                picker_open,
                controls,
                self.common.disabled || self.common.read_only,
                self.on_date_picker_toggle.take(),
                wire.as_ref().map(|w| (w.lens(), min_date, max_date)),
            )
        });

        let box_el = self
            .common
            .finish_container(&prefix, show_invalid, seg_row, picker_btn, wire.as_ref());

        if !built_in_picker {
            return (box_el, None);
        }

        let is_disabled = self.picker.is_date_disabled.take();
        let pop = self.picker.build_popover(
            &mut self.common,
            wire.as_ref(),
            &prefix,
            picker_open,
            (min_date, max_date, is_disabled),
            move |st, picked| {
                let prev = st.value();
                st.set_date(Some(picked));
                if spec.is_bounded()
                    && let Some(dt) = st.assembled(&spec)
                {
                    let clamped = spec.clamp(dt);
                    st.sync_slots_from(clamped);
                    st.set_value(Some(clamped));
                }
                let next = st.value();
                (next != prev, next)
            },
        );
        (box_el, Some(pop))
    }
}

impl PickerState for DateTimeFieldState {
    fn popover(&self) -> &DatePopoverPhase {
        &self.popover
    }
    fn popover_mut(&mut self) -> &mut DatePopoverPhase {
        &mut self.popover
    }
    fn anchor_date(&self) -> Option<DateValue> {
        self.date()
    }
}

struct DateTimeBackend {
    spec: DateTimeSpec,
}

impl FieldBackend for DateTimeBackend {
    impl_common_backend_ops!(DateTimeFieldState, DateTimeValue, DateTimeSegment);

    fn first_segment(&self) -> DateTimeSegment {
        DateTimeSegment::Date(date_segments(self.spec.format.order())[0])
    }
    fn segments(&self) -> Vec<DateTimeSegment> {
        date_time_segments(
            self.spec.format.order(),
            self.spec.time.cycle,
            self.spec.time.show_seconds,
        )
    }
    fn supports_a11y_set(seg: DateTimeSegment) -> bool {
        seg != DateTimeSegment::Time(TimeSegment::Period)
    }
    fn clear_segment(
        &self,
        state: &mut DateTimeFieldState,
        seg: DateTimeSegment,
    ) -> Change<DateTimeValue> {
        state.clear_segment(seg, &self.spec);
        state.sync_after_edit(&self.spec)
    }
    fn apply_digit(
        &self,
        state: &mut DateTimeFieldState,
        seg: DateTimeSegment,
        value: u32,
    ) -> Change<DateTimeValue> {
        state.apply_segment_number(seg, value, &self.spec);
        state.sync_after_edit(&self.spec)
    }
    fn is_separator(&self, seg: DateTimeSegment, text: &str) -> bool {
        match seg {
            DateTimeSegment::Date(_) => matches_date_separator(&self.spec.format, text) || text == " ",
            DateTimeSegment::Time(_) => text == ":",
        }
    }
    fn is_auto_advanced_separator(&self, seg: DateTimeSegment, text: &str) -> bool {
        self.is_separator(seg, text)
            || (seg == DateTimeSegment::Time(TimeSegment::Hour) && text == " ")
    }
    fn digit_bounds(
        &self,
        state: &DateTimeFieldState,
        seg: DateTimeSegment,
    ) -> Option<(u8, u32, u32, bool)> {
        match seg {
            DateTimeSegment::Date(d) => Some(date_digit_bounds(d, state.max_day_for_current())),
            DateTimeSegment::Time(t) => time_digit_bounds(t, self.spec.time.cycle),
        }
    }
    fn period_text(
        &self,
        s: StateAccess<'_>,
        lens: &Lens<DateTimeFieldState>,
        seg: DateTimeSegment,
        text: &str,
    ) -> Option<Change<DateTimeValue>> {
        if seg != DateTimeSegment::Time(TimeSegment::Period) {
            return None;
        }
        let st = lens(s);
        let pm = parse_period_key(text, st.time.pm_raw())?;
        apply_no_effect(&mut st.phase, SegmentEditEvent::Settled(seg));
        st.time.set_period(pm);
        if self.spec.is_bounded()
            && let Some(dt) = st.assembled(&self.spec)
        {
            let clamped = self.spec.clamp(dt);
            st.sync_slots_from(clamped);
        }
        Some(st.sync_after_edit(&self.spec))
    }
    fn apply_paste(&self, state: &mut DateTimeFieldState, text: &str) -> Outcome<DateTimeValue> {
        let normalize_time = |t: TimeValue| {
            if self.spec.time.show_seconds {
                t
            } else {
                TimeValue::new(t.hour(), t.minute(), 0).unwrap_or(t)
            }
        };
        if let Some(parsed) = DateTimeValue::parse_with(text, &self.spec.format) {
            let dt = DateTimeValue::new(parsed.date(), normalize_time(parsed.time()));
            let clamped = self.spec.clamp(dt);
            let prev = state.value();
            state.set_value(Some(clamped));
            return Some((Change::between(prev, Some(clamped)), Some(clamped)));
        }
        if let Some(d) = DateValue::parse_with(text, &self.spec.format) {
            let prev = state.value();
            state.set_date(Some(d));
            if self.spec.is_bounded()
                && let Some(dt) = state.assembled(&self.spec)
            {
                let clamped = self.spec.clamp(dt);
                state.set_value(Some(clamped));
            }
            let next = state.value();
            return Some((Change::between(prev, next), next));
        }
        if let Some(t) = TimeValue::parse_flexible(text) {
            let prev = state.value();
            state.set_time(Some(normalize_time(t)));
            if self.spec.is_bounded()
                && let Some(dt) = state.assembled(&self.spec)
            {
                let clamped = self.spec.clamp(dt);
                state.set_value(Some(clamped));
            }
            let next = state.value();
            return Some((Change::between(prev, next), next));
        }
        None
    }
}
