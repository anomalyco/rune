use std::collections::VecDeque;
use rune_motion::MotionEvent;
use rune_el::runtime::anim_completion::{MAX_BUFFERED_MOTION_EVENTS, MAX_PENDING_COMPLETIONS};
use super::*;
#[doc(hidden)] pub use rune_el::runtime::anim_completion::{AnimCompleteOnceFn, AnimCompleteRequest};

/// Per-runtime motion completion state owned by [`tracks::MotionState`].
#[derive(Default)]
#[doc(hidden)] pub struct CompletionState {
    callbacks: VecDeque<(u64, AnimCompleteOnceFn)>,
    // Kept as a contiguous `Vec` because `Runtime::motion_events(&self)` returns `&[MotionEvent]`;
    // `events_head` advances in O(1) on overflow and compacts amortized once `MAX_BUFFERED_MOTION_EVENTS`
    // evicted entries accumulate.
    events: Vec<MotionEvent>,
    events_head: usize,
    /// Present nodes holding both an unreported one-shot `Sequence` and `El::on_sequence_end`.
    sequence_end_watchers: Vec<NodeId>,
}

impl CompletionState {
    #[doc(hidden)] pub fn register(&mut self, request: AnimCompleteRequest) {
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
    #[doc(hidden)] pub fn has_callback(&self, token: u64) -> bool {
        token != 0 && self.callbacks.iter().any(|(t, _)| *t == token)
    }

    #[doc(hidden)] pub fn take_callback(&mut self, token: u64) -> Option<AnimCompleteOnceFn> {
        if token == 0 {
            return None;
        }
        let pos = self.callbacks.iter().position(|(t, _)| *t == token)?;
        self.callbacks.remove(pos).map(|(_, f)| f)
    }

    #[doc(hidden)] pub fn record_event(&mut self, event: MotionEvent) {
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
    #[doc(hidden)] pub fn events(&self) -> &[MotionEvent] {
        &self.events[self.events_head..]
    }

    #[inline]
    #[doc(hidden)] pub fn take_events(&mut self) -> Vec<MotionEvent> {
        if self.events_head > 0 {
            self.events.drain(..self.events_head);
            self.events_head = 0;
        }
        std::mem::take(&mut self.events)
    }

    #[doc(hidden)] pub fn rest(&mut self) {
        let cb_cap = (self.callbacks.len().saturating_mul(2)).max(8);
        if self.callbacks.capacity() > cb_cap {
            self.callbacks.shrink_to(cb_cap);
        }
        if self.events_head > 0 {
            self.events.drain(..self.events_head);
            self.events_head = 0;
        }
        crate::runtime::rest::shrink_vec(&mut self.events, 16);
        crate::runtime::rest::shrink_vec(&mut self.sequence_end_watchers, 8);
    }

    #[inline]
    pub(crate) fn clear_sequence_end_watchers(&mut self) {
        self.sequence_end_watchers.clear();
    }

    #[inline]
    pub(crate) fn watch_sequence_end(&mut self, id: NodeId) {
        self.sequence_end_watchers.push(id);
    }

    #[inline]
    pub(crate) fn has_sequence_end_watchers(&self) -> bool {
        !self.sequence_end_watchers.is_empty()
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn pending_callback_count(&self) -> usize {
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
    #[doc(hidden)] pub fn set_or_complete_reduced<T: rune_motion::Animatable + PartialEq>(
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
                self.scene_set(id, prop, identity);
            }
            self.scene_animate(
                id,
                prop,
                to,
                Anim { curve: rune_motion::Curve::Instant, delay: 0.0, ..anim },
            );
        } else {
            self.scene_set(id, prop, to);
        }
    }

    /// Sets `prop` to `to` when `quiet`, snaps (emitting completion for non-zero tokens) under
    /// Reduce Motion, or animates it from `identity` when its target changed.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn snap_or_animate<T: rune_motion::Animatable + PartialEq>(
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
            self.scene_set(id, prop, to);
        } else if self.reduced_motion {
            self.set_or_complete_reduced(id, prop, to, identity, motion);
        } else if self.scene.store().target(id, prop) != Some(to) {
            if !self.scene.store().has(id, prop) {
                self.scene_set(id, prop, identity);
            }
            self.scene_animate(id, prop, to, motion.unwrap_or_else(|| spring.into()));
        }
    }

    /// Drains `MotionEvent::Completed` events from `self.scene.store().events()`, records them
    /// for [`Self::take_motion_events`], and queues `Action::AnimComplete` for any matching
    /// `Tx::on_anim_complete` or live `El::on_anim_complete` handler. Returns `true` when at
    /// least one callback action was queued for the next frame.
    #[inline]
    #[doc(hidden)] pub fn drain_motion_completions(&mut self) -> bool {
        if self.scene.store().events().is_empty() && !self.motion.completions.has_sequence_end_watchers() {
            return false;
        }
        self.drain_motion_completions_cold()
    }

    #[cold]
    #[inline(never)]
    fn drain_motion_completions_cold(&mut self) -> bool {
        let mut queued = false;
        if !self.scene.store().events().is_empty() {
            let Self { scene, motion, tree, frame, .. } = self;
            let store_events = scene.store().events();
            for &ev in store_events {
                let MotionEvent::Completed { token, node, finished, .. } = ev else { continue };
                if token == 0 {
                    continue;
                }
                motion.completions.record_event(ev);
                let has_tx = motion.completions.has_callback(token);
                let el_path = tree.slot_of_id(node).and_then(|i| {
                    let n = tree.node(i);
                    n.handlers
                        .get()
                        .and_then(|h| h.on_anim_complete.as_ref())
                        .map(|_| n.path.clone())
                });
                if has_tx || el_path.is_some() {
                    frame.queue.push(Action::AnimComplete { path: el_path, token, finished });
                    queued = true;
                }
            }
        }
        if self.motion.completions.has_sequence_end_watchers() {
            queued |= self.drain_sequence_ends();
        }
        queued
    }

    fn drain_sequence_ends(&mut self) -> bool {
        let mut watchers = std::mem::take(&mut self.motion.completions.sequence_end_watchers);
        let mut queued = false;
        watchers.retain(|&id| {
            let Some(slot) = self.tree.slot_of_id(id) else {
                return false;
            };
            if !self.tree.is_present(slot)
                || self.subtree_exiting(slot)
                || self.subtree_unmounted(slot)
            {
                return false;
            }
            let n = self.tree.node(slot);
            if n.hidden()
                || n.looping.is_none()
                || !n
                    .handlers
                    .get()
                    .and_then(|h| h.rare_get())
                    .is_some_and(|r| r.on_sequence_end.is_some())
            {
                return false;
            }
            let now = self.scene.store().node_time(id);
            let Some(track) = self.motion.loops.get_mut(&id) else {
                return false;
            };
            if !track.is_enabled() || !track.is_one_shot_sequence() {
                return false;
            }
            if track.take_sequence_end(now) {
                let path = self.tree.node(slot).path.clone();
                self.frame.queue.push(Action::SequenceEnd(path, id));
                queued = true;
                return false;
            }
            !track.sequence_end_reported()
        });
        self.motion.completions.sequence_end_watchers = watchers;
        queued
    }

    /// Runs a queued `Action::SequenceEnd` if the same live element still holds the ended
    /// one-shot sequence and an `El::on_sequence_end` handler.
    #[doc(hidden)] pub fn run_sequence_end(
        &mut self,
        app: &mut dyn AppDriver,
        path: &str,
        id: NodeId,
        one: &mut Tx,
    ) -> bool {
        let Some(n) = self.node(path) else { return false };
        if n.id != id || n.hidden() || n.looping.is_none() {
            return false;
        }
        let Some(track) = self.motion.loop_track(id) else { return false };
        if !track.is_enabled() || !track.is_one_shot_sequence() || !track.sequence_end_reported() {
            return false;
        }
        let Some(f) = n
            .handlers
            .get()
            .and_then(|h| h.rare_get())
            .and_then(|r| r.on_sequence_end.clone())
        else {
            return false;
        };
        f(app.states(), one);
        true
    }

    /// Runs a queued `Action::AnimComplete`, invoking any registered `Tx::on_anim_complete`
    /// callback for `token` and/or the live element's `El::on_anim_complete` handler.
    #[doc(hidden)] pub fn run_anim_complete(
        &mut self,
        app: &mut dyn AppDriver,
        path: Option<types::NodePath>,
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
