//! Pure-Rust per-connection X11 child-event router shared across all sibling windows on the same
//! X11 connection so polling one host never drops `CreateNotify`, `ReparentNotify`, or
//! `DestroyNotify` notifications belonging to another window's hosted native views.

#![cfg_attr(not(any(test, feature = "test-hooks", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))), allow(dead_code))]

use rune_core::fx::FxHashMap;

/// Upper bound on buffered `ChildAttached` events per sibling host so a hidden or unpolled window
/// cannot grow unboundedly while another window actively pumps the shared X11 connection.
/// Reaching this cap sets `needs_reconcile` so the host reconciles all tracked windows on its next
/// drain, and `ClipDestroyed` notifications are never dropped.
#[doc(hidden)] pub const MAX_QUEUED_EVENTS_PER_HOST: usize = 256;

/// Normalized X11 child-window lifecycle notification routed across sibling hosts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum X11RoutedEvent {
    /// A child window was created inside or reparented into `container_win`.
    ChildAttached { container_win: u32, child_win: u32 },
    /// A hosted `clip_win` was destroyed externally.
    ClipDestroyed { clip_win: u32 },
}

/// Drained per-host event batch returned by [`X11EventRouter::take_for_host`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct X11HostEventBatch {
    #[doc(hidden)] pub events: Vec<X11RoutedEvent>,
    /// `true` when the per-host queue hit [`MAX_QUEUED_EVENTS_PER_HOST`] before this drain; the
    /// host must reconcile all tracked slots (re-checking clip liveness and resizing direct
    /// children) so no attach or destroy notification can be missed.
    #[doc(hidden)] pub needs_reconcile: bool,
}

#[derive(Default)]
struct HostEventQueue {
    events: Vec<X11RoutedEvent>,
    overflowed: bool,
}

/// Routes drained X11 events by target window ID to their owning host window's queue.
#[derive(Default)]
#[doc(hidden)] pub struct X11EventRouter {
    /// Maps each live `clip_win` and `container_win` XID to its owning host window ID.
    owners: FxHashMap<u32, u64>,
    /// Per-host FIFO queues of events pumped from the shared connection by any sibling host.
    queues: FxHashMap<u64, HostEventQueue>,
}

impl X11EventRouter {
    /// Registers or re-assigns `(clip_win, container_win)` to `host_id` (for initial creation and
    /// cross-window reparenting).
    #[doc(hidden)] pub fn register_slot(&mut self, host_id: u64, clip_win: u32, container_win: u32) {
        self.owners.insert(clip_win, host_id);
        self.owners.insert(container_win, host_id);
    }

    /// Removes `(clip_win, container_win)` from routing once destroyed.
    #[cfg_attr(not(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11")), allow(dead_code))]
    #[doc(hidden)] pub fn unregister_slot(&mut self, clip_win: u32, container_win: u32) {
        self.owners.remove(&clip_win);
        self.owners.remove(&container_win);
    }

    /// Removes all registrations and buffered events for a closing host window without disturbing
    /// sibling hosts.
    #[doc(hidden)] pub fn unregister_host(&mut self, host_id: u64) {
        self.owners.retain(|_, &mut owner| owner != host_id);
        self.queues.remove(&host_id);
    }

    /// Routes one drained event to the queue of the host that owns its target window.
    ///
    /// When a host's queue reaches [`MAX_QUEUED_EVENTS_PER_HOST`], marks `overflowed = true` so
    /// the host performs a full reconciliation on its next drain. `ClipDestroyed` notifications
    /// are never dropped (evicting the oldest `ChildAttached` entry when needed, or appending if
    /// only destroy notifications are buffered).
    #[doc(hidden)] pub fn route(&mut self, event: X11RoutedEvent) {
        let target_win = match event {
            X11RoutedEvent::ChildAttached { container_win, .. } => container_win,
            X11RoutedEvent::ClipDestroyed { clip_win } => clip_win,
        };
        let Some(&owner) = self.owners.get(&target_win) else {
            return;
        };
        let queue = self.queues.entry(owner).or_default();
        if queue.events.len() < MAX_QUEUED_EVENTS_PER_HOST {
            queue.events.push(event);
            return;
        }
        queue.overflowed = true;
        if matches!(event, X11RoutedEvent::ClipDestroyed { .. }) {
            if queue.events.contains(&event) {
                return;
            }
            if let Some(pos) = queue
                .events
                .iter()
                .position(|ev| matches!(ev, X11RoutedEvent::ChildAttached { .. }))
            {
                queue.events.remove(pos);
            }
            queue.events.push(event);
        }
    }

    /// Drains all events and the overflow flag queued for `host_id`, leaving sibling hosts intact.
    #[doc(hidden)] pub fn take_for_host(&mut self, host_id: u64) -> X11HostEventBatch {
        match self.queues.remove(&host_id) {
            Some(queue) => X11HostEventBatch {
                events: queue.events,
                needs_reconcile: queue.overflowed,
            },
            None => X11HostEventBatch::default(),
        }
    }
}
