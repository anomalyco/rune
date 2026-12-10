//! Callback and buffer-binding dispatcher for [`super::NumberPad`].

use std::rc::Rc;

use rune::{StateAccess, Tx, TxHandler};
use rune_headless::{DateTimeValue, DateValue, TimeValue};

use super::date::DatePadBuffer;
use super::entry::{
    NumericEntryConfig, PadEntryOutcome, PadKey, StringEditOutcome, apply_pad_key_to_string,
    pad_key_to_key_event,
};
use super::render::KeyDispatchFn;
use super::time::{DateTimePadBuffer, TimePadBuffer};
use super::NumberPadHaptics;

pub(super) type StringLens = Rc<dyn for<'a> Fn(StateAccess<'a>) -> Option<&'a mut String>>;
pub(super) type DateLens = Rc<dyn for<'a> Fn(StateAccess<'a>) -> Option<&'a mut DatePadBuffer>>;
pub(super) type TimeLens = Rc<dyn for<'a> Fn(StateAccess<'a>) -> Option<&'a mut TimePadBuffer>>;
pub(super) type DateTimeLens =
    Rc<dyn for<'a> Fn(StateAccess<'a>) -> Option<&'a mut DateTimePadBuffer>>;

pub(super) type StringCallback = Rc<dyn Fn(StateAccess<'_>, &str, &mut Tx)>;
pub(super) type KeyCallback = Rc<dyn Fn(StateAccess<'_>, PadKey, &mut Tx)>;
pub(super) type TypedChangeCallback<T> = Rc<dyn Fn(StateAccess<'_>, Option<T>, &mut Tx)>;
pub(super) type TypedCompleteCallback<T> = Rc<dyn Fn(StateAccess<'_>, T, &mut Tx)>;

pub(super) enum Binding {
    String(StringLens),
    Date(DateLens),
    Time(TimeLens),
    DateTime(DateTimeLens),
}

pub(super) struct DispatchConfig {
    pub binding: Option<Binding>,
    pub entry_cfg: NumericEntryConfig,
    pub decimal_separator: String,
    pub route_to_focus: bool,
    pub haptics: NumberPadHaptics,
    pub on_key: Option<KeyCallback>,
    pub on_submit: Option<TxHandler>,
    pub on_change: Option<StringCallback>,
    pub on_complete: Option<StringCallback>,
    pub on_date_change: Option<TypedChangeCallback<DateValue>>,
    pub on_date_complete: Option<TypedCompleteCallback<DateValue>>,
    pub on_time_change: Option<TypedChangeCallback<TimeValue>>,
    pub on_time_complete: Option<TypedCompleteCallback<TimeValue>>,
    pub on_date_time_change: Option<TypedChangeCallback<DateTimeValue>>,
    pub on_date_time_complete: Option<TypedCompleteCallback<DateTimeValue>>,
}

#[derive(Default)]
struct ApplyFlags {
    completed: bool,
    cleared: bool,
    rejected: bool,
}

fn handle_typed_outcome<T: Copy>(
    mut state: StateAccess<'_>,
    outcome: PadEntryOutcome<T>,
    on_change: &Option<TypedChangeCallback<T>>,
    on_complete: &Option<TypedCompleteCallback<T>>,
    tx: &mut Tx,
) -> ApplyFlags {
    let mut flags = ApplyFlags::default();
    match outcome {
        PadEntryOutcome::Changed(v) => {
            if let Some(cb) = on_change {
                cb(state, v, tx);
            }
        }
        PadEntryOutcome::Completed(v) => {
            flags.completed = true;
            if let Some(cb) = on_change {
                cb(state.reborrow(), Some(v), tx);
            }
            if let Some(cb) = on_complete {
                cb(state, v, tx);
            }
        }
        PadEntryOutcome::Cleared => {
            flags.cleared = true;
            if let Some(cb) = on_change {
                cb(state, None, tx);
            }
        }
        PadEntryOutcome::Rejected => flags.rejected = true,
        PadEntryOutcome::Submitted | PadEntryOutcome::Noop => {}
    }
    flags
}

pub(super) fn make_dispatcher(cfg: DispatchConfig) -> KeyDispatchFn {
    Rc::new(move |mut state: StateAccess<'_>, key: PadKey, tx: &mut Tx| {
        let flags = match &cfg.binding {
            Some(Binding::String(lens)) => {
                let mut f = ApplyFlags::default();
                let applied = lens(state.reborrow()).map(|buf| {
                    let outcome = apply_pad_key_to_string(buf, key, &cfg.entry_cfg);
                    (outcome, buf.clone())
                });
                if let Some((outcome, snapshot)) = applied {
                    match outcome {
                        StringEditOutcome::Changed => {
                            if let Some(cb) = &cfg.on_change {
                                cb(state.reborrow(), &snapshot, tx);
                            }
                        }
                        StringEditOutcome::Completed => {
                            f.completed = true;
                            if let Some(cb) = &cfg.on_change {
                                cb(state.reborrow(), &snapshot, tx);
                            }
                            if let Some(cb) = &cfg.on_complete {
                                cb(state.reborrow(), &snapshot, tx);
                            }
                        }
                        StringEditOutcome::Cleared => {
                            f.cleared = true;
                            if let Some(cb) = &cfg.on_change {
                                cb(state.reborrow(), &snapshot, tx);
                            }
                        }
                        StringEditOutcome::Rejected => f.rejected = true,
                        StringEditOutcome::Submitted | StringEditOutcome::Noop => {}
                    }
                }
                f
            }
            Some(Binding::Date(lens)) => lens(state.reborrow())
                .map(|buf| buf.apply(key))
                .map(|o| {
                    handle_typed_outcome(
                        state.reborrow(),
                        o,
                        &cfg.on_date_change,
                        &cfg.on_date_complete,
                        tx,
                    )
                })
                .unwrap_or_default(),
            Some(Binding::Time(lens)) => lens(state.reborrow())
                .map(|buf| buf.apply(key))
                .map(|o| {
                    handle_typed_outcome(
                        state.reborrow(),
                        o,
                        &cfg.on_time_change,
                        &cfg.on_time_complete,
                        tx,
                    )
                })
                .unwrap_or_default(),
            Some(Binding::DateTime(lens)) => lens(state.reborrow())
                .map(|buf| buf.apply(key))
                .map(|o| {
                    handle_typed_outcome(
                        state.reborrow(),
                        o,
                        &cfg.on_date_time_change,
                        &cfg.on_date_time_complete,
                        tx,
                    )
                })
                .unwrap_or_default(),
            None => ApplyFlags::default(),
        };

        if cfg.route_to_focus
            && let Some(ev) = pad_key_to_key_event(key, &cfg.decimal_separator)
        {
            tx.send_key(ev);
        }

        if !flags.rejected {
            let haptic = if flags.completed {
                cfg.haptics.complete.or(cfg.haptics.key)
            } else if flags.cleared || key == PadKey::Clear {
                cfg.haptics.clear.or(cfg.haptics.key)
            } else {
                cfg.haptics.key
            };
            if let Some(h) = haptic {
                tx.haptic(h);
            }
        }

        if let Some(cb) = &cfg.on_key {
            cb(state.reborrow(), key, tx);
        }
        if key == PadKey::Action
            && let Some(cb) = &cfg.on_submit
        {
            cb.call(state, tx);
        }
    })
}