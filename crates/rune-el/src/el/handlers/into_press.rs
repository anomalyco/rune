//! Sealed zero-extra-allocation conversion into `El` press-handler slots.

use std::rc::Rc;

use crate::el::{PressFn, Tx};
use crate::states::{States, downcast};

use super::TxHandler;

mod sealed {
    use std::marker::PhantomData;

    use crate::el::PressFn;

    pub struct Erased;
    pub struct StateOnly<S>(PhantomData<fn(&mut S)>);
    pub struct StateTx<S>(PhantomData<fn(&mut S)>);
    pub struct PressSlot<'a>(#[doc(hidden)] pub &'a mut Option<PressFn>);

    pub trait Sealed<M> {
        fn chain_into(self, slot: PressSlot<'_>) -> bool;
    }
}

fn chain_press_closure(
    slot: &mut Option<PressFn>,
    next: impl Fn(States<'_>, &mut Tx) + 'static,
) -> bool {
    rune_core::render_used::mark_layer_isolation();
    match slot.take() {
        Some(prev) => {
            *slot = Some(Rc::new(move |mut s, tx| {
                prev(s.reborrow(), tx);
                let flags = super::take_chain_flags(tx);
                next(s, tx);
                super::merge_chain_flags(tx, flags);
            }));
            false
        }
        None => {
            *slot = Some(Rc::new(next));
            true
        }
    }
}

#[inline]
#[doc(hidden)] pub fn chain_press_into<M>(
    slot: &mut Option<PressFn>,
    handler: impl IntoPressHandler<M>,
) -> bool {
    handler.chain_into(sealed::PressSlot(slot))
}

/// Sealed conversion into an [`El`](crate::El) press-handler slot.
///
/// Passing an existing [`TxHandler`] moves its inner `Rc` straight into the element slot with zero
/// extra heap allocation or wrapper closure (preserving [`TxHandler::ptr_eq`] / `Rc::ptr_eq`
/// identity). Passing a typed closure or function (`Fn(&mut S)` or `Fn(&mut S, &mut Tx)`) boxes it
/// once with a required downcast to `&mut S`, including when chaining onto an occupied slot via
/// [`El::chain_on_press`](crate::El::chain_on_press).
///
/// For two-argument closure literals, annotate both parameters
/// (`|s: &mut App, tx: &mut Tx| ...`) so Rust infers higher-ranked lifetimes, or wrap with
/// [`TxHandler::new`] (`TxHandler::new(|s: &mut App, tx| ...)`) as an inference escape hatch. For
/// state-independent callbacks pass [`TxHandler::any`] (do not pass `|tx: &mut Tx|` directly,
/// which binds `S = Tx` and panics on downcast); for a checked cast that skips on a missing state
/// slot pass [`TxHandler::try_new`]; for direct [`StateAccess`](crate::StateAccess) access pass
/// [`TxHandler::from_erased`].
#[diagnostic::on_unimplemented(
    message = "`{Self}` cannot be used as an `El` press handler",
    label = "expected `Fn(&mut S)`, `Fn(&mut S, &mut Tx)`, or `TxHandler`",
    note = "for two-argument closures, annotate both parameters (`|s: &mut S, tx: &mut Tx| ...`) or wrap with `TxHandler::new(|s: &mut S, tx| ...)`"
)]
pub trait IntoPressHandler<M>: sealed::Sealed<M> {
    /// Converts this handler into a [`TxHandler`] without re-boxing an existing one.
    fn into_tx_handler(self) -> TxHandler;
}

impl sealed::Sealed<sealed::Erased> for TxHandler {
    #[inline]
    fn chain_into(self, slot: sealed::PressSlot<'_>) -> bool {
        super::setters::chain_press_fn(slot.0, self.0)
    }
}
impl IntoPressHandler<sealed::Erased> for TxHandler {
    #[inline]
    fn into_tx_handler(self) -> TxHandler {
        self
    }
}

impl<S: 'static, F: Fn(&mut S) + 'static> sealed::Sealed<sealed::StateOnly<S>> for F {
    #[inline]
    fn chain_into(self, slot: sealed::PressSlot<'_>) -> bool {
        chain_press_closure(slot.0, move |s, _tx| self(downcast::<S>(s)))
    }
}
impl<S: 'static, F: Fn(&mut S) + 'static> IntoPressHandler<sealed::StateOnly<S>> for F {
    #[inline]
    fn into_tx_handler(self) -> TxHandler {
        rune_core::render_used::mark_layer_isolation();
        TxHandler(super::zst_cache::cached_press::<super::zst_cache::PressStateOnly, S, F>(
            self,
            |f| -> PressFn { Rc::new(move |s, _tx| f(downcast::<S>(s))) },
        ))
    }
}

impl<S: 'static, F: Fn(&mut S, &mut Tx) + 'static> sealed::Sealed<sealed::StateTx<S>> for F {
    #[inline]
    fn chain_into(self, slot: sealed::PressSlot<'_>) -> bool {
        chain_press_closure(slot.0, move |s, tx| self(downcast::<S>(s), tx))
    }
}
impl<S: 'static, F: Fn(&mut S, &mut Tx) + 'static> IntoPressHandler<sealed::StateTx<S>> for F {
    #[inline]
    fn into_tx_handler(self) -> TxHandler {
        TxHandler::new(self)
    }
}
