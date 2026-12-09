//! Native display-paced presentation thread (`ThreadedPresenter`).
//!
//! Consumes versioned [`ScenePatch`] messages over a strictly bounded queue, coalesces only
//! contiguous property-only patches under backpressure, triggers ordered full-snapshot recovery on
//! structural overflow, emits one frame per consecutive drained patch burst, publishes O(1)
//! `Arc<PresentedFrame>` ring deltas and structural-only `Arc<TargetRegistry>` swaps, guards
//! against worker-thread unwinds via a RAII exit guard, sleeps via `Condvar::wait` with zero idle
//! wakeups when settled, and joins cleanly on [`Drop`].

use std::collections::VecDeque;
use std::io;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;

use rune_core::sync::lock_unpoisoned;
use rune_core::time::{Instant, now};

use super::engine::PresenterEngine;
use super::feedback::{MAX_RELEASED_FENCES, PresenterFeedback, ReleasedFenceQueue};
use super::frame::{
    FrameStatus, FrameTiming, PresentCadenceStats, PresentedFrame, PresenterConfig,
};
use super::geom::PresentRect;
use super::hit::PresentedFrameRing;
use super::machine::PresentState;
use super::patch::{ScenePatch, SceneSnapshot};
use super::query::{HitOutcome, HitQuery, HitRejectReason, HitTimestampTrust};
use super::registry::TargetRegistry;
use super::types::{DeviceGeneration, FrameId, ResourceFence, SurfaceGeneration};

/// Hard ceiling on queued non-patch control commands so stalled observers cannot grow memory
/// without bound. Critical recovery (`Snapshot`, `SurfaceChanged`, `DeviceLost`) and `Sync`
/// remain accepted via coalescing or evicting obsolete advisory commands.
const MAX_CONTROL_COMMANDS: usize = 1024;

/// Callback notified on the presenter thread (with zero internal locks held) for each emitted frame.
pub type FrameObserver = Box<dyn FnMut(&PresentedFrame) + Send + 'static>;

/// Error returned when submitting a command to [`ThreadedPresenter`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SubmitError {
    /// Bounded incremental patch queue filled with non-coalesceable structural updates.
    ///
    /// Queued incremental patches were discarded and the presenter entered `NeedsSnapshot`; send
    /// an authoritative [`SceneSnapshot`] via [`ThreadedPresenter::submit_snapshot`] to recover.
    ChannelFullNeedsSnapshot,
    /// Presenter thread has already shut down (or exited after a callback panic).
    Disconnected,
}

/// Pacing strategy for [`ThreadedPresenter`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThreadedPacing {
    /// Autonomous display-paced ticks anchored to monotonic `epoch` (`rune_core::time::now()`).
    DisplayClock { epoch: Instant },
    /// Deterministic externally stepped ticks via [`ThreadedPresenter::advance_to`]; never
    /// wakes on wall-clock timeouts.
    Manual,
}

pub(super) enum Command {
    Snapshot {
        snapshot: SceneSnapshot,
        now_s: f64,
    },
    Patch {
        patch: ScenePatch,
        now_s: f64,
    },
    Overflow,
    AdvanceTo {
        now_s: f64,
    },
    SurfaceChanged {
        surface_gen: SurfaceGeneration,
    },
    DeviceLost {
        device_gen: DeviceGeneration,
    },
    ConfirmPresented {
        frame_id: FrameId,
        actual_present_s: f64,
    },
    MarkDiscarded {
        frame_id: FrameId,
    },
    SetTargetPresent {
        frame_id: FrameId,
        target_present_s: f64,
    },
    RetireGpuFrame {
        frame_id: FrameId,
    },
    RecordGpuMs {
        gpu_ms: f64,
    },
    Sync {
        ticket: u64,
    },
}

