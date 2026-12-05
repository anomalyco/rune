//! Type-erased handler binding for headless date and time controls so builders compile once
//! instead of monomorphizing per application state type.

use std::any::Any;
use std::marker::PhantomData;
use std::rc::Rc;

use rune::{El, KeyEvent, Tx};

use super::machine::Change;
use crate::{Dismiss, Popover};

pub(crate) type Erased = dyn Any;
pub(crate) type LensFn<T> = Rc<dyn for<'a> Fn(&'a mut Erased) -> &'a mut T>;
pub(crate) type OptLensFn<T> = Rc<dyn for<'a> Fn(&'a mut Erased) -> Option<&'a mut T>>;
pub(crate) type TxFn = Rc<dyn Fn(&mut Erased, &mut Tx)>;
pub(crate) type FocusFn = Rc<dyn Fn(&mut Erased, bool, &mut Tx)>;
pub(crate) type KeyFn = Rc<dyn Fn(&mut Erased, &KeyEvent, &mut Tx) -> bool>;
pub(crate) type SetFn<T = f64> = Rc<dyn Fn(&mut Erased, T, &mut Tx)>;
pub(crate) type StepFn = SetFn<i32>;
pub(crate) type StepLimitFn = SetFn<bool>;
pub(crate) type ValueFn<V> = SetFn<Option<V>>;
pub(crate) type SelectFn<V> = SetFn<V>;

const MIXED: &str =
    "TimeField/DateField/DatePicker/DateTimeField: on_edit and callbacks must take the same state type";

#[allow(clippy::expect_used)]
pub(crate) fn state<S: 'static>(s: &mut Erased) -> &mut S {
    s.downcast_mut::<S>().expect(MIXED)
}

fn lens_fn<T, F: for<'a> Fn(&'a mut Erased) -> &'a mut T + 'static>(f: F) -> F {
    f
}

fn opt_lens_fn<T, F: for<'a> Fn(&'a mut Erased) -> Option<&'a mut T> + 'static>(f: F) -> F {
    f
}

pub(crate) fn erase_lens<S: 'static, St: 'static>(
    f: impl for<'a> Fn(&'a mut S) -> &'a mut St + 'static,
) -> LensFn<St> {
    Rc::new(lens_fn(move |s| f(state::<S>(s))))
}

pub(crate) fn erase_opt_lens<S: 'static, St: 'static>(
    f: impl for<'a> Fn(&'a mut S) -> Option<&'a mut St> + 'static,
) -> OptLensFn<St> {
    Rc::new(opt_lens_fn(move |s| f(state::<S>(s))))
}

pub(crate) trait Bind {
    fn key(&self, e: El, f: KeyFn) -> El;
    fn focus_change(&self, e: El, f: FocusFn) -> El;
    fn focus_within_change(&self, e: El, f: FocusFn) -> El;
    fn step(&self, e: El, f: StepFn) -> El;
    fn step_limit(&self, e: El, f: StepLimitFn) -> El;
    fn set_value(&self, e: El, f: SetFn) -> El;
    fn press(&self, e: El, f: TxFn) -> El;
    fn popover_close(&self, p: Popover, f: TxFn) -> Popover;
    fn dismiss(&self, scrim_key: String, escape: bool, f: TxFn) -> Dismiss;
}

struct Typed<S>(PhantomData<fn(&mut S)>);

pub(crate) fn typed<S: 'static>() -> Rc<dyn Bind> {
    Rc::new(Typed::<S>(PhantomData))
}

impl<S: 'static> Bind for Typed<S> {
    fn key(&self, e: El, f: KeyFn) -> El {
        e.on_key(move |s: &mut S, ev: &KeyEvent, tx: &mut Tx| f(s, ev, tx))
    }
    fn focus_change(&self, e: El, f: FocusFn) -> El {
        e.on_focus_change(move |s: &mut S, focused: bool, tx: &mut Tx| f(s, focused, tx))
    }
    fn focus_within_change(&self, e: El, f: FocusFn) -> El {
        e.on_focus_within_change(move |s: &mut S, within: bool, tx: &mut Tx| f(s, within, tx))
    }
    fn step(&self, e: El, f: StepFn) -> El {
        e.on_step(move |s: &mut S, delta: i32, tx: &mut Tx| f(s, delta, tx))
    }
    fn step_limit(&self, e: El, f: StepLimitFn) -> El {
        e.on_step_limit(move |s: &mut S, to_max: bool, tx: &mut Tx| f(s, to_max, tx))
    }
    fn set_value(&self, e: El, f: SetFn) -> El {
        e.on_set_value(move |s: &mut S, target: f64, tx: &mut Tx| f(s, target, tx))
    }
    fn press(&self, e: El, f: TxFn) -> El {
        e.on_press_tx(move |s: &mut S, tx: &mut Tx| f(s, tx))
    }
    fn popover_close(&self, p: Popover, f: TxFn) -> Popover {
        p.on_close_tx(move |s: &mut S, tx: &mut Tx| f(s, tx))
    }
    fn dismiss(&self, scrim_key: String, escape: bool, f: TxFn) -> Dismiss {
        if escape {
            Dismiss::non_modal_tx(scrim_key, move |s: &mut S, tx: &mut Tx| f(s, tx))
        } else {
            Dismiss::outside_only_tx(scrim_key, move |s: &mut S, tx: &mut Tx| f(s, tx))
        }
    }
}

pub(crate) fn notify_change<V>(
    s: &mut Erased,
    tx: &mut Tx,
    changed: Change<V>,
    on_change: &Option<ValueFn<V>>,
) {
    match changed {
        Change::Set(v) => {
            if let Some(cb) = on_change {
                cb(s, Some(v), tx);
            }
        }
        Change::Cleared => {
            if let Some(cb) = on_change {
                cb(s, None, tx);
            }
        }
        Change::Unchanged => {}
    }
}

pub(crate) fn notify<V>(
    s: &mut Erased,
    tx: &mut Tx,
    changed: Change<V>,
    committed: Option<V>,
    on_change: &Option<ValueFn<V>>,
    on_commit: &Option<ValueFn<V>>,
) {
    notify_change(s, tx, changed, on_change);
    if let Some(cb) = on_commit {
        cb(s, committed, tx);
    }
}
