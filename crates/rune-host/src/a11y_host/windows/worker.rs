//! Multi-threaded-apartment (MTA) [`WorkerTarget`] executing Windows UI Automation commits,
//! `QueuedEvents::raise()`, and root `NotifyWinEvent` broadcasts on the lazy `"rune-a11y"` worker.

#![forbid(unsafe_code)]

use std::sync::{Arc, Mutex};

use rune_a11y::windows::QueuedEvents;
use rune_runtime::a11y::batch::A11yCommitBatch;

use super::super::worker::{QueuedBatch, UrgentA11yOp, WorkerTarget};
use super::{RootWinEventState, SharedState, apply_host_focus_bool, emit_win_events_unlocked};
use crate::a11y::tree::{Changes, TreeCommitTarget};

struct WinCommit<'a> {
    adapter: &'a mut rune_a11y::windows::Adapter,
    events: Option<QueuedEvents>,
}

impl TreeCommitTarget for WinCommit<'_> {
    fn commit_full(
        &mut self,
        shared: &mut rune_a11y::SharedA11yTree,
        apply_reset: &mut dyn FnMut(&mut rune_a11y::A11yTree),
        apply_diff: &mut dyn FnMut(&mut rune_a11y::A11yTree, &mut dyn rune_a11y::BridgeChangeHandler),
    ) {
        self.events = self
            .adapter
            .commit_shared_full(shared, apply_reset, apply_diff);
    }

    fn commit_delta(
        &mut self,
        shared: &mut rune_a11y::SharedA11yTree,
        apply: &mut dyn FnMut(&mut rune_a11y::A11yTree, &mut dyn rune_a11y::BridgeChangeHandler),
    ) {
        self.events = self.adapter.commit_shared_delta(shared, apply);
    }
}

/// MTA worker target executing Windows UIA commits, `QueuedEvents::raise()`, and `NotifyWinEvent`
/// off the UI thread.
pub(crate) struct WinWorkerTarget {
    pub(super) hwnd: isize,
    pub(super) shared: Arc<SharedState>,
    pub(super) win_events: Arc<Mutex<RootWinEventState>>,
    pub(super) tree: rune_a11y::SharedA11yTree,
    pub(super) wake: crate::Waker,
}

impl WorkerTarget for WinWorkerTarget {
    type ThreadGuard = Option<crate::platform::win32::win_com::ComGuard>;

    fn enter_thread(&self) -> Self::ThreadGuard {
        crate::platform::win32::win_com::ComGuard::enter_mta().ok()
    }

    fn apply_urgent(&mut self, op: UrgentA11yOp) {
        match op {
            UrgentA11yOp::HostFocus(focused) => {
                let events = {
                    let mut s = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
                    apply_host_focus_bool(&mut s, focused)
                };
                if let Some(events) = events {
                    events.raise();
                }
            }
            UrgentA11yOp::FocusOnly { focus } => {
                self.apply_batch(QueuedBatch {
                    batch: A11yCommitBatch::FocusOnly { focus },
                    host_focus: None,
                    motion: false,
                });
            }
            UrgentA11yOp::AnnounceOnly {
                focus,
                pass,
                print,
                announcer,
            } => {
                self.apply_batch(QueuedBatch {
                    batch: A11yCommitBatch::AnnounceOnly {
                        focus,
                        pass,
                        print,
                        announcer,
                    },
                    host_focus: None,
                    motion: false,
                });
            }
            UrgentA11yOp::FlushWinEvents { now } => {
                let _ = emit_win_events_unlocked(
                    self.hwnd,
                    &self.win_events,
                    Changes::default(),
                    false,
                    now,
                );
            }
            UrgentA11yOp::NotifyStructure { now } => {
                if emit_win_events_unlocked(
                    self.hwnd,
                    &self.win_events,
                    Changes {
                        structure: true,
                        moved: false,
                    },
                    false,
                    now,
                ) {
                    (self.wake)();
                }
            }
        }
    }

    fn apply_batch(&mut self, mut queued: QueuedBatch) {
        // Expand deferred `Role::TextRun` payloads strictly before acquiring any lock.
        queued.batch.expand_deferred();
        let (focus_events, batch_events, changes, active) = {
            let mut s = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
            let focus_events = queued
                .host_focus
                .and_then(|focused| apply_host_focus_bool(&mut s, focused));
            if !s.adapter.is_active() || s.adapter.is_dormant() {
                (focus_events, None, Changes::default(), false)
            } else {
                let mut commit = WinCommit {
                    adapter: &mut s.adapter,
                    events: None,
                };
                let outcome = queued
                    .batch
                    .commit_to_target(&mut self.tree, &mut commit, None);
                (focus_events, commit.events, outcome.changes, true)
            }
        };
        // All Rust locks (`SharedState::state` and `SharedA11yTree`) are dropped before UIA FFI.
        if let Some(events) = focus_events {
            events.raise();
        }
        if let Some(events) = batch_events {
            events.raise();
        }
        if active
            && emit_win_events_unlocked(
                self.hwnd,
                &self.win_events,
                changes,
                queued.motion,
                crate::time::now(),
            )
        {
            (self.wake)();
        }
    }
}