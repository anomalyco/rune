//! Type-erased handler binding for [`super::CodeEditor`].

use std::rc::Rc;

use rune::{ClipboardContent, El, FieldMenuContext, InputPress, PointerPress, PopupMenu, TextEdit, Tx};

pub(super) use crate::controls::erased::{Erased, FocusFn, KeyFn, SetFn, TxFn};
use crate::controls::erased::{self, Typed, downcast_state};

pub(super) type LensFn = erased::LensFn<TextEdit>;
pub(super) type InputPressFn = Rc<dyn Fn(&mut Erased, &InputPress, &mut Tx) -> bool>;
pub(super) type PasteFn = Rc<dyn Fn(&mut Erased, &ClipboardContent, &mut Tx) -> bool>;
pub(super) type CopyFn = Rc<dyn Fn(&mut Erased, bool, &mut Tx) -> Option<ClipboardContent>>;
pub(super) type SecondaryFn = SetFn<PointerPress>;
pub(super) type FieldMenuBuildFn = Rc<dyn Fn(&mut Erased, &FieldMenuContext, PopupMenu) -> PopupMenu>;
pub(super) type FieldMenuPickFn = Rc<dyn Fn(&mut Erased, &str, &FieldMenuContext, &mut Tx)>;

const MIXED: &str = "CodeEditor: on_edit and callbacks must take the same state type";

pub(super) fn state<S: 'static>(s: &mut Erased) -> &mut S {
    downcast_state::<S>(s, MIXED)
}

pub(super) fn erase_lens<S: 'static>(f: impl for<'a> Fn(&'a mut S) -> &'a mut TextEdit + 'static) -> LensFn {
    erased::erase_lens(MIXED, f)
}

pub(super) trait Bind {
    fn edit(&self, e: El, lens: LensFn) -> El;
    fn submit(&self, e: El, f: TxFn) -> El;
    fn input_key(&self, e: El, f: KeyFn) -> El;
    fn input_change(&self, e: El, f: TxFn) -> El;
    fn input_selection(&self, e: El, f: TxFn) -> El;
    fn input_press(&self, e: El, f: InputPressFn) -> El;
    fn input_paste(&self, e: El, f: PasteFn) -> El;
    fn input_copy(&self, e: El, f: CopyFn) -> El;
    fn secondary_press(&self, e: El, f: SecondaryFn) -> El;
    fn field_menu(&self, e: El, build: FieldMenuBuildFn, pick: FieldMenuPickFn) -> El;
    fn focus_lost(&self, e: El, f: TxFn) -> El;
    fn focus_change(&self, e: El, f: FocusFn) -> El;
}

pub(super) fn typed<S: 'static>() -> Rc<dyn Bind> {
    Rc::new(Typed::<S>::new())
}

impl<S: 'static> Bind for Typed<S> {
    fn edit(&self, e: El, lens: LensFn) -> El { e.on_edit(move |s: &mut S| lens(s)) }
    fn submit(&self, e: El, f: TxFn) -> El { self.bind_submit(e, f) }
    fn input_key(&self, e: El, f: KeyFn) -> El { self.bind_input_key(e, f) }
    fn input_change(&self, e: El, f: TxFn) -> El { self.bind_input_change(e, f) }
    fn input_selection(&self, e: El, f: TxFn) -> El {
        e.on_input_selection(move |s: &mut S, tx: &mut Tx| f(s, tx))
    }
    fn input_press(&self, e: El, f: InputPressFn) -> El {
        e.on_input_press(move |s: &mut S, press: &InputPress, tx: &mut Tx| f(s, press, tx))
    }
    fn input_paste(&self, e: El, f: PasteFn) -> El {
        e.on_input_paste(move |s: &mut S, content: &ClipboardContent, tx: &mut Tx| f(s, content, tx))
    }
    fn input_copy(&self, e: El, f: CopyFn) -> El {
        e.on_input_copy(move |s: &mut S, cut: bool, tx: &mut Tx| f(s, cut, tx))
    }
    fn secondary_press(&self, e: El, f: SecondaryFn) -> El {
        e.on_secondary_press(move |s: &mut S, press: PointerPress, tx: &mut Tx| f(s, press, tx))
    }
    fn field_menu(&self, e: El, build: FieldMenuBuildFn, pick: FieldMenuPickFn) -> El {
        e.field_menu(
            move |s: &mut S, ctx: &FieldMenuContext, menu: PopupMenu| build(s, ctx, menu),
            move |s: &mut S, id: &str, ctx: &FieldMenuContext, tx: &mut Tx| pick(s, id, ctx, tx),
        )
    }
    fn focus_lost(&self, e: El, f: TxFn) -> El { self.bind_focus_lost(e, f) }
    fn focus_change(&self, e: El, f: FocusFn) -> El { self.bind_focus_change(e, f) }
}