impl Command {
    fn is_evictable_control(&self) -> bool {
        matches!(
            self,
            Self::ConfirmPresented { .. }
                | Self::SetTargetPresent { .. }
                | Self::RecordGpuMs { .. }
                | Self::RetireGpuFrame { .. }
        )
    }
}

pub(super) struct InboxState {
    pub(super) queue: VecDeque<Command>,
    pub(super) pending_patches: usize,
    channel_capacity: usize,
    pub(super) shutdown: bool,
    next_sync_ticket: u64,
}

pub(super) struct Inbox {
    pub(super) state: Mutex<InboxState>,
    pub(super) wake: Condvar,
}

pub(super) struct PublishedState {
    pub(super) state: PresentState,
    pub(super) history: PresentedFrameRing,
    pub(super) targets: Arc<TargetRegistry>,
    pub(super) targets_gen: u64,
    pub(super) stats: PresentCadenceStats,
    pub(super) feedback: VecDeque<PresenterFeedback>,
    pub(super) released_fences: ReleasedFenceQueue,
    pub(super) active_fences: usize,
    pub(super) worker_wakeups: u64,
    pub(super) sync_done: u64,
    pub(super) stopped: bool,
}

pub(super) struct Published {
    pub(super) state: Mutex<PublishedState>,
    pub(super) changed: Condvar,
}

/// Native dedicated-thread presenter running identical state transitions to
/// [`crate::InlinePresenter`] so animations and clamped scroll momentum stay live
/// through app-thread stalls.
pub struct ThreadedPresenter {
    inbox: Arc<Inbox>,
    published: Arc<Published>,
    pacing: ThreadedPacing,
    config: PresenterConfig,
    thread: Option<JoinHandle<()>>,
}

impl core::fmt::Debug for ThreadedPresenter {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("ThreadedPresenter")
            .field("pacing", &self.pacing)
            .field("config", &self.config)
            .field("running", &self.thread.is_some())
            .finish()
    }
}

impl ThreadedPresenter {
    /// Spawns a display-paced presenter thread anchored at `rune_core::time::now()`.
    pub fn spawn(
        config: PresenterConfig,
        viewport: PresentRect,
        dpi_scale: f32,
    ) -> io::Result<Self> {
        Self::spawn_with(
            config,
            viewport,
            dpi_scale,
            ThreadedPacing::DisplayClock { epoch: now() },
            None,
        )
    }

    /// Spawns a presenter thread with an explicit [`ThreadedPacing`] mode and optional
    /// per-frame observer callback.
    pub fn spawn_with(
        config: PresenterConfig,
        viewport: PresentRect,
        dpi_scale: f32,
        pacing: ThreadedPacing,
        on_frame: Option<FrameObserver>,
    ) -> io::Result<Self> {
        let cap = config.channel_capacity.max(1);
        let inbox = Arc::new(Inbox {
            state: Mutex::new(InboxState {
                queue: VecDeque::with_capacity(cap.min(256)),
                pending_patches: 0,
                channel_capacity: cap,
                shutdown: false,
                next_sync_ticket: 0,
            }),
            wake: Condvar::new(),
        });
        let published = Arc::new(Published {
            state: Mutex::new(PublishedState {
                state: PresentState::Uninitialized,
                history: PresentedFrameRing::new(
                    config.safe_history_capacity(),
                    config.safe_max_extrapolation_s(),
                    config.safe_max_confirm_lag_s(),
                    false,
                ),
                targets: Arc::new(TargetRegistry::default()),
                targets_gen: 0,
                stats: PresentCadenceStats::default(),
                feedback: VecDeque::new(),
                released_fences: ReleasedFenceQueue::default(),
                active_fences: 0,
                worker_wakeups: 0,
                sync_done: 0,
                stopped: false,
            }),
            changed: Condvar::new(),
        });

        let inbox_w = Arc::clone(&inbox);
        let pub_w = Arc::clone(&published);
        let measure_cpu = matches!(pacing, ThreadedPacing::DisplayClock { .. });

        let thread = std::thread::Builder::new()
            .name("rune present-scene".into())
            .spawn(move || {
                let mut engine = PresenterEngine::new(config, viewport, dpi_scale, measure_cpu);
                engine.enable_ring_deltas();
                super::worker::run_worker(engine, pacing, &inbox_w, &pub_w, on_frame);
            })?;

        Ok(Self {
            inbox,
            published,
            pacing,
            config,
            thread: Some(thread),
        })
    }

