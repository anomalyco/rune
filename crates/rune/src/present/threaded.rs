//! Native display-paced presentation thread (`ThreadedPresenter`).
//!
//! Consumes versioned [`ScenePatch`] messages over a strictly bounded queue, coalesces only
//! contiguous property-only patches under backpressure, triggers full-snapshot recovery on
//! structural overflow, executes the exact same [`PresenterEngine`] / `step_present` transitions
//! as [`crate::present::InlinePresenter`], sleeps via `Condvar::wait` with zero idle wakeups
//! when settled, and joins cleanly on [`Drop`].

use std::collections::VecDeque;
use std::io;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use crate::sync::lock_unpoisoned;
use crate::time::{Instant, now};

use super::engine::{PresenterEngine, PresenterFeedback};
use super::frame::{PresentCadenceStats, PresentedFrame, PresenterConfig};
use super::hit::{HitOutcome, HitQuery, PresentedFrameRing};
use super::machine::PresentState;
use super::patch::{ScenePatch, SceneSnapshot};
use super::registry::TargetRegistry;
use super::geom::PresentRect;
use super::types::{DeviceGeneration, FrameId, ResourceFence, SurfaceGeneration};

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
    /// Presenter thread has already shut down.
    Disconnected,
}

/// Pacing strategy for [`ThreadedPresenter`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThreadedPacing {
    /// Autonomous display-paced ticks anchored to monotonic `epoch` (`crate::time::now()`).
    DisplayClock { epoch: Instant },
    /// Deterministic externally stepped ticks via [`ThreadedPresenter::advance_to`]; never
    /// wakes on wall-clock timeouts.
    Manual,
}

enum Command {
    Snapshot { snapshot: SceneSnapshot, now_s: f64 },
    Patch { patch: ScenePatch, now_s: f64 },
    Overflow,
    AdvanceTo { now_s: f64 },
    SurfaceChanged { surface_gen: SurfaceGeneration },
    DeviceLost { device_gen: DeviceGeneration },
    ConfirmPresented { frame_id: FrameId, actual_present_s: f64 },
    MarkDiscarded { frame_id: FrameId },
    Sync { ticket: u64 },
}

struct InboxState {
    queue: VecDeque<Command>,
    pending_patches: usize,
    channel_capacity: usize,
    shutdown: bool,
    next_sync_ticket: u64,
}

struct Inbox {
    state: Mutex<InboxState>,
    wake: Condvar,
}

struct PublishedState {
    state: PresentState,
    history: PresentedFrameRing,
    targets: TargetRegistry,
    stats: PresentCadenceStats,
    feedback: VecDeque<PresenterFeedback>,
    released_fences: Vec<ResourceFence>,
    active_fences: usize,
    worker_wakeups: u64,
    sync_done: u64,
    stopped: bool,
}

struct Published {
    state: Mutex<PublishedState>,
    changed: Condvar,
}

