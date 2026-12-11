//! Pure-Rust per-connection X11 child-event router shared across all sibling windows on the same
//! X11 connection so polling one host never drops `CreateNotify`, `ReparentNotify`, or
//! `DestroyNotify` notifications belonging to another window's hosted native views.

#![cfg_attr(not(any(test, x11)), allow(dead_code))]

use rustc_hash::FxHashMap;

/// Upper bound on buffered events per sibling host so a hidden or unpolled window cannot grow
/// unboundedly while another window actively pumps the shared X11 connection.
pub(crate) const MAX_QUEUED_EVENTS_PER_HOST: usize = 256;

/// Normalized X11 child-window lifecycle notification routed across sibling hosts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum X11RoutedEvent {
    /// A child window was created inside or reparented into `container_win`.
    ChildAttached { container_win: u32, child_win: u32 },
    /// A hosted `clip_win` was destroyed externally.
    ClipDestroyed { clip_win: u32 },
}

/// Routes drained X11 events by target window ID to their owning host window's queue.
#[derive(Default)]
pub(crate) struct X11EventRouter {
    /// Maps each live `clip_win` and `container_win` XID to its owning host window ID.
    owners: FxHashMap<u32, u64>,
    /// Per-host FIFO queues of events pumped from the shared connection by any sibling host.
    queues: FxHashMap<u64, Vec<X11RoutedEvent>>,
}

impl X11EventRouter {
    /// Registers or re-assigns `(clip_win, container_win)` to `host_id` (for initial creation and
    /// cross-window reparenting).
    pub(crate) fn register_slot(&mut self, host_id: u64, clip_win: u32, container_win: u32) {
        self.owners.insert(clip_win, host_id);
        self.owners.insert(container_win, host_id);
    }

    /// Removes `(clip_win, container_win)` from routing once destroyed.
    pub(crate) fn unregister_slot(&mut self, clip_win: u32, container_win: u32) {
        self.owners.remove(&clip_win);
        self.owners.remove(&container_win);
    }

    /// Removes all registrations and buffered events for a closing host window without disturbing
    /// sibling hosts.
    pub(crate) fn unregister_host(&mut self, host_id: u64) {
        self.owners.retain(|_, &mut owner| owner != host_id);
        self.queues.remove(&host_id);
    }

    /// Routes one drained event to the queue of the host that owns its target window.
    pub(crate) fn route(&mut self, event: X11RoutedEvent) {
        let target_win = match event {
            X11RoutedEvent::ChildAttached { container_win, .. } => container_win,
            X11RoutedEvent::ClipDestroyed { clip_win } => clip_win,
        };
        let Some(&owner) = self.owners.get(&target_win) else {
            return;
        };
        let queue = self.queues.entry(owner).or_default();
        if queue.len() < MAX_QUEUED_EVENTS_PER_HOST {
            queue.push(event);
        }
    }

    /// Drains all events queued for `host_id` in FIFO order, leaving sibling hosts' queues intact.
    pub(crate) fn take_for_host(&mut self, host_id: u64) -> Vec<X11RoutedEvent> {
        self.queues.remove(&host_id).unwrap_or_default()
    }
}