    #[inline]
    pub fn config(&self) -> PresenterConfig {
        self.config
    }

    #[inline]
    pub fn pacing(&self) -> ThreadedPacing {
        self.pacing
    }

    /// Current elapsed seconds relative to `DisplayClock`'s epoch (or `0.0` in `Manual` mode).
    pub fn now_s(&self) -> f64 {
        match self.pacing {
            ThreadedPacing::DisplayClock { epoch } => {
                now().saturating_duration_since(epoch).as_secs_f64()
            }
            ThreadedPacing::Manual => 0.0,
        }
    }

    /// Submits a full authoritative [`SceneSnapshot`], superseding earlier queued snapshots,
    /// incremental patches, overflow markers, and pending `AdvanceTo` steps.
    pub fn submit_snapshot(&self, snapshot: SceneSnapshot, now_s: f64) -> Result<(), SubmitError> {
        let mut guard = lock_unpoisoned(&self.inbox.state);
        if guard.shutdown {
            return Err(SubmitError::Disconnected);
        }
        guard.queue.retain(|cmd| {
            !matches!(
                cmd,
                Command::Snapshot { .. }
                    | Command::Patch { .. }
                    | Command::Overflow
                    | Command::AdvanceTo { .. }
            )
        });
        guard.pending_patches = 0;
        guard.queue.push_back(Command::Snapshot { snapshot, now_s });
        self.inbox.wake.notify_one();
        Ok(())
    }

    /// Submits an incremental [`ScenePatch`] over the bounded channel.
    ///
    /// When the queue is full, contiguous property-only patches coalesce into the tail patch.
    /// Structural deltas are NEVER dropped silently: if the queue cannot fit a non-coalesceable
    /// patch, queued incremental patches are cleared, an in-order overflow barrier is appended,
    /// and [`SubmitError::ChannelFullNeedsSnapshot`] is returned.
    pub fn submit_patch(&self, patch: ScenePatch, now_s: f64) -> Result<(), SubmitError> {
        let mut guard = lock_unpoisoned(&self.inbox.state);
        if guard.shutdown {
            return Err(SubmitError::Disconnected);
        }
        if guard.pending_patches >= guard.channel_capacity {
            let coalesced = match guard.queue.back_mut() {
                Some(Command::Patch {
                    patch: tail,
                    now_s: tail_t,
                }) => {
                    if tail.try_coalesce_property_only(patch).is_ok() {
                        *tail_t = now_s;
                        true
                    } else {
                        false
                    }
                }
                _ => false,
            };
            if coalesced {
                self.inbox.wake.notify_one();
                return Ok(());
            }
            guard
                .queue
                .retain(|cmd| !matches!(cmd, Command::Patch { .. }));
            guard.pending_patches = 0;
            if !matches!(guard.queue.back(), Some(Command::Overflow)) {
                guard.queue.push_back(Command::Overflow);
            }
            self.inbox.wake.notify_one();
            return Err(SubmitError::ChannelFullNeedsSnapshot);
        }
        guard.pending_patches += 1;
        guard.queue.push_back(Command::Patch { patch, now_s });
        self.inbox.wake.notify_one();
        Ok(())
    }

