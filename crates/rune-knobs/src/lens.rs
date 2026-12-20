//! Type-erased [`Knobs`] state projection so panel views compile once regardless of app state `S`.

use std::rc::Rc;

use rune::{
    BoolHandler, Drag, DragHandler, EditLens, KeyEvent, KeyHandler, PointerEvent, PointerHandler,
    StateAccess, TextEdit, Tx, TxHandler,
};

use crate::Knobs;

trait KnobsLensOps: 'static {
    fn assert_state(&self, state: StateAccess<'_>);
    fn get_mut<'a>(&self, state: StateAccess<'a>) -> &'a mut Knobs;
}

const _: Option<&dyn KnobsLensOps> = None;

struct TypedKnobsLens<S: 'static>(fn(&mut S) -> &mut Knobs);

impl<S: 'static> KnobsLensOps for TypedKnobsLens<S> {
    fn assert_state(&self, state: StateAccess<'_>) {
        state.downcast::<S>();
    }

    fn get_mut<'a>(&self, state: StateAccess<'a>) -> &'a mut Knobs {
        (self.0)(state.downcast::<S>())
    }
}

/// Single-`Rc` type-erased lens from an app's [`StateAccess`] to `&mut Knobs`.
///
/// Allocated once per open panel build and cloned cheaply (refcount bump only) into handlers.
#[derive(Clone)]
pub(crate) struct KnobsLens(Rc<dyn KnobsLensOps>);

impl KnobsLens {
    #[inline]
    pub(crate) fn new<S: 'static>(lens: fn(&mut S) -> &mut Knobs) -> Self {
        let ops: Rc<dyn KnobsLensOps> = Rc::new(TypedKnobsLens(lens));
        Self(ops)
    }

    #[inline]
    pub(crate) fn assert_state(&self, state: StateAccess<'_>) {
        self.0.assert_state(state);
    }

    #[inline]
    pub(crate) fn get_mut<'a>(&self, state: StateAccess<'a>) -> &'a mut Knobs {
        self.0.get_mut(state)
    }

    #[inline]
    pub(crate) fn press(&self, f: impl Fn(&mut Knobs, &mut Tx) + 'static) -> TxHandler {
        let lens = self.clone();
        TxHandler::from_erased(move |state: StateAccess<'_>, tx: &mut Tx| {
            f(lens.get_mut(state), tx);
        })
    }

    #[inline]
    pub(crate) fn hover(&self, f: impl Fn(&mut Knobs, bool, &mut Tx) + 'static) -> BoolHandler {
        let lens = self.clone();
        BoolHandler::from_erased(move |state: StateAccess<'_>, inside: bool, tx: &mut Tx| {
            f(lens.get_mut(state), inside, tx);
        })
    }

    #[inline]
    pub(crate) fn key(
        &self,
        f: impl Fn(&mut Knobs, &KeyEvent, &mut Tx) -> bool + 'static,
    ) -> KeyHandler {
        let lens = self.clone();
        KeyHandler::from_erased(move |state: StateAccess<'_>, ev: &KeyEvent, tx: &mut Tx| {
            f(lens.get_mut(state), ev, tx)
        })
    }

    #[inline]
    pub(crate) fn drag(&self, f: impl Fn(&mut Knobs, &mut Drag, &mut Tx) + 'static) -> DragHandler {
        let lens = self.clone();
        DragHandler::from_erased(move |state: StateAccess<'_>, drag: &mut Drag, tx: &mut Tx| {
            f(lens.get_mut(state), drag, tx);
        })
    }

    #[inline]
    pub(crate) fn pointer(
        &self,
        f: impl Fn(&mut Knobs, PointerEvent, &mut Tx) + 'static,
    ) -> PointerHandler {
        let lens = self.clone();
        PointerHandler::from_erased(move |state: StateAccess<'_>, ev: PointerEvent, tx: &mut Tx| {
            f(lens.get_mut(state), ev, tx);
        })
    }

    #[inline(never)]
    pub(crate) fn edit(&self, f: fn(&mut Knobs) -> &mut TextEdit) -> EditLens {
        let lens = self.clone();
        EditLens::from_erased(pin_edit(move |state| f(lens.get_mut(state))))
    }
}

fn pin_edit<F: for<'a> Fn(StateAccess<'a>) -> &'a mut TextEdit + 'static>(f: F) -> F {
    f
}
