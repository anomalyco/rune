//! Headless segmented civil date field ([`DateField`]) primitive (`role="group"` containing
//! `role="spinbutton"` year/month/day parts) with optional [`DatePicker`] popover coordination.

use std::rc::Rc;

use rune::{El, StateAccess, Tx, TxHandler, row, text};

use super::bind::{LegacyCloseFn, SelectFn};
use super::calendar::{DateConstraints, DisabledDateFn, day_key};
use super::date_state::DateFieldState;
use super::labels::DateLabels;
use super::machine::{
    Change, DateSegment, DateSpec, PickerButtonState, date_segments, decorate_picker_button,
    seg_key,
};
use super::picker::{DatePicker, DatePickerEmbed, DatePickerPopover};
use super::picker_state::{DatePickerState, DatePopoverPhase};
use super::value::{DateOrder, DateValue, MAX_YEAR, MIN_YEAR, Weekday};
use super::wiring::{
    FieldBackend, FieldCommon, SegmentFieldWiring, impl_common_backend_ops,
    impl_segmented_field_builders, segments_row,
};
use crate::{Lens, OptionalLens, Placement, content_key, pin_opt_lens};

pub(super) type RenderDateSepFn = Box<dyn Fn(&'static str) -> El>;
pub(super) type RenderPickerBtnFn = Box<dyn Fn(PickerButtonState<'_>) -> El>;
pub(super) type MakeLegacyClose = Box<dyn FnOnce(String) -> LegacyCloseFn>;

pub(super) struct DatePickerConfig {
    pub(super) order: DateOrder,
    pub(super) today: Option<DateValue>,
    pub(super) first_day_of_week: Weekday,
    pub(super) is_date_disabled: Option<DisabledDateFn>,
    pub(super) placement: Placement,
    pub(super) legacy_close: Option<MakeLegacyClose>,
    pub(super) render_picker_button: Option<RenderPickerBtnFn>,
}

impl Default for DatePickerConfig {
    fn default() -> Self {
        Self {
            order: DateOrder::Ymd,
            today: None,
            first_day_of_week: Weekday::Sunday,
            is_date_disabled: None,
            placement: Placement::BottomStart,
            legacy_close: None,
            render_picker_button: None,
        }
    }
}

impl DatePickerConfig {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn build_button<St: PickerState>(
        &self,
        prefix: &str,
        choose_date_label: &str,
        open: bool,
        controls: Option<String>,
        disabled: bool,
        custom_toggle: Option<TxHandler>,
        toggle_ctx: Option<(&Lens<St>, Option<DateValue>, Option<DateValue>)>,
    ) -> El {
        let button_key = seg_key(prefix, "picker");
        let visual = match &self.render_picker_button {
            Some(f) => f(PickerButtonState {
                key: &button_key,
                open,
                disabled,
                controls: controls.as_deref(),
            }),
            None => row().child(text("...").unselectable().a11y_hidden()),
        };
        let mut btn = decorate_picker_button(
            visual,
            button_key.clone(),
            choose_date_label,
            open,
            controls,
            disabled,
        );
        let toggle = custom_toggle.or_else(|| {
            toggle_ctx.map(|(lens, min, max)| {
                let (lens, cal, bk, today) = (
                    Rc::clone(lens),
                    [prefix, "-calendar"].concat(),
                    button_key,
                    self.today,
                );
                TxHandler::from_erased(move |s, tx| {
                    let st = lens(s);
                    if st.popover().is_open() {
                        st.popover_mut().close();
                        tx.focus(bk.clone(), true);
                    } else {
                        let selected = st.anchor_date();
                        let anchor = st.popover_mut().open(selected, today, min, max);
                        tx.focus(day_key(&cal, anchor), true);
                    }
                })
            })
        });
        if !disabled && let Some(toggle) = toggle {
            btn = btn.on_press(toggle);
        }
        btn
    }

    pub(super) fn build_popover<B: FieldBackend>(
        mut self,
        common: &mut FieldCommon<B::State, B::Value, B::Seg>,
        wire: Option<&SegmentFieldWiring<B>>,
        prefix: &str,
        picker_open: bool,
        constraints: (Option<DateValue>, Option<DateValue>, Option<DisabledDateFn>),
        apply_pick: impl Fn(&mut B::State, DateValue) -> (bool, Option<B::Value>) + 'static,
    ) -> DatePickerPopover
    where
        B::State: PickerState,
    {
        let (min, max, is_disabled) = constraints;
        let popover_key = [prefix, "-popover"].concat();
        let calendar_key = [prefix, "-calendar"].concat();
        let picker_btn_key = seg_key(prefix, "picker");
        let labels = common.labels.take();
        let popover_label = common.label.take().unwrap_or_else(|| {
            labels
                .as_ref()
                .map_or("Choose date", DateLabels::choose_date_label)
                .to_owned()
        });
        let lens = wire.map(SegmentFieldWiring::lens);
        let on_close = lens.map(|l| make_picker_close(l, &picker_btn_key));
        let on_close_any =
            lens.and_then(|_| self.legacy_close.take().map(|m| m(picker_btn_key.clone())));
        let picker = picker_open
            .then(|| common.state.popover().picker())
            .flatten()
            .map(|picker_state| {
                let (lens_opt, on_select, on_escape) = match wire {
                    Some(w) => {
                        let lens_p = Rc::clone(w.lens());
                        let lens_opt: OptionalLens<DatePickerState> =
                            Rc::new(pin_opt_lens(move |s| lens_p(s).popover_mut().picker_mut()));
                        let (lens_s, on_change, on_commit, bk_s) = (
                            Rc::clone(w.lens()),
                            w.on_change(),
                            w.on_commit(),
                            picker_btn_key.clone(),
                        );
                        let on_select: SelectFn<DateValue> = Rc::new(
                            move |mut s: StateAccess<'_>, picked: DateValue, tx: &mut Tx| {
                                let st = lens_s(s.reborrow());
                                let (changed, next) = apply_pick(st, picked);
                                st.popover_mut().close();
                                tx.focus(bk_s.clone(), true);
                                if changed && let Some(cb) = &on_change {
                                    cb(s.reborrow(), next, tx);
                                }
                                if let Some(cb) = &on_commit {
                                    cb(s, next, tx);
                                }
                            },
                        );
                        let on_escape = make_picker_close(w.lens(), &picker_btn_key);
                        (Some(lens_opt), Some(on_select), Some(on_escape))
                    }
                    None => (None, None, None),
                };
                DatePicker::with_erased(
                    picker_state,
                    DatePickerEmbed {
                        key: calendar_key.clone(),
                        label: Some(popover_label.clone()),
                        labels,
                        today: self.today,
                        min,
                        max,
                        first_day_of_week: self.first_day_of_week,
                        is_disabled,
                        lens: lens_opt,
                        on_select,
                        on_escape,
                    },
                )
            });

        DatePickerPopover::new(
            popover_key,
            calendar_key,
            picker_btn_key,
            popover_label,
            self.placement,
            picker_open,
            on_close,
            on_close_any,
            picker,
        )
    }
}

macro_rules! impl_date_picker_builders {
    ($State:ty) => {
        /// Sets the date segment order (default [`super::DateOrder::Ymd`], `YYYY-MM-DD`).
        pub fn date_order(mut self, order: $crate::date_time::DateOrder) -> Self { self.picker.order = order; self }
        /// Sets the date segment order from a BCP 47 locale tag via [`super::DateOrder::from_locale`].
        pub fn locale(mut self, locale: &str) -> Self { self.picker.order = $crate::date_time::DateOrder::from_locale(locale); self }
        /// Highlights `date` as today in the calendar popover and uses it as the default open month.
        pub fn today(mut self, date: $crate::date_time::DateValue) -> Self { self.picker.today = Some(date); self }
        /// Sets the first column weekday of the calendar popover (default [`super::Weekday::Sunday`]).
        pub fn first_day_of_week(mut self, day: $crate::date_time::Weekday) -> Self { self.picker.first_day_of_week = day; self }
        /// Marks dates matching `f` as disabled in the calendar popover.
        pub fn is_date_disabled(mut self, f: impl Fn($crate::date_time::DateValue) -> bool + 'static) -> Self { self.picker.is_date_disabled = Some(std::rc::Rc::new(f)); self }
        /// Preferred placement of the calendar popover relative to the field (default [`crate::Placement::BottomStart`]).
        pub fn placement(mut self, placement: $crate::Placement) -> Self { self.picker.placement = placement; self }
        /// Render-prop slot invoked for the trailing calendar popover trigger button.
        pub fn render_picker_button(mut self, render: impl Fn($crate::date_time::PickerButtonState<'_>) -> rune::El + 'static) -> Self {
            self.picker.render_picker_button = Some(Box::new(render));
            self
        }
        #[doc = concat!("Binds this field to its [`", stringify!($State), "`] in the application state.")]
        pub fn on_edit<S: 'static>(mut self, f: impl for<'a> Fn(&'a mut S) -> &'a mut $State + 'static) -> Self {
            let f = std::rc::Rc::new(f);
            let f_close = std::rc::Rc::clone(&f);
            self.common.lens = Some($crate::date_time::bind::erase_lens::<S, $State>(move |s| f(s)));
            self.picker.legacy_close = Some(Box::new(move |btn_key| {
                std::rc::Rc::new(move |s, tx| {
                    f_close($crate::date_time::bind::state_any::<S>(s)).close_picker();
                    tx.focus(btn_key.clone(), true);
                })
            }));
            self
        }
        #[doc = concat!("Installs a pre-erased [`crate::Lens`]`<`[`", stringify!($State), "`]`>`.")]
        pub fn on_edit_lens(mut self, lens: $crate::Lens<$State>) -> Self {
            self.common.lens = Some(lens);
            self.picker.legacy_close = None;
            self
        }
    };
}

pub(super) use impl_date_picker_builders;

pub(super) fn render_date_sep(render: Option<&RenderDateSepFn>, glyph: &'static str) -> El {
    match render {
        Some(f) => f(glyph),
        None => text(glyph).unselectable().a11y_hidden(),
    }
}

pub(super) fn date_digit_bounds(seg: DateSegment, max_day: u8) -> (u8, u32, u32, bool) {
    match seg {
        DateSegment::Year => (4, MIN_YEAR as u32, MAX_YEAR as u32, false),
        DateSegment::Month => (2, 1, 12, false),
        DateSegment::Day => (2, 1, u32::from(max_day), false),
    }
}

pub(super) trait PickerState: 'static {
    fn popover(&self) -> &DatePopoverPhase;
    fn popover_mut(&mut self) -> &mut DatePopoverPhase;
    fn anchor_date(&self) -> Option<DateValue>;
}

fn make_picker_close<St: PickerState>(lens: &Lens<St>, picker_btn_key: &str) -> TxHandler {
    let (lens, bk) = (Rc::clone(lens), picker_btn_key.to_owned());
    TxHandler::from_erased(move |s, tx| {
        lens(s).popover_mut().close();
        tx.focus(bk.clone(), true);
    })
}

/// Headless segmented civil date field (`role="group"` containing `role="spinbutton"` year, month,
/// and day parts) with optional calendar popover trigger button and pre-wired [`DatePicker`].
pub struct DateField {
    common: FieldCommon<DateFieldState, DateValue, DateSegment>,
    picker: DatePickerConfig,
    show_picker: bool,
    render_separator: Option<RenderDateSepFn>,
}

impl DateField {
    /// Creates a headless date field displaying `state` (defaults to [`DateOrder::Ymd`],
    /// `allow_empty(true)`, `show_picker(true)`, [`Placement::BottomStart`]).
    pub fn new(state: &DateFieldState) -> DateField {
        DateField {
            common: FieldCommon::new(state.clone()),
            picker: DatePickerConfig::default(),
            show_picker: true,
            render_separator: None,
        }
    }

    impl_segmented_field_builders!(DateFieldState, DateValue, DateSegment);
    impl_date_picker_builders!(DateFieldState);

    /// Whether the trailing calendar popover button is enabled.
    pub fn shows_picker(&self) -> bool {
        self.show_picker
    }

    /// Shows or hides the trailing calendar popover button (default `true`).
    pub fn show_picker(mut self, show: bool) -> Self {
        self.show_picker = show;
        self
    }

    /// Render-prop slot invoked for the separator glyph (`"-"` or `"/"`) between date segments.
    pub fn render_separator(mut self, render: impl Fn(&'static str) -> El + 'static) -> Self {
        self.render_separator = Some(Box::new(render));
        self
    }

    /// Builds the field [`El`] and returns its optional pre-wired [`DatePickerPopover`] handle so
    /// custom design systems can wrap the field and calendar in their own shell and popover chrome.
    pub fn build_parts(mut self) -> (El, Option<DatePickerPopover>) {
        let constraints = DateConstraints::normalized(
            self.common.min,
            self.common.max,
            self.picker.is_date_disabled.take(),
        );
        let spec = DateSpec {
            order: self.picker.order,
            constraints: constraints.clone(),
            allow_empty: self.common.allow_empty,
        };
        let show_invalid =
            (self.common.invalid || self.common.state.is_invalid()) && !self.common.disabled;
        let prefix = self
            .common
            .key
            .clone()
            .unwrap_or_else(|| format!("date-{}", self.common.state.id));
        let picker_open = self.show_picker
            && !self.common.disabled
            && !self.common.read_only
            && self.common.state.is_picker_open();

        let wire = SegmentFieldWiring::from_common(
            &self.common,
            &prefix,
            DateBackend {
                spec: spec.clone(),
                calendar_key: Rc::from([prefix.as_str(), "-calendar"].concat()),
                today: self.picker.today,
                show_picker: self.show_picker,
            },
        );

        let mut seg_row = segments_row(self.common.segments_container.take());
        let active_seg = self.common.state.phase.active_segment();
        for (idx, dseg) in date_segments(spec.order).into_iter().enumerate() {
            if idx > 0 {
                seg_row = seg_row.child(render_date_sep(
                    self.render_separator.as_ref(),
                    spec.order.separator(),
                ));
            }
            let fmt = self.common.state.format_segment(dseg, self.common.labels.as_ref());
            let seg_el = self.common.build_segment(
                wire.as_ref(),
                dseg,
                fmt,
                &prefix,
                active_seg,
                show_invalid,
            );
            seg_row = seg_row.child(seg_el);
        }

        let choose_date_label = self
            .common
            .labels
            .as_ref()
            .map_or("Choose date", DateLabels::choose_date_label);
        let picker_btn = self.show_picker.then(|| {
            self.picker.build_button(
                &prefix,
                choose_date_label,
                picker_open,
                Some(content_key(&[prefix.as_str(), "-popover"].concat())),
                self.common.disabled || self.common.read_only,
                None,
                wire.as_ref()
                    .map(|w| (w.lens(), constraints.min, constraints.max)),
            )
        });

        let box_el = self
            .common
            .finish_container(show_invalid, seg_row, picker_btn, wire.as_ref());

        if !self.show_picker {
            return (box_el, None);
        }

        let pop = self.picker.build_popover(
            &mut self.common,
            wire.as_ref(),
            &prefix,
            picker_open,
            (constraints.min, constraints.max, constraints.disabled),
            |st, picked| {
                let changed = st.value() != Some(picked);
                st.set_value(Some(picked));
                (changed, Some(picked))
            },
        );
        (box_el, Some(pop))
    }

    /// Builds the headless date field and mounts its unstyled calendar [`Popover`](crate::Popover)
    /// into `layer` when `show_picker` and open.
    pub fn build(self, layer: &mut Vec<El>) -> El {
        let (field_el, popover) = self.build_parts();
        match popover {
            Some(pop) => pop.build_popover(field_el, None, layer),
            None => field_el,
        }
    }
}

impl PickerState for DateFieldState {
    fn popover(&self) -> &DatePopoverPhase {
        &self.popover
    }
    fn popover_mut(&mut self) -> &mut DatePopoverPhase {
        &mut self.popover
    }
    fn anchor_date(&self) -> Option<DateValue> {
        self.value()
    }
}

struct DateBackend {
    spec: DateSpec,
    calendar_key: Rc<str>,
    today: Option<DateValue>,
    show_picker: bool,
}

impl FieldBackend for DateBackend {
    impl_common_backend_ops!(DateFieldState, DateValue, DateSegment);

    fn first_segment(&self) -> DateSegment {
        date_segments(self.spec.order)[0]
    }
    fn segments(&self) -> Vec<DateSegment> {
        date_segments(self.spec.order).to_vec()
    }
    fn clear_segment(&self, state: &mut DateFieldState, seg: DateSegment) -> Change<DateValue> {
        state.clear_segment(seg, self.spec.allow_empty);
        state.sync_after_edit(&self.spec)
    }
    fn apply_digit(
        &self,
        state: &mut DateFieldState,
        seg: DateSegment,
        value: u32,
    ) -> Change<DateValue> {
        state.apply_segment_number(seg, value);
        state.sync_after_edit(&self.spec)
    }
    fn is_separator(&self, _seg: DateSegment, text: &str) -> bool {
        matches!(text, "-" | "/" | ".")
    }
    fn digit_bounds(
        &self,
        state: &DateFieldState,
        seg: DateSegment,
    ) -> Option<(u8, u32, u32, bool)> {
        Some(date_digit_bounds(seg, state.max_day_for_current()))
    }
    fn alt_down(
        &self,
        s: StateAccess<'_>,
        lens: &Lens<DateFieldState>,
        read_only: bool,
        tx: &mut Tx,
    ) -> bool {
        if !self.show_picker || read_only {
            return false;
        }
        let st = lens(s);
        let anchor = st.popover.open(
            st.value(),
            self.today,
            self.spec.constraints.min,
            self.spec.constraints.max,
        );
        tx.focus(day_key(&self.calendar_key, anchor), true);
        true
    }
}