    /// Advances scheduled ticks up to `now_s` on the presenter thread (primarily for deterministic
    /// [`ThreadedPacing::Manual`] equivalence checks). Consecutive calls coalesce to `max(now_s)`.
    pub fn advance_to(&self, now_s: f64) -> Result<(), SubmitError> {
        let mut guard = lock_unpoisoned(&self.inbox.state);
        if guard.shutdown {
            return Err(SubmitError::Disconnected);
        }
        if let Some(Command::AdvanceTo { now_s: prev }) = guard.queue.back_mut() {
            if now_s.is_finite() {
                *prev = prev.max(now_s);
            }
            self.inbox.wake.notify_one();
            return Ok(());
        }
        push_bounded_control(&mut guard.queue, Command::AdvanceTo { now_s });
        self.inbox.wake.notify_one();
        Ok(())
    }

    pub fn notify_surface_changed(
        &self,
        surface_gen: SurfaceGeneration,
    ) -> Result<(), SubmitError> {
        let mut guard = lock_unpoisoned(&self.inbox.state);
        if guard.shutdown {
            return Err(SubmitError::Disconnected);
        }
        for cmd in guard.queue.iter_mut().rev() {
            if let Command::SurfaceChanged { surface_gen: prev } = cmd {
                *prev = (*prev).max(surface_gen);
                self.inbox.wake.notify_one();
                return Ok(());
            }
        }
        guard
            .queue
            .push_back(Command::SurfaceChanged { surface_gen });
        self.inbox.wake.notify_one();
        Ok(())
    }

    pub fn notify_device_lost(&self, device_gen: DeviceGeneration) -> Result<(), SubmitError> {
        let mut guard = lock_unpoisoned(&self.inbox.state);
        if guard.shutdown {
            return Err(SubmitError::Disconnected);
        }
        for cmd in guard.queue.iter_mut().rev() {
            if let Command::DeviceLost { device_gen: prev } = cmd {
                *prev = (*prev).max(device_gen);
                self.inbox.wake.notify_one();
                return Ok(());
            }
        }
        guard.queue.push_back(Command::DeviceLost { device_gen });
        self.inbox.wake.notify_one();
        Ok(())
    }

    pub fn set_frame_target_present(
        &self,
        frame_id: FrameId,
        target_present_s: f64,
    ) -> Result<(), SubmitError> {
        self.push_control(Command::SetTargetPresent {
            frame_id,
            target_present_s,
        })
    }

    /// Opt-in bridge stamping `frame_id`'s predicted scanout target from
    /// [`crate::timing::encoded::FrameEncoded::presents_at`], deriving `epoch` from `DisplayClock`.
    pub fn record_frame_encoded_target(
        &self,
        frame_id: FrameId,
        encoded: &crate::timing::encoded::FrameEncoded,
    ) -> Result<bool, SubmitError> {
        let ThreadedPacing::DisplayClock { epoch } = self.pacing else {
            return Ok(false);
        };
        let Some(target) = encoded.presents_at() else {
            return Ok(false);
        };
        let target_s = target.saturating_duration_since(epoch).as_secs_f64();
        self.set_frame_target_present(frame_id, target_s)?;
        Ok(true)
    }

    pub fn confirm_presented(
        &self,
        frame_id: FrameId,
        actual_present_s: f64,
    ) -> Result<(), SubmitError> {
        self.push_control(Command::ConfirmPresented {
            frame_id,
            actual_present_s,
        })
    }

    pub fn mark_discarded(&self, frame_id: FrameId) -> Result<(), SubmitError> {
        self.push_control(Command::MarkDiscarded { frame_id })
    }

    /// Explicitly retires GPU in-flight resource fences for all frames `<= frame_id`.
    pub fn retire_gpu_frame(&self, frame_id: FrameId) -> Result<(), SubmitError> {
        self.push_control(Command::RetireGpuFrame { frame_id })
    }

    /// Records a host-reported GPU execution duration in milliseconds.
    pub fn record_gpu_ms(&self, gpu_ms: f64) -> Result<(), SubmitError> {
        self.push_control(Command::RecordGpuMs { gpu_ms })
    }

