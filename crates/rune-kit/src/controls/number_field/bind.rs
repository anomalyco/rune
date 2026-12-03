//! Type-erased handler binding for [`super::NumberField`].

use std::rc::Rc;

use rune::{El, PointerEvent, Tx};

use super::{NumberFieldState, ScrubPhase};
pub(super) use crate::controls::erased::{DragFn, Erased, FocusFn, KeyFn, SetFn, StepFn, TxFn};
use crate::controls::erased::{self, Typed, downcast_state};

pub(super) type LensFn = erased::LensFn<NumberFieldState>;
pub(super) type ValueFn = SetFn<Option<f64>>;
pub(super) type ScrubFn = Rc<dyn Fn(&mut Erased, f64, ScrubPhase, &mut Tx)>;
pub(super) type PointerMoveFn = SetFn<PointerEvent>;

const MIXED: &str = "NumberField: on_edit and callbacks must take the same state type";

pub(super) fn state<S: 'static>(s: &mut Erased) -> &mut S {
    downcast_state::<S>(s, MIXED)
}

pub(super) fn erase_lens<S: 'static>(
    f: impl for<'a> Fn(&'a mut S) -> &'a mut NumberFieldState + 'static,
) -> LensFn {
    erased::erase_lens(MIXED, f)
}

pub(super) trait Bind {
    fn edit(&self, e: El, lens: LensFn) -> El;
    fn input_change(&self, e: El, f: TxFn) -> El;
    fn submit(&self, e: El, f: TxFn) -> El;
    fn focus_lost(&self, e: El, f: TxFn) -> El;
    fn focus_change(&self, e: El, f: FocusFn) -> El;
    fn input_key(&self, e: El, f: KeyFn) -> El;
    fn step(&self, e: El, f: StepFn) -> El;
    fn set_value(&self, e: El, f: SetFn) -> El;
    fn press(&self, e: El, f: TxFn) -> El;
    fn drag(&self, e: El, f: DragFn) -> El;
    fn pointer_move(&self, e: El, f: PointerMoveFn) -> El;
}

pub(super) fn typed<S: 'static>() -> Rc<dyn Bind> {
    Rc::new(Typed::<S>::new())
}

impl<S: 'static> Bind for Typed<S> {
    fn edit(&self, e: El, lens: LensFn) -> El { e.on_edit(move |s: &mut S| &mut lens(s).edit) }
    fn input_change(&self, e: El, f: TxFn) -> El { self.bind_input_change(e, f) }
    fn submit(&self, e: El, f: TxFn) -> El { self.bind_submit(e, f) }
    fn focus_lost(&self, e: El, f: TxFn) -> El { self.bind_focus_lost(e, f) }
    fn focus_change(&self, e: El, f: FocusFn) -> El { self.bind_focus_change(e, f) }
    fn input_key(&self, e: El, f: KeyFn) -> El { self.bind_input_key(e, f) }
    fn step(&self, e: El, f: StepFn) -> El { self.bind_step(e, f) }
    fn set_value(&self, e: El, f: SetFn) -> El { self.bind_set_value(e, f) }
    fn press(&self, e: El, f: TxFn) -> El { self.bind_press(e, f) }
    fn drag(&self, e: El, f: DragFn) -> El { self.bind_drag(e, f) }
    fn pointer_move(&self, e: El, f: PointerMoveFn) -> El {
        e.on_pointer_move_local(move |s: &mut S, p: PointerEvent, tx: &mut Tx| f(s, p, tx))
    }
}