/// Native dedicated-thread presenter running identical state transitions to
/// [`crate::present::InlinePresenter`] so animations and clamped scroll momentum stay live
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
    /// Spawns a display-paced presenter thread anchored at `crate::time::now()`.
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
                    false,
                ),
                targets: TargetRegistry::default(),
                stats: PresentCadenceStats::default(),
                feedback: VecDeque::new(),
                released_fences: Vec::new(),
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
                let engine = PresenterEngine::new(config, viewport, dpi_scale, measure_cpu);
                run_worker(engine, pacing, &inbox_w, &pub_w, on_frame);
            })?;

        Ok(Self { inbox, published, pacing, config, thread: Some(thread) })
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

    /// Submits a full authoritative [`SceneSnapshot`]. Control commands bypass incremental patch
    /// backpressure so recovery snapshots never deadlock against a full queue.
    pub fn submit_snapshot(&self, snapshot: SceneSnapshot, now_s: f64) -> Result<(), SubmitError> {
        let mut guard = lock_unpoisoned(&self.inbox.state);
        if guard.shutdown {
            return Err(SubmitError::Disconnected);
        }
        // Discard stale incremental patches and overflow markers ahead of full recovery.
        guard.queue.retain(|cmd| !matches!(cmd, Command::Patch { .. } | Command::Overflow));
        guard.pending_patches = 0;
        guard.queue.push_back(Command::Snapshot { snapshot, now_s });
        self.inbox.wake.notify_one();
        Ok(())
    }

    /// Submits an incremental [`ScenePatch`] over the bounded channel.
    ///
    /// When the queue is full, contiguous property-only patches coalesce into the tail patch.
    /// Structural deltas are NEVER dropped silently: if the queue cannot fit a non-coalesceable
    /// patch, queued incremental patches are cleared, `NeedsSnapshot` is signaled, and
    /// [`SubmitError::ChannelFullNeedsSnapshot`] is returned.
    pub fn submit_patch(&self, patch: ScenePatch, now_s: f64) -> Result<(), SubmitError> {
        let mut guard = lock_unpoisoned(&self.inbox.state);
        if guard.shutdown {
            return Err(SubmitError::Disconnected);
        }
        if guard.pending_patches >= guard.channel_capacity {
            let coalesced = match guard.queue.back_mut() {
                Some(Command::Patch { patch: tail, now_s: tail_t }) => {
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
            guard.queue.retain(|cmd| !matches!(cmd, Command::Patch { .. }));
            guard.pending_patches = 0;
            guard.queue.push_back(Command::Overflow);
            self.inbox.wake.notify_one();
            return Err(SubmitError::ChannelFullNeedsSnapshot);
        }
        guard.pending_patches += 1;
        guard.queue.push_back(Command::Patch { patch, now_s });
        self.inbox.wake.notify_one();
        Ok(())
    }

    /// Advances scheduled ticks up to `now_s` on the presenter thread (primarily for deterministic
    /// [`ThreadedPacing::Manual`] equivalence checks).
    pub fn advance_to(&self, now_s: f64) -> Result<(), SubmitError> {
        self.push_control(Command::AdvanceTo { now_s })
    }

    pub fn notify_surface_changed(
        &self,
        surface_gen: SurfaceGeneration,
    ) -> Result<(), SubmitError> {
        self.push_control(Command::SurfaceChanged { surface_gen })
    }

    pub fn notify_device_lost(&self, device_gen: DeviceGeneration) -> Result<(), SubmitError> {
        self.push_control(Command::DeviceLost { device_gen })
    }

    pub fn confirm_presented(
        &self,
        frame_id: FrameId,
        actual_present_s: f64,
    ) -> Result<(), SubmitError> {
        self.push_control(Command::ConfirmPresented { frame_id, actual_present_s })
    }

    pub fn mark_discarded(&self, frame_id: FrameId) -> Result<(), SubmitError> {
        self.push_control(Command::MarkDiscarded { frame_id })
    }

    /// Opt-in bridge ingesting [`crate::FramePresented`] feedback relative to monotonic `epoch`.
    pub fn record_platform_present(
        &self,
        frame_id: FrameId,
        presented: &crate::FramePresented,
        epoch: Instant,
    ) -> Result<(), SubmitError> {
        match presented.presented_at() {
            Some(actual) => {
                let actual_s = actual.saturating_duration_since(epoch).as_secs_f64();
                self.confirm_presented(frame_id, actual_s)
            }
            None => self.mark_discarded(frame_id),
        }
    }

    /// Blocks until the presenter thread finishes processing all commands submitted before this
    /// call (including any `FrameObserver` callbacks). Returns `false` if already shut down.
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
        !pub_guard.stopped || pub_guard.sync_done >= ticket
    }

    /// Resolves a pointer query immediately against the published bounded history ring without
    /// waiting for the presenter thread's next tick.
    pub fn hit_test(&self, query: &HitQuery) -> HitOutcome {
        let guard = lock_unpoisoned(&self.published.state);
        guard.history.hit_test(query, &guard.targets)
    }

    pub fn state(&self) -> PresentState {
        let guard = lock_unpoisoned(&self.published.state);
        guard.state
    }

    pub fn is_idle(&self) -> bool {
        self.state().is_idle()
    }

    pub fn latest_frame(&self) -> Option<PresentedFrame> {
        let guard = lock_unpoisoned(&self.published.state);
        guard.history.latest().cloned()
    }

    pub fn recent_frames(&self) -> Vec<PresentedFrame> {
        let guard = lock_unpoisoned(&self.published.state);
        guard.history.iter().cloned().collect()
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
        if !guard.released_fences.is_empty() {
            let mut fences = core::mem::take(&mut guard.released_fences);
            fences.sort_unstable();
            fences.dedup();
            out.push(PresenterFeedback::ResourcesReleased { fences });
        }
        out
    }

    pub fn drain_released_fences(&self) -> Vec<ResourceFence> {
        let mut guard = lock_unpoisoned(&self.published.state);
        let mut out = core::mem::take(&mut guard.released_fences);
        out.sort_unstable();
        out.dedup();
        out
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
        guard.queue.push_back(cmd);
        self.inbox.wake.notify_one();
        Ok(())
    }
}

