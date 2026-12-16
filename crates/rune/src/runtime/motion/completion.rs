//! Motion completion delivery: drains [`rune_motion::MotionEvent::Completed`] emitted by
//! `AnimationStore` into [`El::on_anim_complete`](crate::El::on_anim_complete), one-shot
//! [`Tx::on_anim_complete`](crate::Tx::on_anim_complete) callbacks, and
//! [`Runtime::motion_events`](crate::Runtime::motion_events) /
//! [`Runtime::take_motion_events`](crate::Runtime::take_motion_events).

use std::cell::Cell;
use std::collections::VecDeque;
use std::fmt;

use rune_motion::MotionEvent;

use super::*;

/// Maximum pending one-shot `Tx::on_anim_complete` callbacks retained before oldest entries are
/// evicted so registrations for tokens that never animate cannot grow unboundedly.
const MAX_PENDING_COMPLETIONS: usize = 256;

/// Maximum buffered `MotionEvent::Completed` events retained between `Runtime::take_motion_events`
/// calls so apps that rely solely on callbacks never accumulate unbounded event history.
const MAX_BUFFERED_MOTION_EVENTS: usize = 1024;

/// Type-erased one-shot callback registered via [`Tx::on_anim_complete`].
pub(crate) type AnimCompleteOnceFn =
    Box<dyn FnOnce(crate::states::States<'_>, bool, &mut Tx)>;

/// A queued [`Tx::on_anim_complete`] registration. `Tx` is `Clone`; clones share the callback
/// slot and the runtime takes it once when latching.
#[derive(Clone)]
pub(crate) struct AnimCompleteRequest {
    token: u64,
    callback: Rc<Cell<Option<AnimCompleteOnceFn>>>,
}

impl AnimCompleteRequest {
    pub(crate) fn new(token: u64, callback: AnimCompleteOnceFn) -> Self {
        Self { token, callback: Rc::new(Cell::new(Some(callback))) }
    }

    pub(crate) fn take(&self) -> Option<(u64, AnimCompleteOnceFn)> {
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

/// Per-runtime motion completion state owned by [`tracks::MotionState`].
#[derive(Default)]
pub(in crate::runtime) struct CompletionState {
    callbacks: VecDeque<(u64, AnimCompleteOnceFn)>,
    // Kept as a contiguous `Vec` because `Runtime::motion_events(&self)` returns `&[MotionEvent]`;
    // `events_head` advances in O(1) on overflow and compacts amortized once `MAX_BUFFERED_MOTION_EVENTS`
    // evicted entries accumulate.
    events: Vec<MotionEvent>,
    events_head: usize,
}

impl CompletionState {
    pub(in crate::runtime) fn register(&mut self, request: AnimCompleteRequest) {
        let Some((token, f)) = request.take() else { return };
        if token == 0 {
            return;
        }
        if self.callbacks.len() >= MAX_PENDING_COMPLETIONS {
            drop(self.callbacks.pop_front());
        }
        self.callbacks.push_back((token, f));
    }

    #[inline]
    pub(in crate::runtime) fn has_callback(&self, token: u64) -> bool {
        token != 0 && self.callbacks.iter().any(|(t, _)| *t == token)
    }

    pub(in crate::runtime) fn take_callback(&mut self, token: u64) -> Option<AnimCompleteOnceFn> {
        if token == 0 {
            return None;
        }
        let pos = self.callbacks.iter().position(|(t, _)| *t == token)?;
        self.callbacks.remove(pos).map(|(_, f)| f)
    }

    pub(in crate::runtime) fn record_event(&mut self, event: MotionEvent) {
        if self.events.len() - self.events_head >= MAX_BUFFERED_MOTION_EVENTS {
            self.events_head += 1;
            if self.events_head >= MAX_BUFFERED_MOTION_EVENTS {
                self.events.drain(..self.events_head);
                self.events_head = 0;
            }
        }
        self.events.push(event);
    }

    #[inline]
    pub(in crate::runtime) fn events(&self) -> &[MotionEvent] {
        &self.events[self.events_head..]
    }

    #[inline]
    pub(in crate::runtime) fn take_events(&mut self) -> Vec<MotionEvent> {
        if self.events_head > 0 {
            self.events.drain(..self.events_head);
            self.events_head = 0;
        }
        std::mem::take(&mut self.events)
    }

    pub(in crate::runtime) fn rest(&mut self) {
        let cb_cap = (self.callbacks.len().saturating_mul(2)).max(8);
        if self.callbacks.capacity() > cb_cap {
            self.callbacks.shrink_to(cb_cap);
        }
        if self.events_head > 0 {
            self.events.drain(..self.events_head);
            self.events_head = 0;
        }
        crate::runtime::rest::shrink_vec(&mut self.events, 16);
    }

    #[cfg(test)]
    #[inline]
    pub(in crate::runtime) fn pending_callback_count(&self) -> usize {
        self.callbacks.len()
    }
}

impl RuntimeCore {
    /// Completed motion events (`MotionEvent::Completed`) drained since the last
    /// [`Self::take_motion_events`] call.
    #[inline]
    pub fn motion_events(&self) -> &[MotionEvent] {
        self.motion.completions.events()
    }

    /// Takes and clears the completed motion events (`MotionEvent::Completed`) drained since the
    /// last call.
    #[inline]
    pub fn take_motion_events(&mut self) -> Vec<MotionEvent> {
        self.motion.completions.take_events()
    }

    /// Sets `prop` to `to`, or when Reduce Motion snaps a track carrying a non-zero completion
    /// token whose target changed, runs an instant zero-delay animation so
    /// `MotionEvent::Completed { token, finished: true }` still fires on this frame.
    pub(in crate::runtime) fn set_or_complete_reduced<T: rune_motion::Animatable + PartialEq>(
        &mut self,
        id: NodeId,
        prop: Prop<T>,
        to: T,
        identity: T,
        motion: Option<Anim>,
    ) {
        if let Some(anim) = motion
            && anim.token != 0
            && self.scene.store().target(id, prop).unwrap_or(identity) != to
        {
            if !self.scene.store().has(id, prop) {
                self.scene.set(id, prop, identity);
            }
            self.scene.animate(
                id,
                prop,
                to,
                Anim { curve: rune_motion::Curve::Instant, delay: 0.0, ..anim },
            );
        } else {
            self.scene.set(id, prop, to);
        }
    }

    /// Sets `prop` to `to` when `quiet`, snaps (emitting completion for non-zero tokens) under
    /// Reduce Motion, or animates it from `identity` when its target changed.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::runtime) fn snap_or_animate<T: rune_motion::Animatable + PartialEq>(
        &mut self,
        id: NodeId,
        prop: Prop<T>,
        to: T,
        quiet: bool,
        identity: T,
        motion: Option<Anim>,
        spring: Spring,
    ) {
        if quiet {
            self.scene.set(id, prop, to);
        } else if self.reduced_motion {
            self.set_or_complete_reduced(id, prop, to, identity, motion);
        } else if self.scene.store().target(id, prop) != Some(to) {
            if !self.scene.store().has(id, prop) {
                self.scene.set(id, prop, identity);
            }
            self.scene.animate(id, prop, to, motion.unwrap_or_else(|| spring.into()));
        }
    }

    /// Drains `MotionEvent::Completed` events from `self.scene.store().events()`, records them
    /// for [`Self::take_motion_events`], and queues `Action::AnimComplete` for any matching
    /// `Tx::on_anim_complete` or live `El::on_anim_complete` handler. Returns `true` when at
    /// least one callback action was queued for the next frame.
    #[inline]
    pub(in crate::runtime) fn drain_motion_completions(&mut self) -> bool {
        if self.scene.store().events().is_empty() {
            return false;
        }
        self.drain_motion_completions_cold()
    }

    #[cold]
    #[inline(never)]
    fn drain_motion_completions_cold(&mut self) -> bool {
        let Self { scene, motion, tree, frame, .. } = self;
        let store_events = scene.store().events();
        let mut queued = false;
        for &ev in store_events {
            let MotionEvent::Completed { token, node, finished, .. } = ev else { continue };
            if token == 0 {
                continue;
            }
            motion.completions.record_event(ev);
            let has_tx = motion.completions.has_callback(token);
            let el_path = tree.node_index.get(&node).and_then(|&i| {
                let n = &tree.nodes[i];
                n.handlers
                    .get()
                    .and_then(|h| h.on_anim_complete.as_ref())
                    .map(|_| n.path.to_string())
            });
            if has_tx || el_path.is_some() {
                frame.queue.push(Action::AnimComplete { path: el_path, token, finished });
                queued = true;
            }
        }
        queued
    }

    /// Runs a queued `Action::AnimComplete`, invoking any registered `Tx::on_anim_complete`
    /// callback for `token` and/or the live element's `El::on_anim_complete` handler.
    pub(in crate::runtime) fn run_anim_complete(
        &mut self,
        app: &mut dyn AppDriver,
        path: Option<String>,
        token: u64,
        finished: bool,
        one: &mut Tx,
    ) -> bool {
        let tx_cb = self.motion.completions.take_callback(token);
        let el_cb = path
            .as_deref()
            .and_then(|p| self.node(p))
            .and_then(|n| n.handlers.on_anim_complete.clone());
        match (tx_cb, el_cb) {
            (Some(tx_fn), Some(el_fn)) => {
                tx_fn(app.states(), finished, one);
                let saved = crate::el::take_chain_flags(one);
                el_fn(app.states(), token, finished, one);
                crate::el::merge_chain_flags(one, saved);
                true
            }
            (Some(tx_fn), None) => {
                tx_fn(app.states(), finished, one);
                true
            }
            (None, Some(el_fn)) => {
                el_fn(app.states(), token, finished, one);
                true
            }
            (None, None) => false,
        }
    }
}