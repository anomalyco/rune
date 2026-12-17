//! Pure deterministic cross-process queued-name aggregation state machine for a single Linux
//! `.desktop` launcher entry.

use std::collections::BTreeMap;

use super::linux::LauncherEntryState;

/// Role held by this process in optional cross-process aggregation for one `.desktop` ID.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum PeerMode {
    /// Emit `com.canonical.Unity.LauncherEntry.Update` directly without claiming a shared name.
    #[default]
    SingleProcess,
    /// Waiting for `RequestName` reply for the shared queued bus name.
    Acquiring,
    /// Primary owner of the shared bus name: combines local + remote peers and emits `Update`.
    Owner,
    /// Queued contributor: forwards local state via `Report`/`Clear` to the current owner.
    Peer,
}

/// Side effect produced by [`PeerAggregator`] for the D-Bus worker to execute.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum PeerAction {
    AcquireQueuedName,
    ReleaseQueuedName,
    EmitSignal(LauncherEntryState),
    SendReport(LauncherEntryState),
    SendClear,
}

/// Pure deterministic cross-process coordinator state machine for a single `.desktop` ID.
#[derive(Clone, Debug, Default)]
#[doc(hidden)] pub struct PeerAggregator {
    mode: PeerMode,
    local: LauncherEntryState,
    peers: BTreeMap<String, LauncherEntryState>,
    last_emitted: Option<LauncherEntryState>,
    last_reported: Option<LauncherEntryState>,
}

impl PeerAggregator {
    #[doc(hidden)] pub fn new() -> Self {
        Self::default()
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn mode(&self) -> PeerMode {
        self.mode
    }

