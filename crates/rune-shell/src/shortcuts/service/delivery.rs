//! Per-host shortcut event queue, handler dispatch, and hold-state tracking.

use super::{Hub, RECEIVING, ShortcutsCoreExt, super::{GlobalShortcutEvent, ShortcutId, ShortcutPhase, Sink, hold::HoldTracker}};
use crate::app::shell_hooks::{ErasedShortcutHandler, ErasedStateUpdate, QueueStateUpdate};
use crate::{Tx, runtime::Waker};
use std::{any::Any, collections::VecDeque, sync::{Arc, Mutex, Weak}};

#[doc(hidden)] pub type PressHandler = Arc<dyn Fn(&mut dyn Any, &mut Tx) + Send + Sync>;
#[doc(hidden)] pub type PhaseHandler = Arc<dyn Fn(&mut dyn Any, GlobalShortcutEvent, &mut Tx) + Send + Sync>;

#[derive(Clone)]
#[doc(hidden)] pub enum Handler {
    Press(PressHandler),
    Phase(PhaseHandler),
}

impl From<ErasedShortcutHandler> for Handler {
    fn from(handler: ErasedShortcutHandler) -> Self {
        match handler {
            ErasedShortcutHandler::Press(f) => Self::Press(f),
            ErasedShortcutHandler::Phase(f) => Self::Phase(f),
        }
    }
}

impl Handler {
    #[doc(hidden)] pub fn wants_release(&self) -> bool {
        matches!(self, Self::Phase(_))
    }

    #[doc(hidden)] pub fn invoke(&self, id: ShortcutId, phase: ShortcutPhase, state: &mut dyn Any, tx: &mut Tx) -> bool {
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
#[doc(hidden)] pub struct Delivery {
    #[doc(hidden)] pub hub: Weak<Hub>,
    #[doc(hidden)] pub queue_update: QueueStateUpdate,
    #[doc(hidden)] pub generation: u64,
    #[doc(hidden)] pub wake: Waker,
    #[doc(hidden)] pub live: Weak<()>,
    /// The host's transitions, oldest first. Each update queued for them runs the oldest, so
    /// however hosts pass updates along, this host runs its transitions in arrival order.
    #[doc(hidden)] pub pressed: Mutex<VecDeque<(ShortcutId, ShortcutPhase, Option<String>)>>,
    /// Tracks which phase-aware shortcuts have been delivered `Pressed` to their handler and
    /// not yet delivered `Released`, so repeats/orphans are deduplicated and `unregister`
    /// synthesizes a clean `Released` iff the handler actually observed `Pressed`.
    #[doc(hidden)] pub held: Mutex<HoldTracker>,
}

/// What a backend calls when its shortcut transitions: it queues the event and wakes the
/// engine's own host, never the window that connected last, which may have closed. An event for
/// a host that has gone queues nothing, as its activation would run nothing.
#[doc(hidden)] pub fn sink(delivery: Arc<Delivery>) -> Sink {
    Arc::new(move |id, phase, token| {
        if delivery.live.strong_count() == 0 { return; }
        if delivery.hub.upgrade().is_some() {
            delivery.pressed.lock().unwrap().push_back((id, phase, token));
            (delivery.queue_update)(deliver(delivery.clone()));
            (delivery.wake)();
        }
    })
}

/// Queues a synthetic `Released` event for `id` using `handler` when a held shortcut is
/// unregistered after its handler already observed `Pressed`.
#[doc(hidden)] pub fn queue_synthetic_release(delivery: Arc<Delivery>, id: ShortcutId, handler: Handler) {
    if delivery.live.strong_count() == 0 { return; }
    if delivery.hub.upgrade().is_some() {
        let wake = delivery.wake.clone();
        let queue_update = delivery.queue_update.clone();
        queue_update(deliver_synthetic_release(delivery, id, handler));
        wake();
    }
}

/// An activation, as an update: it runs the host's oldest transition. It runs only on its own
/// host's state, and only while that host is the newest. Another host delivering it leaves it
/// for its own host, and wakes that host; an activation whose host was replaced or has gone
/// runs nothing, and discards a transition, so the host's queue holds only those that can run.
fn deliver(delivery: Arc<Delivery>) -> ErasedStateUpdate {
    Box::new(move |state, tx| {
        // Once stale, a host's transitions all are, so which one goes doesn't matter.
        let discard = || { delivery.pressed.lock().unwrap().pop_front(); false };
        let Some(hub) = delivery.hub.upgrade() else { return discard() };
        if !hub.core.inner().control.current(delivery.generation) { return discard(); }
        if RECEIVING.with(|receiving| receiving.get()) != Some(delivery.generation) {
            if delivery.live.strong_count() == 0 { return discard(); }
            let wake = delivery.wake.clone();
            let queue_update = delivery.queue_update.clone();
            queue_update(deliver(delivery));
            wake();
            return false;
        }
        let Some((id, phase, token)) = delivery.pressed.lock().unwrap().pop_front() else { return false };
        let Some(handler) = hub.handlers.lock().unwrap().get(&id).map(|(_, handler)| handler.clone()) else { return false };
        let phase = if handler.wants_release() {
            let Some(phase) = delivery.held.lock().unwrap().transition(id, phase) else { return false };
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

fn deliver_synthetic_release(
    delivery: Arc<Delivery>,
    id: ShortcutId,
    handler: Handler,
) -> ErasedStateUpdate {
    Box::new(move |state, tx| {
        let Some(hub) = delivery.hub.upgrade() else { return false };
        if !hub.core.inner().control.current(delivery.generation) { return false; }
        if RECEIVING.with(|receiving| receiving.get()) != Some(delivery.generation) {
            if delivery.live.strong_count() == 0 { return false; }
            let wake = delivery.wake.clone();
            let queue_update = delivery.queue_update.clone();
            queue_update(deliver_synthetic_release(delivery, id, handler));
            wake();
            return false;
        }
        handler.invoke(id, ShortcutPhase::Released, state, tx)
    })
}