    /// Opt-in bridge ingesting [`crate::timing::presented::FramePresented`] feedback using `DisplayClock`'s epoch.
    ///
    /// Leaves the frame [`FrameStatus::Submitted`] when `presented.presented_at()` is `None`
    /// (does NOT auto-discard, since DXGI can omit overwritten timestamps on displayed frames).
    /// Returns `Ok(false)` on `Manual` pacing or absent timestamps.
    pub fn record_platform_present(
        &self,
        frame_id: FrameId,
        presented: &crate::timing::presented::FramePresented,
    ) -> Result<bool, SubmitError> {
        let ThreadedPacing::DisplayClock { epoch } = self.pacing else {
            return Ok(false);
        };
        self.record_platform_present_with_epoch(frame_id, presented, epoch)
    }

    /// Variant of [`Self::record_platform_present`] taking an explicit monotonic `epoch` (useful
    /// when pacing with [`ThreadedPacing::Manual`]).
    pub fn record_platform_present_with_epoch(
        &self,
        frame_id: FrameId,
        presented: &crate::timing::presented::FramePresented,
        epoch: Instant,
    ) -> Result<bool, SubmitError> {
        match presented.presented_at() {
            Some(actual) => {
                let actual_s = actual.saturating_duration_since(epoch).as_secs_f64();
                self.confirm_presented(frame_id, actual_s)?;
                Ok(true)
            }
            None => Ok(false),
        }
    }

    /// Blocks until the presenter thread finishes processing all commands submitted before this
    /// call (including any `FrameObserver` callbacks). Returns `false` if shut down or if the
    /// worker thread terminated unexpectedly.
    pub fn sync(&self) -> bool {
        let ticket = {
            let mut guard = lock_unpoisoned(&self.inbox.state);
            if guard.shutdown {
                return false;
            }
            guard.next_sync_ticket = guard.next_sync_ticket.saturating_add(1);
            let t = guard.next_sync_ticket;
            guard.queue.push_back(Command::Sync { ticket: t });
            self.inbox.wake.notify_one();
            t
        };

        let mut pub_guard = lock_unpoisoned(&self.published.state);
        while pub_guard.sync_done < ticket && !pub_guard.stopped {
            pub_guard = match self.published.changed.wait(pub_guard) {
                Ok(g) => g,
                Err(poisoned) => poisoned.into_inner(),
            };
        }
        pub_guard.sync_done >= ticket
    }

    /// Resolves a pointer query immediately against the published bounded history ring without
    /// waiting for the presenter thread's next tick.
    pub fn hit_test(&self, query: &HitQuery) -> HitOutcome {
        let guard = lock_unpoisoned(&self.published.state);
        guard.history.hit_test(query, &guard.targets)
    }

    pub(crate) fn select_frame_for_query(
        &self,
        query: &HitQuery,
    ) -> Result<(Arc<PresentedFrame>, HitTimestampTrust, Arc<TargetRegistry>), HitRejectReason>
    {
        let guard = lock_unpoisoned(&self.published.state);
        let (frame, trust) = guard.history.select_frame_for_query(query)?;
        Ok((frame, trust, Arc::clone(&guard.targets)))
    }

    pub fn state(&self) -> PresentState {
        let guard = lock_unpoisoned(&self.published.state);
        guard.state
    }

    pub fn is_idle(&self) -> bool {
        self.state().is_idle()
    }

    /// Zero-copy `Arc` handle to the latest published frame.
    pub fn latest_frame(&self) -> Option<Arc<PresentedFrame>> {
        let guard = lock_unpoisoned(&self.published.state);
        guard.history.latest().cloned()
    }

    pub fn frame_status(&self, frame_id: FrameId) -> Option<FrameStatus> {
        let guard = lock_unpoisoned(&self.published.state);
        guard.history.status_of(frame_id)
    }

