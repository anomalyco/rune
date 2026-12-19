//! Multi-threaded-apartment (MTA) [`WorkerTarget`] executing Windows UI Automation commits,
//! `QueuedEvents::raise_until()`, and root `NotifyWinEvent` broadcasts on the lazy `"rune-a11y"`
//! worker strictly outside [`SharedState::state`].

#![forbid(unsafe_code)]

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use rune_a11y::windows::{CommitHandle, QueuedEvents};
use rune_runtime::a11y::batch::A11yCommitBatch;

use super::super::worker::{QueuedBatch, UrgentA11yOp, WorkerTarget};
use super::{HostFocus, RootWinEventState, SharedState, emit_win_events_unlocked};
use crate::a11y::tree::{Changes, TreeCommitTarget};

struct WinCommit<'a> {
    handle: &'a mut CommitHandle,
    events: Option<QueuedEvents>,
    promoted: bool,
}

impl TreeCommitTarget for WinCommit<'_> {
    fn commit_full(
        &mut self,
        shared: &mut rune_a11y::SharedA11yTree,
        apply_reset: &mut dyn FnMut(&mut rune_a11y::A11yTree),
        apply_diff: &mut dyn FnMut(&mut rune_a11y::A11yTree, &mut dyn rune_a11y::BridgeChangeHandler),
    ) {
        let (events, promoted) = self
            .handle
            .commit_shared_full(shared, apply_reset, apply_diff);
        self.events = events;
        self.promoted |= promoted;
    }

    fn commit_delta(
        &mut self,
        shared: &mut rune_a11y::SharedA11yTree,
        apply: &mut dyn FnMut(&mut rune_a11y::A11yTree, &mut dyn rune_a11y::BridgeChangeHandler),
    ) {
        self.events = self.handle.commit_shared_delta(shared, apply);
    }
}

/// MTA worker target executing Windows UIA commits, `QueuedEvents::raise_until()`, and
/// `NotifyWinEvent` off the UI thread without holding `SharedState::state` across tree commits.
pub(crate) struct WinWorkerTarget {
    pub(super) hwnd: isize,
    pub(super) shared: Arc<SharedState>,
    pub(super) win_events: Arc<Mutex<RootWinEventState>>,
    pub(super) tree: rune_a11y::SharedA11yTree,
    pub(super) wake: crate::Waker,
    pub(super) applied_focus_seq: u64,
}

impl WinWorkerTarget {
    fn apply_host_focus_seq(&mut self, focused: bool, seq: u64) -> Option<QueuedEvents> {
        if seq <= self.applied_focus_seq {
            return None;
        }
        self.applied_focus_seq = seq;
        let handle = {
            let mut s = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
            let next = HostFocus::from_bool(focused);
            if s.focus == next {
                return None;
            }
            s.focus = next;
            if s.adapter.set_inactive_window_focus_state(focused) {
                return None;
            }
            s.adapter.take_commit_handle()?
        };
        // `SharedState::state` is released before acquiring `SharedA11yTree::write()`.
        handle.update_window_focus_state(focused)
    }
}

impl WorkerTarget for WinWorkerTarget {
    type ThreadGuard = Option<crate::platform::win32::win_com::ComGuard>;

    fn enter_thread(&self) -> Self::ThreadGuard {
        crate::platform::win32::win_com::ComGuard::enter_mta().ok()
    }

    fn apply_urgent(&mut self, op: UrgentA11yOp, shutting_down: &AtomicBool) {
        match op {
            UrgentA11yOp::HostFocus { focused, seq } => {
                if let Some(events) = self.apply_host_focus_seq(focused, seq) {
                    events.raise_until(shutting_down);
                }
            }
            UrgentA11yOp::FocusOnly { focus } => {
                self.apply_batch(
                    QueuedBatch {
                        batch: A11yCommitBatch::FocusOnly { focus },
                        host_focus: None,
                        motion: false,
                    },
                    shutting_down,
                );
            }
            UrgentA11yOp::AnnounceOnly {
                focus,
                pass,
                print,
                announcer,
            } => {
                self.apply_batch(
                    QueuedBatch {
                        batch: A11yCommitBatch::AnnounceOnly {
                            focus,
                            pass,
                            print,
                            announcer,
                        },
                        host_focus: None,
                        motion: false,
                    },
                    shutting_down,
                );
            }
            UrgentA11yOp::FlushWinEvents { now } => {
                if !shutting_down.load(Ordering::Acquire) {
                    let _ = emit_win_events_unlocked(
                        self.hwnd,
                        &self.win_events,
                        Changes::default(),
                        false,
                        now,
                        Some(shutting_down),
                    );
                }
            }
            UrgentA11yOp::NotifyStructure { now } => {
                if !shutting_down.load(Ordering::Acquire)
                    && emit_win_events_unlocked(
                        self.hwnd,
                        &self.win_events,
                        Changes {
                            structure: true,
                            moved: false,
                        },
                        false,
                        now,
                        Some(shutting_down),
                    )
                    && !shutting_down.load(Ordering::Acquire)
                {
                    (self.wake)();
                }
            }
        }
    }

    fn apply_batch(&mut self, mut queued: QueuedBatch, shutting_down: &AtomicBool) {
        // Expand deferred `Role::TextRun` payloads strictly before acquiring any lock.
        queued.batch.expand_deferred();
        let focus_events = queued
            .host_focus
            .and_then(|(focused, seq)| self.apply_host_focus_seq(focused, seq));
        let handle = {
            let s = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
            s.adapter.take_commit_handle()
        };
        // `SharedState::state` is dropped before running the tree transaction so `WM_GETOBJECT`
        // on the UI thread never blocks behind a worker commit.
        let (batch_events, changes, active, needs_reconcile) =
            if let Some(mut handle) = handle.filter(|h| !h.is_dormant()) {
                let mut commit = WinCommit {
                    handle: &mut handle,
                    events: None,
                    promoted: false,
                };
                let outcome = queued
                    .batch
                    .commit_to_target(&mut self.tree, &mut commit, None);
                let (events, promoted) = (commit.events, commit.promoted);
                if promoted {
                    let mut s = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
                    s.adapter.finish_placeholder_promotion(&handle);
                }
                drop(handle);
                (
                    events,
                    outcome.changes,
                    true,
                    !outcome.committed_deferred_ids.is_empty(),
                )
            } else {
                (None, Changes::default(), false, false)
            };
        if shutting_down.load(Ordering::Acquire) {
            return;
        }
        // All Rust locks (`SharedState::state` and `SharedA11yTree`) are dropped before UIA FFI.
        if let Some(events) = focus_events {
            events.raise_until(shutting_down);
        }
        if let Some(events) = batch_events {
            events.raise_until(shutting_down);
        }
        let armed_win_event = active
            && !shutting_down.load(Ordering::Acquire)
            && emit_win_events_unlocked(
                self.hwnd,
                &self.win_events,
                changes,
                queued.motion,
                crate::time::now(),
                Some(shutting_down),
            );
        if (armed_win_event || needs_reconcile) && !shutting_down.load(Ordering::Acquire) {
            (self.wake)();
        }
    }
}
