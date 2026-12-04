//! Per-host shortcut event queue, handler dispatch, and hold-state tracking.

use super::{RECEIVING, super::{GlobalShortcutEvent, ShortcutId, ShortcutPhase, Sink, hold::HoldTracker}};
use crate::{Tx, app::Shared, runtime::Waker};
use rune_core::sync::lock_unpoisoned;
use std::{collections::VecDeque, sync::{Arc, Mutex, Weak}};

type PressHandler<S> = Arc<dyn Fn(&mut S, &mut Tx) + Send + Sync>;
type PhaseHandler<S> = Arc<dyn Fn(&mut S, GlobalShortcutEvent, &mut Tx) + Send + Sync>;

pub(in crate::shortcuts) enum Handler<S> {
    Press(PressHandler<S>),
    Phase(PhaseHandler<S>),
}

impl<S> Clone for Handler<S> {
    fn clone(&self) -> Self {
        match self {
            Self::Press(f) => Self::Press(f.clone()),
            Self::Phase(f) => Self::Phase(f.clone()),
        }
    }
}

impl<S> Handler<S> {
    pub(super) fn wants_release(&self) -> bool {
        matches!(self, Self::Phase(_))
    }

    pub(super) fn invoke(&self, id: ShortcutId, phase: ShortcutPhase, state: &mut S, tx: &mut Tx) -> bool {
        match self {
            Self::Press(f) => {
                if phase != ShortcutPhase::Pressed { return false; }
                f(state, tx);
                true
            }
            Self::Phase(f) => {
                f(state, GlobalShortcutEvent { id, phase }, tx);
                true
            }
        }
    }
}

/// The host an engine's activations belong to.
pub(super) struct Delivery<S: 'static> {
    pub(super) shared: Weak<Shared<S>>,
    pub(super) generation: u64,
    pub(super) wake: Waker,
    pub(super) live: Weak<()>,
    /// The host's transitions, oldest first. Each update queued for them runs the oldest, so
    /// however hosts pass updates along, this host runs its transitions in arrival order.
    pub(super) pressed: Mutex<VecDeque<(ShortcutId, ShortcutPhase, Option<String>)>>,
    /// Tracks which phase-aware shortcuts have been delivered `Pressed` to their handler and
    /// not yet delivered `Released`, so repeats/orphans are deduplicated and `unregister`
    /// synthesizes a clean `Released` iff the handler actually observed `Pressed`.
    pub(super) held: Mutex<HoldTracker>,
}

/// What a backend calls when its shortcut transitions: it queues the event and wakes the
/// engine's own host, never the window that connected last, which may have closed. An event for
/// a host that has gone queues nothing, as its activation would run nothing.
pub(super) fn sink<S: 'static>(delivery: Arc<Delivery<S>>) -> Sink {
    Arc::new(move |id, phase, token| {
        if delivery.live.strong_count() == 0 { return; }
        if let Some(shared) = delivery.shared.upgrade() {
            lock_unpoisoned(&delivery.pressed).push_back((id, phase, token));
            shared.queue_update(deliver(delivery.clone()));
            (delivery.wake)();
        }
    })
}

/// Queues a synthetic `Released` event for `id` using `handler` when a held shortcut is
/// unregistered after its handler already observed `Pressed`.
pub(super) fn queue_synthetic_release<S: 'static>(delivery: Arc<Delivery<S>>, id: ShortcutId, handler: Handler<S>) {
    if delivery.live.strong_count() == 0 { return; }
    if let Some(shared) = delivery.shared.upgrade() {
        let wake = delivery.wake.clone();
        shared.queue_update(deliver_synthetic_release(delivery, id, handler));
        wake();
    }
}

/// An activation, as an update: it runs the host's oldest transition. It runs only on its own
/// host's state, and only while that host is the newest. Another host delivering it leaves it
/// for its own host, and wakes that host; an activation whose host was replaced or has gone
/// runs nothing, and discards a transition, so the host's queue holds only those that can run.
#[allow(clippy::type_complexity)]
fn deliver<S: 'static>(delivery: Arc<Delivery<S>>) -> Box<dyn FnOnce(&mut S, &mut Tx) -> bool + Send> {
    Box::new(move |state, tx| {
        // Once stale, a host's transitions all are, so which one goes doesn't matter.
        let discard = || { lock_unpoisoned(&delivery.pressed).pop_front(); false };
        let Some(shared) = delivery.shared.upgrade() else { return discard() };
        if !shared.shortcuts.control.current(delivery.generation) { return discard(); }
        if RECEIVING.with(|receiving| receiving.get()) != Some(delivery.generation) {
            if delivery.live.strong_count() == 0 { return discard(); }
            let wake = delivery.wake.clone();
            shared.queue_update(deliver(delivery));
            wake();
            return false;
        }
        let Some((id, phase, token)) = lock_unpoisoned(&delivery.pressed).pop_front() else { return false };
        let Some(handler) = lock_unpoisoned(&shared.shortcuts.handlers).get(&id).map(|(_, handler)| handler.clone()) else { return false };
        let phase = if handler.wants_release() {
            let Some(phase) = lock_unpoisoned(&delivery.held).transition(id, phase) else { return false };
            phase
        } else {
            if phase != ShortcutPhase::Pressed { return false; }
            phase
        };
        if token.is_some() { tx.cold_mut().shortcut_activation_token = token; }
        let ran = handler.invoke(id, phase, state, tx);
        if let Some(cold) = tx.cold.as_deref_mut() { cold.shortcut_activation_token = None; }
        ran
    })
}

#[allow(clippy::type_complexity)]
fn deliver_synthetic_release<S: 'static>(
    delivery: Arc<Delivery<S>>,
    id: ShortcutId,
    handler: Handler<S>,
) -> Box<dyn FnOnce(&mut S, &mut Tx) -> bool + Send> {
    Box::new(move |state, tx| {
        let Some(shared) = delivery.shared.upgrade() else { return false };
        if !shared.shortcuts.control.current(delivery.generation) { return false; }
        if RECEIVING.with(|receiving| receiving.get()) != Some(delivery.generation) {
            if delivery.live.strong_count() == 0 { return false; }
            let wake = delivery.wake.clone();
            shared.queue_update(deliver_synthetic_release(delivery, id, handler));
            wake();
            return false;
        }
        handler.invoke(id, ShortcutPhase::Released, state, tx)
    })
}
