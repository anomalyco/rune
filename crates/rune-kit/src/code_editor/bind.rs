//! Type-erased handler binding for [`super::CodeEditor`], so the builder and layout compile once
//! instead of monomorphizing per application state type.

use std::any::Any;
use std::marker::PhantomData;
use std::rc::Rc;

use rune::{ClipboardContent, El, FieldMenuContext, KeyEvent, PointerPress, PopupMenu, TextEdit, Tx};

pub(super) type Erased = dyn Any;

pub(super) type LensFn = Rc<dyn for<'a> Fn(&'a mut Erased) -> &'a mut TextEdit>;
pub(super) type TxFn = Rc<dyn Fn(&mut Erased, &mut Tx)>;
pub(super) type FocusFn = Rc<dyn Fn(&mut Erased, bool, &mut Tx)>;
pub(super) type KeyFn = Rc<dyn Fn(&mut Erased, &KeyEvent, &mut Tx) -> bool>;
pub(super) type PasteFn = Rc<dyn Fn(&mut Erased, &ClipboardContent, &mut Tx) -> bool>;
pub(super) type CopyFn = Rc<dyn Fn(&mut Erased, bool, &mut Tx) -> Option<ClipboardContent>>;
pub(super) type SecondaryFn = Rc<dyn Fn(&mut Erased, PointerPress, &mut Tx)>;
pub(super) type FieldMenuBuildFn = Rc<dyn Fn(&mut Erased, &FieldMenuContext, PopupMenu) -> PopupMenu>;
pub(super) type FieldMenuPickFn = Rc<dyn Fn(&mut Erased, &str, &FieldMenuContext, &mut Tx)>;

const MIXED: &str = "CodeEditor: on_edit and callbacks must take the same state type";

#[allow(clippy::expect_used)]
pub(super) fn state<S: 'static>(s: &mut Erased) -> &mut S {
    s.downcast_mut::<S>().expect(MIXED)
}

fn lens_fn<F: for<'a> Fn(&'a mut Erased) -> &'a mut TextEdit + 'static>(f: F) -> F {
    f
}

pub(super) fn erase_lens<S: 'static>(f: impl for<'a> Fn(&'a mut S) -> &'a mut TextEdit + 'static) -> LensFn {
    Rc::new(lens_fn(move |s| f(state::<S>(s))))
}

pub(super) trait Bind {
    fn edit(&self, e: El, lens: LensFn) -> El;
    fn submit(&self, e: El, f: TxFn) -> El;
    fn input_key(&self, e: El, f: KeyFn) -> El;
    fn input_change(&self, e: El, f: TxFn) -> El;
    fn input_selection(&self, e: El, f: TxFn) -> El;
    fn input_paste(&self, e: El, f: PasteFn) -> El;
    fn input_copy(&self, e: El, f: CopyFn) -> El;
    fn secondary_press(&self, e: El, f: SecondaryFn) -> El;
    fn field_menu(&self, e: El, build: FieldMenuBuildFn, pick: FieldMenuPickFn) -> El;
    fn focus_lost(&self, e: El, f: TxFn) -> El;
    fn focus_change(&self, e: El, f: FocusFn) -> El;
}

struct Typed<S>(PhantomData<fn(&mut S)>);

pub(super) fn typed<S: 'static>() -> Rc<dyn Bind> {
    Rc::new(Typed::<S>(PhantomData))
}

impl<S: 'static> Bind for Typed<S> {
    fn edit(&self, e: El, lens: LensFn) -> El {
        e.on_edit(move |s: &mut S| lens(s))
    }
    fn submit(&self, e: El, f: TxFn) -> El {
        e.on_submit(move |s: &mut S, tx: &mut Tx| f(s, tx))
    }
    fn input_key(&self, e: El, f: KeyFn) -> El {
        e.on_input_key(move |s: &mut S, ev: &KeyEvent, tx: &mut Tx| f(s, ev, tx))
    }
    fn input_change(&self, e: El, f: TxFn) -> El {
        e.on_input_change(move |s: &mut S, tx: &mut Tx| f(s, tx))
    }
    fn input_selection(&self, e: El, f: TxFn) -> El {
        e.on_input_selection(move |s: &mut S, tx: &mut Tx| f(s, tx))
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
    fn focus_lost(&self, e: El, f: TxFn) -> El {
        e.on_focus_lost(move |s: &mut S, tx: &mut Tx| f(s, tx))
    }
    fn focus_change(&self, e: El, f: FocusFn) -> El {
        e.on_focus_change(move |s: &mut S, focused: bool, tx: &mut Tx| f(s, focused, tx))
    }
}