    /// Updates this process's aggregated local window state.
    #[doc(hidden)] pub fn set_local(&mut self, state: LauncherEntryState) -> Vec<PeerAction> {
        self.local = state;
        match self.mode {
            PeerMode::SingleProcess => self.maybe_emit(state, false).into_iter().collect(),
            PeerMode::Acquiring => Vec::new(),
            PeerMode::Owner => {
                let combined = self.combined();
                self.maybe_emit(combined, false).into_iter().collect()
            }
            PeerMode::Peer => self.sync_peer_report().into_iter().collect(),
        }
    }

    /// Enables or disables queued-name cross-process aggregation.
    #[doc(hidden)] pub fn set_multiprocess(&mut self, enabled: bool) -> Vec<PeerAction> {
        if enabled {
            if matches!(self.mode, PeerMode::SingleProcess) {
                self.mode = PeerMode::Acquiring;
                return vec![PeerAction::AcquireQueuedName];
            }
            return Vec::new();
        }
        let mut actions = Vec::new();
        match self.mode {
            PeerMode::SingleProcess => {}
            PeerMode::Acquiring => {
                self.mode = PeerMode::SingleProcess;
                actions.push(PeerAction::ReleaseQueuedName);
                if let Some(a) = self.maybe_emit(self.local, false) {
                    actions.push(a);
                }
            }
            PeerMode::Owner => {
                self.peers.clear();
                self.mode = PeerMode::SingleProcess;
                actions.push(PeerAction::ReleaseQueuedName);
                if let Some(a) = self.maybe_emit(self.local, false) {
                    actions.push(a);
                }
            }
            PeerMode::Peer => {
                if self.last_reported.is_some_and(|s| !s.is_empty()) {
                    actions.push(PeerAction::SendClear);
                }
                self.last_reported = None;
                self.mode = PeerMode::SingleProcess;
                actions.push(PeerAction::ReleaseQueuedName);
                if let Some(a) = self.maybe_emit(self.local, false) {
                    actions.push(a);
                }
            }
        }
        actions
    }

    /// Applies the reply from `RequestName` (called without `DoNotQueue`).
    #[doc(hidden)] pub fn on_name_requested(&mut self, is_owner: bool) -> Vec<PeerAction> {
        if !matches!(self.mode, PeerMode::Acquiring) {
            return Vec::new();
        }
        self.peers.clear();
        self.last_reported = None;
        if is_owner {
            self.mode = PeerMode::Owner;
            let combined = self.combined();
            self.maybe_emit(combined, false).into_iter().collect()
        } else {
            self.mode = PeerMode::Peer;
            self.last_emitted = None;
            self.sync_peer_report().into_iter().collect()
        }
    }

    /// Handles `org.freedesktop.DBus.NameOwnerChanged` for this entry's coordinator bus name.
    #[doc(hidden)] pub fn on_owner_changed(
        &mut self,
        new_owner: &str,
        my_unique_name: &str,
    ) -> Vec<PeerAction> {
        if matches!(self.mode, PeerMode::SingleProcess) {
            return Vec::new();
        }
        if !new_owner.is_empty() && new_owner == my_unique_name {
            if matches!(self.mode, PeerMode::Owner) {
                return Vec::new();
            }
            let promoted_from_peer = matches!(self.mode, PeerMode::Peer);
            self.mode = PeerMode::Owner;
            self.peers.clear();
            self.last_reported = None;
            let combined = self.combined();
            // Force-emit on promotion from peer so any stale badge left by a crashed owner clears
            // even when this successor's local state is empty.
            self.maybe_emit(combined, promoted_from_peer).into_iter().collect()
        } else if !new_owner.is_empty() {
            self.mode = PeerMode::Peer;
            self.peers.clear();
            self.last_emitted = None;
            self.last_reported = None;
            self.sync_peer_report().into_iter().collect()
        } else {
            if matches!(self.mode, PeerMode::Owner) {
                self.mode = PeerMode::Peer;
                self.peers.clear();
                self.last_reported = None;
            }
            Vec::new()
        }
    }

    /// Handles an incoming `Report` from a remote peer's unique bus name.
    ///
    /// Self-reports (`sender == my_unique_name`) are ignored so an in-flight call racing a
    /// `Peer -> Owner` promotion never double-counts `local`.
    #[doc(hidden)] pub fn on_peer_report(
        &mut self,
        sender: &str,
        my_unique_name: &str,
        contribution: LauncherEntryState,
    ) -> Vec<PeerAction> {
        if !matches!(self.mode, PeerMode::Owner) || sender.is_empty() || sender == my_unique_name {
            return Vec::new();
        }
        if contribution.is_empty() {
            if self.peers.remove(sender).is_none() {
                return Vec::new();
            }
        } else if self.peers.get(sender).copied() == Some(contribution) {
            return Vec::new();
        } else {
            self.peers.insert(sender.to_owned(), contribution);
        }
        let combined = self.combined();
        self.maybe_emit(combined, false).into_iter().collect()
    }

    /// Handles an incoming `Clear` from a remote peer's unique bus name.
    #[doc(hidden)] pub fn on_peer_clear(&mut self, sender: &str, my_unique_name: &str) -> Vec<PeerAction> {
        self.on_peer_report(sender, my_unique_name, LauncherEntryState::EMPTY)
    }

    /// Handles `NameOwnerChanged(name, old_owner, "")` when a peer disconnects or crashes.
    #[doc(hidden)] pub fn on_name_removed(&mut self, vanished_name: &str) -> Vec<PeerAction> {
        if !matches!(self.mode, PeerMode::Owner) || self.peers.remove(vanished_name).is_none() {
            return Vec::new();
        }
        let combined = self.combined();
        self.maybe_emit(combined, false).into_iter().collect()
    }

    /// Combined state when acting as `Owner`.
    #[doc(hidden)] pub fn combined(&self) -> LauncherEntryState {
        self.peers.values().copied().fold(self.local, LauncherEntryState::merge)
    }

    fn maybe_emit(&mut self, next: LauncherEntryState, force: bool) -> Option<PeerAction> {
        let should = if force {
            true
        } else {
            match self.last_emitted {
                None => !next.is_empty(),
                Some(prev) => prev != next,
            }
        };
        if should {
            self.last_emitted = Some(next);
            Some(PeerAction::EmitSignal(next))
        } else {
            None
        }
    }

    fn sync_peer_report(&mut self) -> Option<PeerAction> {
        let next = self.local;
        let should = match self.last_reported {
            None => !next.is_empty(),
            Some(prev) => prev != next,
        };
        if !should {
            return None;
        }
        self.last_reported = Some(next);
        Some(if next.is_empty() { PeerAction::SendClear } else { PeerAction::SendReport(next) })
    }
}
