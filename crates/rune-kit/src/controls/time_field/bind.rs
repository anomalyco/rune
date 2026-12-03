//! Type-erased handler binding for [`super::TimeField`], [`super::DateTimeField`],
//! [`crate::DateField`], and [`crate::DatePicker`].

use std::rc::Rc;

use rune::{El, Tx};

pub(crate) use crate::controls::erased::{
    Erased, FocusFn, KeyFn, LensFn, OptLensFn, SetFn, StepFn, StepLimitFn, TxFn,
};
use crate::controls::erased::{self, Typed, downcast_state};

pub(crate) type ValueFn<V> = SetFn<Option<V>>;
pub(crate) type SelectFn<V> = SetFn<V>;

const MIXED: &str = "TimeField/DateField/DatePicker/DateTimeField: on_edit and callbacks must take the same state type";

pub(crate) fn state<S: 'static>(s: &mut Erased) -> &mut S {
    downcast_state::<S>(s, MIXED)
}

pub(crate) fn erase_lens<S: 'static, St: 'static>(
    f: impl for<'a> Fn(&'a mut S) -> &'a mut St + 'static,
) -> LensFn<St> {
    erased::erase_lens(MIXED, f)
}

pub(crate) fn erase_opt_lens<S: 'static, St: 'static>(
    f: impl for<'a> Fn(&'a mut S) -> Option<&'a mut St> + 'static,
) -> OptLensFn<St> {
    erased::erase_opt_lens(MIXED, f)
}

pub(crate) trait Bind {
    fn key(&self, e: El, f: KeyFn) -> El;
    fn focus_change(&self, e: El, f: FocusFn) -> El;
    fn focus_within_change(&self, e: El, f: FocusFn) -> El;
    fn step(&self, e: El, f: StepFn) -> El;
    fn step_limit(&self, e: El, f: StepLimitFn) -> El;
    fn set_value(&self, e: El, f: SetFn) -> El;
    fn press(&self, e: El, f: TxFn) -> El;
    fn popover_close(&self, p: crate::Popover, f: TxFn) -> crate::Popover;
}

pub(crate) fn typed<S: 'static>() -> Rc<dyn Bind> {
    Rc::new(Typed::<S>::new())
}

impl<S: 'static> Bind for Typed<S> {
    fn key(&self, e: El, f: KeyFn) -> El { self.bind_key(e, f) }
    fn focus_change(&self, e: El, f: FocusFn) -> El { self.bind_focus_change(e, f) }
    fn focus_within_change(&self, e: El, f: FocusFn) -> El { self.bind_focus_within_change(e, f) }
    fn step(&self, e: El, f: StepFn) -> El { self.bind_step(e, f) }
    fn step_limit(&self, e: El, f: StepLimitFn) -> El { self.bind_step_limit(e, f) }
    fn set_value(&self, e: El, f: SetFn) -> El { self.bind_set_value(e, f) }
    fn press(&self, e: El, f: TxFn) -> El { self.bind_press(e, f) }
    fn popover_close(&self, p: crate::Popover, f: TxFn) -> crate::Popover {
        p.on_close_tx(move |s: &mut S, tx: &mut Tx| f(s, tx))
    }
}
