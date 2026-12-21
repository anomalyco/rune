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
use super::value::{DateFieldFormat, DateSep, DateValue, MAX_YEAR, MIN_YEAR, Weekday};
use super::wiring::{
    FieldBackend, FieldCommon, Outcome, SegmentFieldWiring, impl_common_backend_ops,
    impl_segmented_field_builders, segments_row,
};
use crate::{Lens, OptionalLens, Placement, content_key, pin_opt_lens};

pub(super) enum RenderDateSep {
    Static(Box<dyn Fn(&'static str) -> El>),
    Dynamic(Box<dyn Fn(&str) -> El>),
}
pub(super) type RenderPickerBtnFn = Box<dyn Fn(PickerButtonState<'_>) -> El>;
pub(super) type MakeLegacyClose = Box<dyn FnOnce(String) -> LegacyCloseFn>;

pub(super) struct DatePickerConfig {
    pub(super) explicit_format: Option<DateFieldFormat>,
    pub(super) locale_format: Option<DateFieldFormat>,
    pub(super) sep_override: Option<([DateSep; 2], DateSep)>,
    pub(super) today: Option<DateValue>,
    pub(super) explicit_first_day: Option<Weekday>,
    pub(super) locale_first_day: Option<Weekday>,
    pub(super) is_date_disabled: Option<DisabledDateFn>,
    pub(super) year_navigation: bool,
    pub(super) placement: Placement,
    pub(super) legacy_close: Option<MakeLegacyClose>,
    pub(super) render_picker_button: Option<RenderPickerBtnFn>,
}

impl Default for DatePickerConfig {
    fn default() -> Self {
        Self {
            explicit_format: None,
            locale_format: None,
            sep_override: None,
            today: None,
            explicit_first_day: None,
            locale_first_day: None,
            is_date_disabled: None,
            year_navigation: true,
            placement: Placement::BottomStart,
            legacy_close: None,
            render_picker_button: None,
        }
    }
}

impl DatePickerConfig {
    pub(super) fn apply_locale(&mut self, locale: &str) {
        self.locale_format = Some(DateFieldFormat::from_locale(locale));
        self.locale_first_day = Weekday::try_first_day_from_locale(locale);
    }

    pub(super) fn resolved_format(&self) -> DateFieldFormat {
        let mut fmt = self
            .explicit_format
            .or(self.locale_format)
            .unwrap_or_else(DateFieldFormat::iso);
        if let Some(([s0, s1], trail)) = self.sep_override {
            fmt = fmt.with_separators([s0.as_str(), s1.as_str()], trail.as_str());
        }
        fmt
    }

    pub(super) fn resolved_first_day(&self) -> Weekday {
        self.explicit_first_day
            .or(self.locale_first_day)
            .unwrap_or(Weekday::Sunday)
    }
}

struct PopoverInputs<'a> {
    prefix: &'a str,
    picker_open: bool,
    labels: Option<DateLabels>,
    label: Option<String>,
    picker_state: Option<&'a DatePickerState>,
    constraints: (Option<DateValue>, Option<DateValue>, Option<DisabledDateFn>),
    has_wire: bool,
}

struct PopoverEmbedHooks {
    lens: OptionalLens<DatePickerState>,
    on_select: SelectFn<DateValue>,
    on_escape: TxHandler,
}

impl DatePickerConfig {
    #[inline]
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
        let toggle = custom_toggle.or_else(|| {
            toggle_ctx.map(|(lens, min, max)| make_picker_toggle(lens, prefix, self.today, min, max))
        });
        self.build_button_inner(prefix, choose_date_label, open, controls, disabled, toggle)
    }

    #[inline(never)]
    fn build_button_inner(
        &self,
        prefix: &str,
        choose_date_label: &str,
        open: bool,
        controls: Option<String>,
        disabled: bool,
        toggle: Option<TxHandler>,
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
            button_key,
            choose_date_label,
            open,
            controls,
            disabled,
        );
        if !disabled && let Some(toggle) = toggle {
            btn = btn.on_press(toggle);
        }
        btn
    }

    #[inline]
    pub(super) fn build_popover<B: FieldBackend>(
        self,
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
        let mut apply_pick = Some(apply_pick);
        let inputs = PopoverInputs {
            prefix,
            picker_open,
            labels: common.labels.take(),
            label: common.label.take(),
            picker_state: picker_open.then(|| common.state.popover().picker()).flatten(),
            constraints,
            has_wire: wire.is_some(),
        };
        self.build_popover_inner(
            inputs,
            &|bk: &str| wire.map(|w| make_picker_close(w.lens(), bk)),
            &mut |bk: &str| Some(make_popover_embed_hooks(wire?, bk, apply_pick.take()?)),
        )
    }