impl Drop for ThreadedPresenter {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn run_worker(
    mut engine: PresenterEngine,
    pacing: ThreadedPacing,
    inbox: &Inbox,
    published: &Published,
    mut on_frame: Option<FrameObserver>,
) {
    let mut batch = Vec::new();
    let mut emitted_frames = Vec::new();
    let mut worker_wakeups = 0u64;

    loop {
        let (shutting_down, due_tick) = {
            let mut guard = lock_unpoisoned(&inbox.state);
            loop {
                if guard.shutdown {
                    break (true, None);
                }
                if !guard.queue.is_empty() {
                    batch.extend(guard.queue.drain(..));
                    guard.pending_patches = 0;
                    break (false, None);
                }
                match (pacing, engine.next_wake()) {
                    (ThreadedPacing::DisplayClock { epoch }, Some((attempt, due_s))) => {
                        let cur_s = now().saturating_duration_since(epoch).as_secs_f64();
                        if cur_s + 1e-6 >= due_s {
                            break (false, Some((attempt, cur_s)));
                        }
                        let wait_s = (due_s - cur_s).clamp(0.0, 1.0);
                        let (next_guard, _) =
                            match inbox.wake.wait_timeout(guard, Duration::from_secs_f64(wait_s)) {
                                Ok(pair) => pair,
                                Err(poisoned) => poisoned.into_inner(),
                            };
                        guard = next_guard;
                    }
                    // Settled / uninitialized / manual mode: sleep indefinitely (zero idle wakeups).
                    _ => {
                        guard = match inbox.wake.wait(guard) {
                            Ok(g) => g,
                            Err(poisoned) => poisoned.into_inner(),
                        };
                    }
                }
            }
        };

        if shutting_down {
            engine.shutdown();
            publish_state(&mut engine, published, worker_wakeups, None, true);
            break;
        }

        worker_wakeups = worker_wakeups.saturating_add(1);
        let mut highest_sync: Option<u64> = None;

        for cmd in batch.drain(..) {
            match cmd {
                Command::Snapshot { snapshot, now_s } => {
                    if let Some(frame) = engine.apply_snapshot(snapshot, now_s) {
                        emitted_frames.push(frame);
                    }
                }
                Command::Patch { patch, now_s } => {
                    if let Ok(Some(frame)) = engine.apply_patch(patch, now_s) {
                        emitted_frames.push(frame);
                    }
                }
                Command::Overflow => {
                    engine.handle_channel_overflow();
                }
                Command::AdvanceTo { now_s } => {
                    emitted_frames.extend(engine.advance_to(now_s));
                }
                Command::SurfaceChanged { surface_gen } => {
                    engine.notify_surface_changed(surface_gen);
                }
                Command::DeviceLost { device_gen } => {
                    engine.notify_device_lost(device_gen);
                }
                Command::ConfirmPresented { frame_id, actual_present_s } => {
                    let _ = engine.confirm_presented(frame_id, actual_present_s);
                }
                Command::MarkDiscarded { frame_id } => {
                    let _ = engine.mark_discarded(frame_id);
                }
                Command::Sync { ticket } => {
                    highest_sync = Some(highest_sync.map_or(ticket, |prev| prev.max(ticket)));
                }
            }
        }

        if let Some((attempt, tick_s)) = due_tick
            && let Some(frame) = engine.tick(attempt, tick_s)
        {
            emitted_frames.push(frame);
        }

        // Notify observer callbacks with ZERO internal mutexes held before advancing `sync_done`.
        if let Some(cb) = on_frame.as_mut() {
            for frame in &emitted_frames {
                cb(frame);
            }
        }
        emitted_frames.clear();

        publish_state(&mut engine, published, worker_wakeups, highest_sync, false);
    }
}

fn publish_state(
    engine: &mut PresenterEngine,
    published: &Published,
    worker_wakeups: u64,
    highest_sync: Option<u64>,
    stopped: bool,
) {
    let mut new_feedback = engine.drain_feedback();
    let mut new_fences = Vec::new();
    new_feedback.retain(|item| match item {
        PresenterFeedback::ResourcesReleased { fences } => {
            new_fences.extend_from_slice(fences);
            false
        }
        _ => true,
    });

    let mut guard = lock_unpoisoned(&published.state);
    guard.state = *engine.state();
    guard.history.copy_from_without_gauge(engine.history());
    guard.targets = engine.targets().clone();
    guard.stats = engine.stats().clone();
    guard.active_fences = engine.active_fence_count();
    guard.worker_wakeups = worker_wakeups;
    guard.released_fences.append(&mut new_fences);
    for item in new_feedback {
        if guard.feedback.len() >= 1024 {
            guard.feedback.pop_front();
        }
        guard.feedback.push_back(item);
    }
    if let Some(ticket) = highest_sync {
        guard.sync_done = guard.sync_done.max(ticket);
    }
    if stopped {
        guard.stopped = true;
    }
    published.changed.notify_all();
}