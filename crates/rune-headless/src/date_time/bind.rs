//! Type-erased handler helpers for headless date and time controls built directly on `rune`'s
//! [`StateAccess`] and single-`Rc` handler handles (`TxHandler`, `BoolHandler`, `KeyHandler`,
//! `StepHandler`, `ValueHandler`).

use std::any::Any;
use std::rc::Rc;

use rune::{BoolHandler, KeyEvent, KeyHandler, StateAccess, Tx, TxHandler};

use super::machine::Change;
use crate::{Lens, Notify, OptionalLens, StrHandler, pin_lens, pin_opt_lens};

pub(crate) type LegacyCloseFn = Rc<dyn Fn(&mut (dyn Any + 'static), &mut Tx)>;
pub(crate) type ValueFn<V> = Notify<Option<V>>;
pub(crate) type SelectFn<V> = Notify<V>;

const MIXED: &str =
    "TimeField/DateField/DatePicker/DateTimeField: on_edit and callbacks must take the same state type";

#[allow(clippy::expect_used)]
pub(crate) fn state<'a, S: 'static>(s: StateAccess<'a>) -> &'a mut S {
    s.cast::<S>().expect(MIXED)
}

#[allow(clippy::expect_used)]
pub(crate) fn state_any<'a, S: 'static>(s: &'a mut (dyn Any + 'static)) -> &'a mut S {
    s.downcast_mut::<S>().expect(MIXED)
}

pub(crate) fn erase_lens<S: 'static, St: 'static>(
    f: impl for<'a> Fn(&'a mut S) -> &'a mut St + 'static,
) -> Lens<St> {
    Rc::new(pin_lens(move |s| f(state::<S>(s))))
}

pub(crate) fn erase_opt_lens<S: 'static, St: 'static>(
    f: impl for<'a> Fn(&'a mut S) -> Option<&'a mut St> + 'static,
) -> OptionalLens<St> {
    Rc::new(pin_opt_lens(move |s| f(state::<S>(s))))
}

pub(crate) fn erase_notify<S: 'static, V: 'static>(
    f: impl Fn(&mut S, V, &mut Tx) + 'static,
) -> Notify<V> {
    Rc::new(move |s, v, tx| f(state::<S>(s), v, tx))
}

pub(crate) fn erase_str<S: 'static>(f: impl Fn(&mut S, &str, &mut Tx) + 'static) -> StrHandler {
    Rc::new(move |s, v, tx| f(state::<S>(s), v, tx))
}

pub(crate) fn erase_tx<S: 'static>(f: impl Fn(&mut S, &mut Tx) + 'static) -> TxHandler {
    TxHandler::from_erased(move |s, tx| f(state::<S>(s), tx))
}

pub(crate) fn erase_bool<S: 'static>(f: impl Fn(&mut S, bool, &mut Tx) + 'static) -> BoolHandler {
    BoolHandler::from_erased(move |s, v, tx| f(state::<S>(s), v, tx))
}

pub(crate) fn erase_key<S: 'static>(
    f: impl Fn(&mut S, &KeyEvent, &mut Tx) -> bool + 'static,
) -> KeyHandler {
    KeyHandler::from_erased(move |s, ev, tx| f(state::<S>(s), ev, tx))
}

pub(crate) fn notify_change<V>(
    s: StateAccess<'_>,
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
    mut s: StateAccess<'_>,
    tx: &mut Tx,
    changed: Change<V>,
    committed: Option<V>,
    on_change: &Option<ValueFn<V>>,
    on_commit: &Option<ValueFn<V>>,
) {
    notify_change(s.reborrow(), tx, changed, on_change);
    if let Some(cb) = on_commit {
        cb(s, committed, tx);
    }
}
