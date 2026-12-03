//! Type-erased handler binding for [`super::ColorPicker`].

use std::rc::Rc;

use rune::{El, TextEdit, Tx};

use super::Hsv;
use crate::TextInput;
pub(super) use crate::controls::erased::{
    DragFn, Erased, KeyFn, SetFn, StepFn, StepLimitFn as LimitFn, TxFn,
};
use crate::controls::erased::{self, Typed, downcast_state};

pub(super) type ChangeFn = SetFn<Hsv>;
pub(super) type LensFn = erased::LensFn<TextEdit>;

const MIXED: &str = "ColorPicker: on_change and hex_field must take the same state type";

pub(super) fn state<S: 'static>(s: &mut Erased) -> &mut S {
    downcast_state::<S>(s, MIXED)
}

pub(super) fn erase_lens<S: 'static>(f: impl for<'a> Fn(&'a mut S) -> &'a mut TextEdit + 'static) -> LensFn {
    erased::erase_lens(MIXED, f)
}

pub(super) trait Bind {
    fn drag(&self, e: El, f: DragFn) -> El;
    fn key(&self, e: El, f: KeyFn) -> El;
    fn step(&self, e: El, f: StepFn) -> El;
    fn step_limit(&self, e: El, f: LimitFn) -> El;
    fn set_value(&self, e: El, f: SetFn) -> El;
    fn press(&self, e: El, f: TxFn) -> El;
    fn hex(&self, t: TextInput, change: TxFn, submit: TxFn) -> TextInput;
}

pub(super) fn typed<S: 'static>() -> Rc<dyn Bind> {
    Rc::new(Typed::<S>::new())
}

impl<S: 'static> Bind for Typed<S> {
    fn drag(&self, e: El, f: DragFn) -> El { self.bind_drag(e, f) }
    fn key(&self, e: El, f: KeyFn) -> El { self.bind_key(e, f) }
    fn step(&self, e: El, f: StepFn) -> El { self.bind_step(e, f) }
    fn step_limit(&self, e: El, f: LimitFn) -> El { self.bind_step_limit(e, f) }
    fn set_value(&self, e: El, f: SetFn) -> El { self.bind_set_value(e, f) }
    fn press(&self, e: El, f: TxFn) -> El { self.bind_press(e, f) }
    fn hex(&self, t: TextInput, change: TxFn, submit: TxFn) -> TextInput {
        t.on_change(move |s: &mut S, tx: &mut Tx| change(s, tx))
            .on_submit(move |s: &mut S, tx: &mut Tx| submit(s, tx))
    }
}
