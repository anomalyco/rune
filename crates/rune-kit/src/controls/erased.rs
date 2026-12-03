//! Shared type-erased callback aliases, state downcasting, and element handler attachment used by
//! stateful controls (`CodeEditor`, `NumberField`, `TimeField`, `DateField`, `DatePicker`,
//! `DateTimeField`, and `ColorPicker`) so their builders and layouts compile once instead of
//! monomorphizing per application state type.

use std::any::Any;
use std::marker::PhantomData;
use std::rc::Rc;

use rune::{Drag, El, KeyEvent, Tx};

/// Type-erased application state passed through control callbacks.
pub(crate) type Erased = dyn Any;

pub(crate) type LensFn<T> = Rc<dyn for<'a> Fn(&'a mut Erased) -> &'a mut T>;
pub(crate) type OptLensFn<T> = Rc<dyn for<'a> Fn(&'a mut Erased) -> Option<&'a mut T>>;
pub(crate) type TxFn = Rc<dyn Fn(&mut Erased, &mut Tx)>;
pub(crate) type FocusFn = Rc<dyn Fn(&mut Erased, bool, &mut Tx)>;
pub(crate) type KeyFn = Rc<dyn Fn(&mut Erased, &KeyEvent, &mut Tx) -> bool>;
pub(crate) type SetFn<T = f64> = Rc<dyn Fn(&mut Erased, T, &mut Tx)>;
pub(crate) type StepFn = SetFn<i32>;
pub(crate) type StepLimitFn = SetFn<bool>;
pub(crate) type DragFn = Rc<dyn Fn(&mut Erased, &mut Drag, &mut Tx)>;

#[allow(clippy::expect_used)]
pub(crate) fn downcast_state<'a, S: 'static>(s: &'a mut Erased, mixed_msg: &'static str) -> &'a mut S {
    s.downcast_mut::<S>().expect(mixed_msg)
}

fn lens_fn<T, F: for<'a> Fn(&'a mut Erased) -> &'a mut T + 'static>(f: F) -> F {
    f
}

fn opt_lens_fn<T, F: for<'a> Fn(&'a mut Erased) -> Option<&'a mut T> + 'static>(f: F) -> F {
    f
}

pub(crate) fn erase_lens<S: 'static, T: 'static>(
    mixed_msg: &'static str,
    f: impl for<'a> Fn(&'a mut S) -> &'a mut T + 'static,
) -> LensFn<T> {
    Rc::new(lens_fn(move |s| f(downcast_state::<S>(s, mixed_msg))))
}

pub(crate) fn erase_opt_lens<S: 'static, T: 'static>(
    mixed_msg: &'static str,
    f: impl for<'a> Fn(&'a mut S) -> Option<&'a mut T> + 'static,
) -> OptLensFn<T> {
    Rc::new(opt_lens_fn(move |s| f(downcast_state::<S>(s, mixed_msg))))
}

/// Zero-sized concrete state witness implementing each control's erased `Bind` trait.
pub(crate) struct Typed<S>(PhantomData<fn(&mut S)>);

impl<S> Typed<S> {
    pub(crate) const fn new() -> Self {
        Self(PhantomData)
    }
}

impl<S: 'static> Typed<S> {
    pub(crate) fn bind_key(&self, e: El, f: KeyFn) -> El {
        e.on_key(move |s: &mut S, ev: &KeyEvent, tx: &mut Tx| f(s, ev, tx))
    }

    pub(crate) fn bind_input_key(&self, e: El, f: KeyFn) -> El {
        e.on_input_key(move |s: &mut S, ev: &KeyEvent, tx: &mut Tx| f(s, ev, tx))
    }

    pub(crate) fn bind_input_change(&self, e: El, f: TxFn) -> El {
        e.on_input_change(move |s: &mut S, tx: &mut Tx| f(s, tx))
    }

    pub(crate) fn bind_submit(&self, e: El, f: TxFn) -> El {
        e.on_submit(move |s: &mut S, tx: &mut Tx| f(s, tx))
    }

    pub(crate) fn bind_focus_lost(&self, e: El, f: TxFn) -> El {
        e.on_focus_lost(move |s: &mut S, tx: &mut Tx| f(s, tx))
    }

    pub(crate) fn bind_focus_change(&self, e: El, f: FocusFn) -> El {
        e.on_focus_change(move |s: &mut S, focused: bool, tx: &mut Tx| f(s, focused, tx))
    }

    pub(crate) fn bind_focus_within_change(&self, e: El, f: FocusFn) -> El {
        e.on_focus_within_change(move |s: &mut S, within: bool, tx: &mut Tx| f(s, within, tx))
    }

    pub(crate) fn bind_step(&self, e: El, f: StepFn) -> El {
        e.on_step(move |s: &mut S, delta: i32, tx: &mut Tx| f(s, delta, tx))
    }

    pub(crate) fn bind_step_limit(&self, e: El, f: StepLimitFn) -> El {
        e.on_step_limit(move |s: &mut S, max: bool, tx: &mut Tx| f(s, max, tx))
    }

    pub(crate) fn bind_set_value(&self, e: El, f: SetFn) -> El {
        e.on_set_value(move |s: &mut S, v: f64, tx: &mut Tx| f(s, v, tx))
    }

    pub(crate) fn bind_press(&self, e: El, f: TxFn) -> El {
        e.on_press_tx(move |s: &mut S, tx: &mut Tx| f(s, tx))
    }

    pub(crate) fn bind_drag(&self, e: El, f: DragFn) -> El {
        e.on_drag(move |s: &mut S, d: &mut Drag, tx: &mut Tx| f(s, d, tx))
    }
}
