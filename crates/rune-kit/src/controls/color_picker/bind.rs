//! Type-erased handler binding for [`super::ColorPicker`].

use std::rc::Rc;

use rune::{StateAccess, TextEdit, Tx};

use super::{ColorInputState, Hsv};
use crate::controls::erased::{self, Typed, downcast_state};
pub(super) use crate::controls::erased::{Erased, SetFn, TxFn};
use crate::{Button, NumberField, TextInput};

pub(super) type ChangeFn = SetFn<Hsv>;
pub(super) type LensFn = erased::LensFn<TextEdit>;
pub(super) type InputsLensFn = erased::LensFn<ColorInputState>;
pub(super) type OptNumFn = SetFn<Option<f64>>;

const MIXED: &str =
    "ColorPicker: on_change, on_commit, on_cancel, hex_field, and inputs must take the same state type";

pub(super) fn state<S: 'static>(s: &mut Erased) -> &mut S {
    downcast_state::<S>(s, MIXED)
}

pub(super) fn erase_lens<S: 'static>(
    f: impl for<'a> Fn(&'a mut S) -> &'a mut TextEdit + 'static,
) -> LensFn {
    erased::erase_lens(MIXED, f)
}

pub(super) fn erase_inputs_lens<S: 'static>(
    f: impl for<'a> Fn(&'a mut S) -> &'a mut ColorInputState + 'static,
) -> InputsLensFn {
    erased::erase_lens(MIXED, f)
}

pub(super) trait Bind {
    fn with_state(&self, access: StateAccess<'_>, f: &mut dyn FnMut(&mut Erased));
    fn button_press(&self, b: Button, f: TxFn) -> Button;
    fn hex(&self, t: TextInput, change: TxFn, submit: TxFn, blur: TxFn) -> TextInput;
    fn hex_input(
        &self,
        t: TextInput,
        lens: InputsLensFn,
        change: TxFn,
        submit: TxFn,
        blur: TxFn,
    ) -> TextInput;
    fn number_field(
        &self,
        field: NumberField,
        lens: InputsLensFn,
        channel: usize,
        change: OptNumFn,
        commit: OptNumFn,
    ) -> NumberField;
}

pub(super) fn typed<S: 'static>() -> Rc<dyn Bind> {
    Rc::new(Typed::<S>::new())
}

impl<S: 'static> Bind for Typed<S> {
    fn with_state(&self, access: StateAccess<'_>, f: &mut dyn FnMut(&mut Erased)) {
        f(access.downcast::<S>());
    }
    fn button_press(&self, b: Button, f: TxFn) -> Button {
        b.on_press_tx(move |s: &mut S, tx: &mut Tx| f(s, tx))
    }
    fn hex(&self, t: TextInput, change: TxFn, submit: TxFn, blur: TxFn) -> TextInput {
        t.on_change(move |s: &mut S, tx: &mut Tx| change(s, tx))
            .on_submit(move |s: &mut S, tx: &mut Tx| submit(s, tx))
            .on_blur(move |s: &mut S, tx: &mut Tx| blur(s, tx))
    }
    fn hex_input(
        &self,
        t: TextInput,
        lens: InputsLensFn,
        change: TxFn,
        submit: TxFn,
        blur: TxFn,
    ) -> TextInput {
        t.on_edit(move |s: &mut S| &mut lens(s).hex)
            .on_change(move |s: &mut S, tx: &mut Tx| change(s, tx))
            .on_submit(move |s: &mut S, tx: &mut Tx| submit(s, tx))
            .on_blur(move |s: &mut S, tx: &mut Tx| blur(s, tx))
    }
    fn number_field(
        &self,
        field: NumberField,
        lens: InputsLensFn,
        channel: usize,
        change: OptNumFn,
        commit: OptNumFn,
    ) -> NumberField {
        let edit_lens = Rc::clone(&lens);
        field
            .on_edit(move |s: &mut S| &mut edit_lens(s).rgb[channel])
            .on_change_tx(move |s: &mut S, v: Option<f64>, tx: &mut Tx| change(s, v, tx))
            .on_commit_tx(move |s: &mut S, v: Option<f64>, tx: &mut Tx| commit(s, v, tx))
    }
}