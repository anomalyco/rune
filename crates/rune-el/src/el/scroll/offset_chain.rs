//! Composable chaining for stateful scroll-offset handlers (`El::chain_scroll_offset_state`,
//! `El::chain_scroll_offset_handler`).

use std::rc::Rc;

use crate::states::{StateAccess, downcast};
use crate::{El, ScrollPos, Tx};

impl El {
    #[inline(never)]
    fn chain_scroll_offset_tx_inner(mut self, next: crate::el::ScrollOffsetTxFn) -> Self {
        let h = &mut *self.handlers;
        h.on_scroll_offset_tx = Some(match h.on_scroll_offset_tx.take() {
            Some(prev) => Rc::new(move |mut s, pos, tx| {
                let before = tx.live_only;
                prev(s.reborrow(), pos, tx);
                let prev_live = tx.live_only;
                tx.live_only = before;
                next(s, pos, tx);
                let next_live = tx.live_only;
                // Skip the view commit only when every chained observer opted into `live_only`.
                tx.live_only = prev_live && next_live;
            }),
            None => next,
        });
        self
    }

    /// Like [`El::on_scroll_offset_state`], but preserves any previously installed stateful
    /// scroll-offset handler on this viewport instead of overwriting it.
    ///
    /// Runs the earlier handler first and `f` second. A view commit is skipped via
    /// [`Tx::live_only`] only when every chained handler calls it.
    pub fn chain_scroll_offset_state<S: 'static>(
        self,
        f: impl Fn(&mut S, ScrollPos, &mut Tx) + 'static,
    ) -> Self {
        self.chain_scroll_offset_tx_inner(Rc::new(move |s, pos, tx| {
            f(downcast::<S>(s), pos, tx);
        }))
    }

    /// Like [`El::on_scroll_offset_handler`], but preserves any previously installed stateful
    /// scroll-offset handler on this viewport instead of overwriting it.
    ///
    /// Runs the earlier handler first and `f` second. A view commit is skipped via
    /// [`Tx::live_only`] only when every chained handler calls it.
    pub fn chain_scroll_offset_handler(
        self,
        f: impl Fn(StateAccess<'_>, ScrollPos, &mut Tx) + 'static,
    ) -> Self {
        self.chain_scroll_offset_tx_inner(Rc::new(move |s, pos, tx| {
            f(StateAccess::new(s), pos, tx);
        }))
    }
}
