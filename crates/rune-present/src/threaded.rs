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
use super::feedback::{PresenterFeedback, ReleasedFenceQueue};
use super::frame::{PresentCadenceStats, PresentedFrame, PresenterConfig};
use super::geom::PresentRect;
use super::hit::PresentedFrameRing;
use super::machine::PresentState;
use super::patch::{ScenePatch, SceneSnapshot};
use super::registry::TargetRegistry;
use super::types::{DeviceGeneration, FrameId, SurfaceGeneration};

mod control;
mod query;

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
    SetHistoryCapacity {
        capacity: usize,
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
    #[inline]
    pub fn spawn_with(
        config: PresenterConfig,
        viewport: PresentRect,
        dpi_scale: f32,
        pacing: ThreadedPacing,
        on_frame: Option<FrameObserver>,
    ) -> io::Result<Self> {
        rune_core::render_used::mark_retained_layer();
        Self::spawn_with_inner(config, viewport, dpi_scale, pacing, on_frame)
    }

    /// Non-latching counterpart to [`Self::spawn_with`] for internal `PresentBridge` callers
    /// already running under an active `RETAINED_LAYER` latch.
    #[cfg(any(feature = "retained-layers", test))]
    #[inline]
    pub(crate) fn spawn_with_latched(
        config: PresenterConfig,
        viewport: PresentRect,
        dpi_scale: f32,
        pacing: ThreadedPacing,
        on_frame: Option<FrameObserver>,
    ) -> io::Result<Self> {
        debug_assert!(
            rune_core::render_used::retained_layer_used(),
            "ThreadedPresenter::spawn_with_latched called without mark_retained_layer()"
        );
        Self::spawn_with_inner(config, viewport, dpi_scale, pacing, on_frame)
    }

    fn spawn_with_inner(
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

    /// Signals shutdown, releases all resource fences, and joins the presenter thread cleanly.
    #[inline]
    pub fn shutdown(&mut self) {
        if rune_core::render_used::retained_layer_used() {
            self.shutdown_cold();
        }
    }

    #[cold]
    #[inline(never)]
    fn shutdown_cold(&mut self) {
        {
            let mut guard = lock_unpoisoned(&self.inbox.state);
            guard.shutdown = true;
            self.inbox.wake.notify_all();
        }
        if let Some(handle) = self.thread.take() {
            handle.join().ok();
        }
    }
}

impl Drop for ThreadedPresenter {
    #[inline]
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