    #[inline(never)]
    fn build_popover_inner(
        mut self,
        inputs: PopoverInputs<'_>,
        make_close: &dyn Fn(&str) -> Option<TxHandler>,
        make_embed: &mut dyn FnMut(&str) -> Option<PopoverEmbedHooks>,
    ) -> DatePickerPopover {
        let (min, max, is_disabled) = inputs.constraints;
        let popover_key = [inputs.prefix, "-popover"].concat();
        let calendar_key = [inputs.prefix, "-calendar"].concat();
        let picker_btn_key = seg_key(inputs.prefix, "picker");
        let labels = inputs.labels;
        let popover_label = inputs.label.unwrap_or_else(|| {
            labels
                .as_ref()
                .map_or("Choose date", DateLabels::choose_date_label)
                .to_owned()
        });
        let on_close = make_close(&picker_btn_key);
        let on_close_any = if inputs.has_wire {
            self.legacy_close.take().map(|m| m(picker_btn_key.clone()))
        } else {
            None
        };
        let picker = inputs.picker_state.map(|picker_state| {
            let (lens, on_select, on_escape) = match make_embed(&picker_btn_key) {
                Some(h) => (Some(h.lens), Some(h.on_select), Some(h.on_escape)),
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
                    first_day_of_week: self.resolved_first_day(),
                    is_disabled,
                    year_navigation: self.year_navigation,
                    lens,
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
            inputs.picker_open,
            self.year_navigation,
            on_close,
            on_close_any,
            picker,
        )
    }
}

fn make_picker_toggle<St: PickerState>(
    lens: &Lens<St>,
    prefix: &str,
    today: Option<DateValue>,
    min: Option<DateValue>,
    max: Option<DateValue>,
) -> TxHandler {
    let (lens, cal, bk) =
        (Rc::clone(lens), [prefix, "-calendar"].concat(), seg_key(prefix, "picker"));
    TxHandler::from_erased(move |s, tx| {
        let st = lens(s);
        let selected = if st.popover().is_open() { None } else { st.anchor_date() };
        toggle_popover(st.popover_mut(), selected, today, min, max, (bk.as_str(), cal.as_str()), tx);
    })
}

#[inline(never)]
fn toggle_popover(
    popover: &mut DatePopoverPhase,
    selected: Option<DateValue>,
    today: Option<DateValue>,
    min: Option<DateValue>,
    max: Option<DateValue>,
    keys: (&str, &str),
    tx: &mut Tx,
) {
    if popover.is_open() {
        popover.close();
        tx.focus(keys.0.to_owned(), tx.by_keys());
    } else {
        let anchor = popover.open(selected, today, min, max);
        tx.focus(day_key(keys.1, anchor), tx.by_keys());
    }
}

fn make_popover_embed_hooks<B: FieldBackend>(
    w: &SegmentFieldWiring<B>,
    picker_btn_key: &str,
    apply_pick: impl Fn(&mut B::State, DateValue) -> (bool, Option<B::Value>) + 'static,
) -> PopoverEmbedHooks
where
    B::State: PickerState,
{
    let lens_p = Rc::clone(w.lens());
    let lens: OptionalLens<DatePickerState> =
        Rc::new(pin_opt_lens(move |s| lens_p(s).popover_mut().picker_mut()));
    let (lens_s, on_change, on_commit, bk_s) =
        (Rc::clone(w.lens()), w.on_change(), w.on_commit(), picker_btn_key.to_owned());
    let on_select: SelectFn<DateValue> =
        Rc::new(move |mut s: StateAccess<'_>, picked: DateValue, tx: &mut Tx| {
            let st = lens_s(s.reborrow());
            let (changed, next) = apply_pick(st, picked);
            st.popover_mut().close();
            tx.focus(bk_s.clone(), tx.by_keys());
            if changed && let Some(cb) = &on_change {
                cb(s.reborrow(), next, tx);
            }
            if let Some(cb) = &on_commit {
                cb(s, next, tx);
            }
        });
    let on_escape = make_picker_close(w.lens(), picker_btn_key);
    PopoverEmbedHooks { lens, on_select, on_escape }
}

macro_rules! impl_date_picker_builders {
    ($State:ty) => {
        /// Sets the date segment order (default [`super::DateOrder::Ymd`], `YYYY-MM-DD`).
        pub fn date_order(mut self, order: $crate::date_time::DateOrder) -> Self {
            self.picker.explicit_format = Some($crate::date_time::DateFieldFormat::from_order(order));
            self.picker.sep_override = None;
            self
        }
        /// Sets the complete date segment order, gap separators, trailing literal, and padding.
        pub fn format(mut self, format: $crate::date_time::DateFieldFormat) -> Self {
            self.picker.explicit_format = Some(format);
            self.picker.sep_override = None;
            self
        }
        /// Sets both gap separators between date segments and clears any trailing literal.
        pub fn separator(mut self, sep: &str) -> Self {
            let s = $crate::date_time::DateSep::new(sep);
            self.picker.sep_override = Some(([s, s], $crate::date_time::DateSep::EMPTY));
            self
        }
        /// Sets both gap separators and an optional trailing literal after the third date segment.
        pub fn separators(mut self, separators: [&str; 2], trailing: &str) -> Self {
            self.picker.sep_override = Some((
                [
                    $crate::date_time::DateSep::new(separators[0]),
                    $crate::date_time::DateSep::new(separators[1]),
                ],
                $crate::date_time::DateSep::new(trailing),
            ));
            self
        }
        /// Highlights `date` as today in the calendar popover and uses it as the default open month.
        pub fn today(mut self, date: $crate::date_time::DateValue) -> Self { self.picker.today = Some(date); self }
        /// Sets the first column weekday of the calendar popover (overrides any [`Self::locale`]).
        pub fn first_day_of_week(mut self, day: $crate::date_time::Weekday) -> Self {
            self.picker.explicit_first_day = Some(day);
            self
        }
        /// Marks dates matching `f` as disabled in the calendar popover.
        pub fn is_date_disabled(mut self, f: impl Fn($crate::date_time::DateValue) -> bool + 'static) -> Self { self.picker.is_date_disabled = Some(std::rc::Rc::new(f)); self }
        /// Shows or hides the previous/next year buttons in the calendar popover header (default `true`).
        pub fn year_navigation(mut self, show: bool) -> Self { self.picker.year_navigation = show; self }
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
                    tx.focus(btn_key.clone(), tx.by_keys());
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

pub(super) fn render_date_sep(render: Option<&RenderDateSep>, glyph: &str) -> El {
    match render {
        Some(RenderDateSep::Dynamic(f)) => f(glyph),
        Some(RenderDateSep::Static(f)) => match DateSep::new(glyph).as_static_str() {
            Some(s) => f(s),
            None => text(glyph.to_owned()).unselectable().a11y_hidden(),
        },
        None => text(glyph.to_owned()).unselectable().a11y_hidden(),
    }
}

pub(super) fn matches_date_separator(format: &DateFieldFormat, text: &str) -> bool {
    if matches!(text, "-" | "/" | ".") {
        return true;
    }
    for idx in 0..2 {
        let sep = format.separator(idx);
        if !sep.is_empty() && (text == sep || (!sep.trim().is_empty() && text == sep.trim())) {
            return true;
        }
    }
    false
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
        tx.focus(bk.clone(), tx.by_keys());
    })
}

/// Headless segmented civil date field (`role="group"` containing `role="spinbutton"` year, month,
/// and day parts) with optional calendar popover trigger button and pre-wired [`DatePicker`].
pub struct DateField {
    common: FieldCommon<DateFieldState, DateValue, DateSegment>,
    picker: DatePickerConfig,
    show_picker: bool,
    render_separator: Option<RenderDateSep>,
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

    /// Derives the date format (segment order, separators, padding) and calendar
    /// `first_day_of_week` from a BCP 47 or POSIX locale tag. Explicit [`Self::format`],
    /// [`Self::date_order`], and [`Self::first_day_of_week`] calls take precedence regardless of
    /// call order.
    pub fn locale(mut self, locale: &str) -> Self {
        self.picker.apply_locale(locale);
        self
    }

    /// Whether the trailing calendar popover button is enabled.
    pub fn shows_picker(&self) -> bool {
        self.show_picker
    }

    /// Shows or hides the trailing calendar popover button (default `true`).
    pub fn show_picker(mut self, show: bool) -> Self {
        self.show_picker = show;
        self
    }

    /// Render-prop slot invoked for each standard static separator literal between (and
    /// optionally after) date segments. Use [`Self::render_separator_str`] to handle arbitrary
    /// custom separator strings.
    pub fn render_separator(mut self, render: impl Fn(&'static str) -> El + 'static) -> Self {
        self.render_separator = Some(RenderDateSep::Static(Box::new(render)));
        self
    }

    /// Render-prop slot invoked for every separator literal (including arbitrary custom strings)
    /// between and optionally after date segments.
    pub fn render_separator_str(mut self, render: impl Fn(&str) -> El + 'static) -> Self {
        self.render_separator = Some(RenderDateSep::Dynamic(Box::new(render)));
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
            format: self.picker.resolved_format(),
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
        for (idx, dseg) in date_segments(spec.format.order()).into_iter().enumerate() {
            if idx > 0 {
                let sep = spec.format.separator(idx - 1);
                if !sep.is_empty() {
                    seg_row = seg_row.child(render_date_sep(self.render_separator.as_ref(), sep));
                }
            }
            let fmt = self
                .common
                .state
                .format_segment(dseg, &spec.format, self.common.labels.as_ref());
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
        if !spec.format.trailing().is_empty() {
            seg_row = seg_row.child(render_date_sep(
                self.render_separator.as_ref(),
                spec.format.trailing(),
            ));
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
            .finish_container(&prefix, show_invalid, seg_row, picker_btn, wire.as_ref());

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
        date_segments(self.spec.format.order())[0]
    }
    fn segments(&self) -> Vec<DateSegment> {
        date_segments(self.spec.format.order()).to_vec()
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
        matches_date_separator(&self.spec.format, text)
    }
    fn apply_paste(&self, state: &mut DateFieldState, text: &str) -> Outcome<DateValue> {
        let parsed = DateValue::parse_with(text, &self.spec.format)?;
        state.apply_paste(parsed, &self.spec)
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
