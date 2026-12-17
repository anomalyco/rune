//! Motion completion delivery: drains [`rune_motion::MotionEvent::Completed`] emitted by
//! `AnimationStore` into [`El::on_anim_complete`](crate::El::on_anim_complete), one-shot
//! [`Tx::on_anim_complete`](crate::Tx::on_anim_complete) callbacks, and
//! [`Runtime::motion_events`](crate::Runtime::motion_events) /
//! [`Runtime::take_motion_events`](crate::Runtime::take_motion_events).

use std::cell::Cell;
use std::fmt;
use std::rc::Rc;
use crate::Tx;
use crate::states::StateAccess;

/// Maximum pending one-shot `Tx::on_anim_complete` callbacks retained before oldest entries are
/// evicted so registrations for tokens that never animate cannot grow unboundedly.
#[doc(hidden)] pub const MAX_PENDING_COMPLETIONS: usize = 256;

/// Maximum buffered `MotionEvent::Completed` events retained between `Runtime::take_motion_events`
/// calls so apps that rely solely on callbacks never accumulate unbounded event history.
#[doc(hidden)] pub const MAX_BUFFERED_MOTION_EVENTS: usize = 1024;

/// Type-erased one-shot callback registered via [`Tx::on_anim_complete`].
#[doc(hidden)] pub type AnimCompleteOnceFn =
    Box<dyn FnOnce(crate::states::States<'_>, bool, &mut Tx)>;

/// A queued [`Tx::on_anim_complete`] registration. `Tx` is `Clone`; clones share the callback
/// slot and the runtime takes it once when latching.
#[derive(Clone)]
#[doc(hidden)] pub struct AnimCompleteRequest {
    token: u64,
    callback: Rc<Cell<Option<AnimCompleteOnceFn>>>,
}

impl AnimCompleteRequest {
    #[doc(hidden)] pub fn new(token: u64, callback: AnimCompleteOnceFn) -> Self {
        Self { token, callback: Rc::new(Cell::new(Some(callback))) }
    }

    #[doc(hidden)] pub fn take(&self) -> Option<(u64, AnimCompleteOnceFn)> {
        self.callback.take().map(|f| (self.token, f))
    }
}

impl fmt::Debug for AnimCompleteRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AnimCompleteRequest")
            .field("token", &self.token)
            .finish_non_exhaustive()
    }
}

impl Tx {
    /// Runs `on_complete` once on the UI thread when an animation started with
    /// [`AnimExt::completion`](crate::AnimExt::completion)`(token)` settles (`finished == true`)
    /// or is interrupted, retargeted, cancelled, or unmounted mid-flight (`finished == false`).
    ///
    /// Passing `token == 0` is a no-op (matching [`Anim::token`](crate::Anim::token), where `0`
    /// disables completion events with zero overhead). Multiple registrations for the same
    /// non-zero `token` resolve in FIFO order, so retargeting an in-flight animation with the
    /// same token delivers `finished == false` to the earlier callback and `finished == true` to
    /// the replacement.
    ///
    /// ```
    /// # use rune::{AnimExt, Spring, Tx};
    /// # struct App { settled: Option<bool> }
    /// # fn _trigger(tx: &mut Tx) {
    /// let _anim = Spring::SMOOTH.completion(1);
    /// tx.on_anim_complete(1, |s: &mut App, finished, _| {
    ///     s.settled = Some(finished);
    /// });
    /// # }
    /// ```
    pub fn on_anim_complete<S: 'static>(
        &mut self,
        token: u64,
        on_complete: impl FnOnce(&mut S, bool, &mut Tx) + 'static,
    ) {
        if token == 0 {
            return;
        }
        let f: AnimCompleteOnceFn = Box::new(move |states, finished, tx| {
            if let Some(s) = states.cast::<S>() {
                on_complete(s, finished, tx);
            }
        });
        self.cold_mut().anim_completions.push(AnimCompleteRequest::new(token, f));
    }

    /// [`Self::on_anim_complete`] delivering the active state via
    /// [`StateAccess`](crate::StateAccess) so non-generic components can observe animation
    /// completions without naming `S`.
    pub fn on_anim_complete_erased(
        &mut self,
        token: u64,
        on_complete: impl FnOnce(crate::states::StateAccess<'_>, bool, &mut Tx) + 'static,
    ) {
        if token == 0 {
            return;
        }
        let f: AnimCompleteOnceFn = Box::new(move |states, finished, tx| {
            on_complete(crate::states::StateAccess::new(states), finished, tx);
        });
        self.cold_mut().anim_completions.push(AnimCompleteRequest::new(token, f));
    }
}
