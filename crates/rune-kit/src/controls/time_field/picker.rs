//! Built-in [`DatePicker`] [`Popover`] wiring for [`DateTimeField::build_with_picker`](super::DateTimeField::build_with_picker).

use std::rc::Rc;

use rune::{El, HasPopup, Tx, icon, row};

use super::DateTimeFieldState;
use super::bind::{Bind, Erased, LensFn, OptLensFn, TxFn, ValueFn};
use super::machine::DateTimeSpec;
use super::value::{DateTimeValue, DateValue};
use crate::controls::date_picker::{DatePicker, DatePickerEmbed, DatePickerState, DisabledDateFn, day_key};
use crate::{Kit, Placement, Popover, Weekday, glyphs};

pub(super) struct DtPickerOptions {
    pub today: Option<DateValue>,
    pub first_day_of_week: Weekday,
    pub is_date_disabled: Option<DisabledDateFn>,
    pub placement: Placement,
}

impl Default for DtPickerOptions {
    fn default() -> Self {
        DtPickerOptions {
            today: None,
            first_day_of_week: Weekday::Sunday,
            is_date_disabled: None,
            placement: Placement::BottomStart,
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build_picker_button(
    k: &Kit,
    key: String,
    height: f32,
    open: bool,
    controls: Option<String>,
    disabled: bool,
    bind: Option<&Rc<dyn Bind>>,
    toggle: Option<TxFn>,
) -> El {
    let btn_side = (height - 6.0).clamp(18.0, 24.0);
    let icon_color = if disabled { k.c.icon_faint } else { k.c.icon_muted };
    let mut btn = row()
        .key(key)
        .role("button")
        .label("Choose date")
        .has_popup(HasPopup::Dialog)
        .expanded(open)
        .size(btn_side, btn_side)
        .center()
        .radius(k.radius.sm)
        .child(icon(&glyphs::CALENDAR, 14.0).color(icon_color))
        .disabled(disabled);
    if let Some(ctrl) = controls.filter(|s| !s.is_empty()) {
        btn = btn.controls(ctrl);
    }
    if !disabled {
        btn = k.interactive(btn.focusable(true).hit());
        if let (Some(bind), Some(toggle)) = (bind, toggle) {
            btn = bind.press(btn, toggle);
        }
    }
    btn
}

pub(super) struct DtPickerConfig {
    pub popover_key: String,
    pub calendar_key: String,
    pub picker_btn_key: String,
    pub label: Option<String>,
    pub placement: Placement,
    pub today: Option<DateValue>,
    pub first_day_of_week: Weekday,
    pub is_date_disabled: Option<DisabledDateFn>,
    pub spec: DateTimeSpec,
    pub open: bool,
    pub full_width: bool,
}

pub(super) struct DtPickerHooks {
    pub bind: Rc<dyn Bind>,
    pub lens: LensFn<DateTimeFieldState>,
    pub on_change: Option<ValueFn<DateTimeValue>>,
    pub on_commit: Option<ValueFn<DateTimeValue>>,
}

pub(super) fn make_toggle_handler(
    lens: LensFn<DateTimeFieldState>,
    calendar_key: String,
    picker_btn_key: String,
    today: Option<DateValue>,
    min_date: Option<DateValue>,
    max_date: Option<DateValue>,
) -> TxFn {
    Rc::new(move |s: &mut Erased, tx: &mut Tx| {
        let st = lens(s);
        if st.is_picker_open() {
            st.close_picker();
            tx.focus(picker_btn_key.clone(), true);
        } else {
            let anchor = st.popover.open(st.date(), today, min_date, max_date);
            tx.focus(day_key(&calendar_key, anchor), true);
        }
    })
}

pub(super) fn wrap_with_picker_popover(
    k: &Kit,
    field_el: El,
    state: &DateTimeFieldState,
    cfg: DtPickerConfig,
    hooks: Option<DtPickerHooks>,
    layer: &mut Vec<El>,
) -> El {
    let popover_label = cfg
        .label
        .filter(|l| !l.trim().is_empty())
        .unwrap_or_else(|| "Choose date".to_owned());
    let mut popover = Popover::new(&cfg.popover_key)
        .trigger(field_el)
        .label(popover_label.clone())
        .placement(cfg.placement)
        .padding(8.0)
        .open(cfg.open);

    if let Some(h) = &hooks {
        let (lens, btn_key) = (Rc::clone(&h.lens), cfg.picker_btn_key.clone());
        popover = h.bind.popover_close(
            popover,
            Rc::new(move |s: &mut Erased, tx: &mut Tx| {
                lens(s).close_picker();
                tx.focus(btn_key.clone(), true);
            }),
        );
    }

    if cfg.open && let Some(picker_state) = state.picker() {
        let min_date = cfg.spec.min.map(DateTimeValue::date);
        let max_date = cfg.spec.max.map(DateTimeValue::date);
        let picker_el = match hooks {
            Some(h) => {
                let lens_opt: OptLensFn<DatePickerState> = {
                    let lens = Rc::clone(&h.lens);
                    Rc::new(move |s: &mut Erased| lens(s).picker_mut())
                };
                let on_select = {
                    let lens = Rc::clone(&h.lens);
                    let on_change = h.on_change.clone();
                    let on_commit = h.on_commit.clone();
                    let btn_key = cfg.picker_btn_key.clone();
                    let spec = cfg.spec;
                    Rc::new(move |s: &mut Erased, picked: DateValue, tx: &mut Tx| {
                        let st = lens(s);
                        let prev = st.value();
                        st.set_date(Some(picked));
                        if spec.is_bounded() && let Some(dt) = st.assembled(&spec) {
                            let clamped = spec.clamp(dt);
                            st.sync_slots_from(clamped);
                            st.set_value(Some(clamped));
                        }
                        let next = st.value();
                        st.close_picker();
                        tx.focus(btn_key.clone(), true);
                        if next != prev && let Some(cb) = &on_change {
                            cb(s, next, tx);
                        }
                        if let Some(cb) = &on_commit {
                            cb(s, next, tx);
                        }
                    })
                };
                let on_escape = {
                    let lens = Rc::clone(&h.lens);
                    let btn_key = cfg.picker_btn_key;
                    Rc::new(move |s: &mut Erased, tx: &mut Tx| {
                        lens(s).close_picker();
                        tx.focus(btn_key.clone(), true);
                    })
                };
                DatePicker::with_erased(
                    picker_state,
                    DatePickerEmbed {
                        key: cfg.calendar_key,
                        label: Some(popover_label),
                        today: cfg.today,
                        min: min_date,
                        max: max_date,
                        first_day_of_week: cfg.first_day_of_week,
                        is_disabled: cfg.is_date_disabled,
                        bind: Some(h.bind),
                        lens: Some(lens_opt),
                        on_select: Some(on_select),
                        on_escape: Some(on_escape),
                    },
                )
                .build(k)
            }
            None => DatePicker::with_erased(
                picker_state,
                DatePickerEmbed {
                    key: cfg.calendar_key,
                    label: Some(popover_label),
                    today: cfg.today,
                    min: min_date,
                    max: max_date,
                    first_day_of_week: cfg.first_day_of_week,
                    is_disabled: cfg.is_date_disabled,
                    bind: None,
                    lens: None,
                    on_select: None,
                    on_escape: None,
                },
            )
            .build(k),
        };
        popover = popover.child(picker_el);
    }

    let out = popover.build(k, layer);
    if cfg.full_width { out.w_full() } else { out }
}