    pub fn frame_timing(&self, frame_id: FrameId) -> Option<FrameTiming> {
        let guard = lock_unpoisoned(&self.published.state);
        guard.history.timing_of(frame_id)
    }

    /// Returns owned snapshots of all retained frames materialized with their current status/timing.
    pub fn recent_frames(&self) -> Vec<PresentedFrame> {
        let guard = lock_unpoisoned(&self.published.state);
        guard.history.materialize_all()
    }

    pub fn stats(&self) -> PresentCadenceStats {
        let guard = lock_unpoisoned(&self.published.state);
        guard.stats.clone()
    }

    /// Number of non-spurious work/timer wakeups executed by the presenter thread.
    /// Remains constant while [`PresentState::Idle`].
    pub fn worker_wakeups(&self) -> u64 {
        let guard = lock_unpoisoned(&self.published.state);
        guard.worker_wakeups
    }

    pub fn active_fence_count(&self) -> usize {
        let guard = lock_unpoisoned(&self.published.state);
        guard.active_fences
    }

    pub fn drain_feedback(&self) -> Vec<PresenterFeedback> {
        let mut guard = lock_unpoisoned(&self.published.state);
        let mut out: Vec<PresenterFeedback> = guard.feedback.drain(..).collect();
        if guard.feedback.capacity() > 256 {
            guard.feedback.shrink_to(64);
        }
        let fences = guard.released_fences.drain_all(|_| true);
        if !fences.is_empty() {
            out.push(PresenterFeedback::ResourcesReleased { fences });
        }
        out
    }

    /// `true` when un-drained released GPU resource fences spilled past `4,096` into overflow.
    pub fn has_fence_backpressure(&self) -> bool {
        let guard = lock_unpoisoned(&self.published.state);
        guard.released_fences.has_backpressure()
    }

    /// Number of pending released GPU resource fence tokens across primary and overflow buffers.
    pub fn pending_released_fence_count(&self) -> usize {
        let guard = lock_unpoisoned(&self.published.state);
        guard.released_fences.pending_len()
    }

    /// Drains all unpinned released resource fences losslessly (primary + overflow).
    pub fn drain_released_fences(&self) -> Vec<ResourceFence> {
        let mut guard = lock_unpoisoned(&self.published.state);
        guard.released_fences.drain_all(|_| true)
    }

    /// Drains up to `max_count` unpinned released resource fences without discarding the rest.
    pub fn drain_released_fences_batch(&self, max_count: usize) -> Vec<ResourceFence> {
        let mut guard = lock_unpoisoned(&self.published.state);
        guard
            .released_fences
            .drain_batch(max_count, |_| true, MAX_RELEASED_FENCES)
    }

    /// Signals shutdown, releases all resource fences, and joins the presenter thread cleanly.
    pub fn shutdown(&mut self) {
        {
            let mut guard = lock_unpoisoned(&self.inbox.state);
            guard.shutdown = true;
            self.inbox.wake.notify_all();
        }
        if let Some(handle) = self.thread.take() {
            handle.join().ok();
        }
    }

    fn push_control(&self, cmd: Command) -> Result<(), SubmitError> {
        let mut guard = lock_unpoisoned(&self.inbox.state);
        if guard.shutdown {
            return Err(SubmitError::Disconnected);
        }
        push_bounded_control(&mut guard.queue, cmd);
        self.inbox.wake.notify_one();
        Ok(())
    }
}

impl Drop for ThreadedPresenter {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn push_bounded_control(queue: &mut VecDeque<Command>, cmd: Command) {
    let control_count = queue
        .iter()
        .filter(|c| !matches!(c, Command::Patch { .. }))
        .count();
    if control_count >= MAX_CONTROL_COMMANDS {
        if let Some(pos) = queue.iter().position(Command::is_evictable_control) {
            queue.remove(pos);
        } else if cmd.is_evictable_control() {
            return;
        }
    }
    queue.push_back(cmd);
}
