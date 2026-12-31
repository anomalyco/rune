//! Terminal GPU failure policy ([`GpuLossPolicy`]) and explicit first-reason latch state machine
//! ([`LatchState`], [`LatchEvent`], [`LatchEffect`], [`step`], [`GpuLossLatch`]).
//!
//! Recovery ([`GpuLossPolicy::Recover`]) remains Rune's default—mirroring Chromium's bounded GPU
//! restarts with hardware-to-software fallback. Apps whose embedded renderer owns GPU resources
//! that cannot silently migrate to a replacement device opt into [`GpuLossPolicy::Terminal`],
//! matching WebGL's permanent context loss without `preventDefault()`, WebGPU's permanent
//! `GPUDevice.lost`, Bevy's `RenderErrorPolicy::StopRendering`, and GPUI's permanent stop on
//! device loss.

use std::sync::{
    Arc, Mutex, Weak,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

use crate::machine::Effects;

#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub mod terminal;
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub use terminal::TerminalLoss;
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub mod teardown;
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub use teardown::{
    FrameTeardownEffect, FrameTeardownEvent, FrameTeardownState, should_present_after_submit,
};
mod api;

/// Maximum UTF-8 byte length stored for a latched GPU failure reason so an unbounded driver or
/// validation message cannot grow memory.
#[doc(hidden)] pub const MAX_REASON_BYTES: usize = 512;

/// How a window responds when its GPU device is lost or encounters an uncaptured GPU error
/// ([`App::gpu_loss_policy`](crate::App::gpu_loss_policy),
/// [`WindowSpec::gpu_loss_policy`](crate::WindowSpec::gpu_loss_policy)).
///
/// Defaults to [`GpuLossPolicy::Recover`]: Rune uses Chromium-style bounded recovery (retrying
/// device creation, falling back to a software adapter, then giving up while still allowing
/// reopen). Opt into [`GpuLossPolicy::Terminal`] when an embedded renderer owns device-bound
/// resources that cannot silently migrate to a replacement device: Rune records the first
/// failure permanently, stops input and rendering for that window, and never replaces its GPU
/// device (including on reopen).
///
/// # Limits
///
/// - Commands already handed to `wgpu::Queue::submit` or `wgpu::Queue::present` cannot be
///   recalled from the driver.
/// - On macOS, Rune's default native Metal backend reports losses through
///   `Device::set_device_lost_callback` (failed command buffers and `Device::destroy`) and
///   errors through `Device::on_uncaptured_error`: shader and pipeline errors and the calls it
///   doesn't implement. It validates far less than wgpu does, so most misuse wgpu would report
///   isn't an error there.
/// - On `wasm32`, [`GpuLossPolicy::Terminal`] skips CPU canvas fallback and WebGL2 context
///   restoration (`event.preventDefault()` is omitted on `webglcontextlost`).
/// - Windows only in this step: overlays share the process GPU pool; when a `Terminal` window
///   latches, Rune marks that device lost and clears the shared pool so overlays do not keep
///   drawing with a device the app declared dead.
///
/// ```no_run
/// use rune::{App, AppSpec, GpuLossPolicy, el};
///
/// let spec = AppSpec::new("Viewer", (800.0, 600.0), || (), |_, _| el());
/// let app = App::new(spec).gpu_loss_policy(GpuLossPolicy::Terminal);
/// let handle = app.handle(); // inspect handle.window_error() once latched
/// let _ = handle;
/// app.run();
/// ```
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum GpuLossPolicy {
    /// Default: Chromium-style bounded recovery (retry, hardware-to-software fallback, then give
    /// up while allowing reopen).
    #[default]
    Recover,
    /// Record the first GPU failure permanently, stop input and rendering for this window, and
    /// never replace its device (including on reopen).
    Terminal,
}

/// Classification of the first failure recorded by [`GpuLossLatch`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub enum GpuFailureKind {
    /// `Device::set_device_lost_callback` fired (`Unknown` or `Destroyed` while armed).
    DeviceLost,
    /// D3D12 `ID3D12Device::GetDeviceRemovedReason` reported removal before wgpu's callback ran.
    DeviceRemoved,
    /// Uncaptured `wgpu::Error` (`Validation`, `OutOfMemory`, or `Internal`).
    UncapturedError,
    /// Initial GPU/surface creation failed in `Host::try_create`.
    InitFailed,
    /// Same-device surface recreation or `configure_checked` failed unrecoverably.
    SurfaceFailed,
}

/// Explicit state machine for a [`GpuLossPolicy::Terminal`] failure latch.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub enum LatchState {
    /// Watching the current GPU device; any failure transitions permanently to [`Self::Failed`].
    #[default]
    Armed,
    /// Temporarily detached immediately before an intentional clean GPU drop
    /// (`release_gpu_when_closed` or normal quit) so wgpu's drop-triggered
    /// `DeviceLostReason::Destroyed` never falsely latches a healthy close/reopen.
    Detached,
    /// Permanently latched on the first failure; never overwritten and never re-armed.
    Failed {
        kind: GpuFailureKind,
        message: String,
    },
}

/// Inputs to [`step`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub enum LatchEvent {
    /// `Device::set_device_lost_callback` fired. `destroyed` is `true` for
    /// `DeviceLostReason::Destroyed`.
    DeviceLost {
        destroyed: bool,
        message: String,
    },
    /// Any non-destroy-callback failure: D3D12 removal, uncaptured error, init failure, or
    /// unrecoverable surface failure.
    Failure {
        kind: GpuFailureKind,
        message: String,
    },
    /// Host is intentionally dropping a healthy GPU device (`release_gpu_when_closed` or quit).
    Detach,
    /// Host attached a fresh healthy GPU device after a clean detach.
    Rearm,
}

/// Side effect emitted once when [`LatchState`] first enters [`LatchState::Failed`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub enum LatchEffect {
    /// Wake the event loop once so the host and app observe the latched failure immediately.
    Wake,
}

/// Advances `state` on `event`, returning at most a one-shot [`LatchEffect::Wake`].
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub fn step(state: &mut LatchState, event: LatchEvent) -> Effects<LatchEffect> {
    match (&*state, event) {
        // Terminal state: first failure wins permanently; ignore every subsequent event.
        (LatchState::Failed { .. }, _) => Effects::none(),
        // Intentional clean release ignores drop-triggered Destroyed callbacks.
        (LatchState::Detached, LatchEvent::DeviceLost { destroyed: true, .. }) => Effects::none(),
        (LatchState::Detached, LatchEvent::Rearm) => {
            *state = LatchState::Armed;
            Effects::none()
        }
        (LatchState::Detached, LatchEvent::Detach) => Effects::none(),
        (LatchState::Detached, LatchEvent::DeviceLost { destroyed: false, message }) => {
            *state = LatchState::Failed {
                kind: GpuFailureKind::DeviceLost,
                message: truncate_reason(&message, GpuFailureKind::DeviceLost),
            };
            Effects::one(LatchEffect::Wake)
        }
        (LatchState::Detached, LatchEvent::Failure { kind, message }) => {
            *state = LatchState::Failed {
                kind,
                message: truncate_reason(&message, kind),
            };
            Effects::one(LatchEffect::Wake)
        }
        (LatchState::Armed, LatchEvent::Detach) => {
            *state = LatchState::Detached;
            Effects::none()
        }
        (LatchState::Armed, LatchEvent::Rearm) => Effects::none(),
        (LatchState::Armed, LatchEvent::DeviceLost { message, .. }) => {
            *state = LatchState::Failed {
                kind: GpuFailureKind::DeviceLost,
                message: truncate_reason(&message, GpuFailureKind::DeviceLost),
            };
            Effects::one(LatchEffect::Wake)
        }
        (LatchState::Armed, LatchEvent::Failure { kind, message }) => {
            *state = LatchState::Failed {
                kind,
                message: truncate_reason(&message, kind),
            };
            Effects::one(LatchEffect::Wake)
        }
    }
}

/// Truncates `message` to at most [`MAX_REASON_BYTES`] on a valid UTF-8 character boundary.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub fn truncate_reason(message: &str, kind: GpuFailureKind) -> String {
    let trimmed = message.trim();
    if trimmed.is_empty() {
        return match kind {
            GpuFailureKind::DeviceLost => "the GPU device was lost".into(),
            GpuFailureKind::DeviceRemoved => "the GPU device was removed".into(),
            GpuFailureKind::UncapturedError => "an uncaptured GPU error occurred".into(),
            GpuFailureKind::InitFailed => "GPU initialization failed".into(),
            GpuFailureKind::SurfaceFailed => "GPU surface configuration failed".into(),
        };
    }
    if trimmed.len() <= MAX_REASON_BYTES {
        return trimmed.to_owned();
    }
    let suffix = "...";
    let mut end = MAX_REASON_BYTES - suffix.len();
    while end > 0 && !trimmed.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = String::with_capacity(end + suffix.len());
    out.push_str(&trimmed[..end]);
    out.push_str(suffix);
    out
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub type WakeHook = Arc<dyn Fn(&str) + Send + Sync>;

/// Identifier for a wake hook registered on [`GpuLossLatch`]. `WakeId(0)` represents a hook that
/// fired immediately because the latch was already failed and was never stored.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[doc(hidden)] pub struct WakeId(u64);

/// RAII guard that unregisters its wake hook from [`GpuLossLatch`] when dropped.
#[must_use = "dropping the WakeGuard unregisters the wake hook"]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub struct WakeGuard {
    #[doc(hidden)] pub latch: Weak<GpuLossLatch>,
    #[doc(hidden)] pub id: WakeId,
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
impl Drop for WakeGuard {
    fn drop(&mut self) {
        if let Some(latch) = self.latch.upgrade() {
            latch.remove_wake(self.id);
        }
    }
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub struct WakeList {
    next_id: u64,
    #[doc(hidden)] pub hooks: Vec<(u64, WakeHook)>,
}

/// Thread-safe, shareable terminal GPU failure latch stored in `GpuCallbacks`, the window host,
/// and owned overlays.
///
/// Healthy-frame guard checks read only `failed` (one `Acquire` load, zero locks, zero heap
/// allocations). First transition into `LatchState::Failed` stores `failed = true` with `Release`
/// ordering and invokes every registered wake hook (publishing `SharedCore::window_error` before
/// sending `WakeEvent::App`) once.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub struct GpuLossLatch {
    #[doc(hidden)] pub failed: AtomicBool,
    #[doc(hidden)] pub state: Mutex<LatchState>,
    #[doc(hidden)] pub wakes: Mutex<WakeList>,
    #[doc(hidden)] pub attached_gpus: AtomicUsize,
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
impl GpuLossLatch {
    #[doc(hidden)] pub fn new() -> Arc<Self> {
        Arc::new(Self {
            failed: AtomicBool::new(false),
            state: Mutex::new(LatchState::Armed),
            wakes: Mutex::new(WakeList {
                next_id: 1,
                hooks: Vec::new(),
            }),
            attached_gpus: AtomicUsize::new(0),
        })
    }

    /// Registers a one-shot hook called with the first failure reason when the latch trips
    /// (publishes `SharedCore::window_error` and sends `WakeEvent::App`, or wakes owned overlays).
    /// If the latch is already failed when registered, invokes `wake` immediately once without
    /// retaining it and returns `WakeId(0)`.
    #[doc(hidden)] pub fn add_wake(&self, wake: WakeHook) -> WakeId {
        let registered = {
            let mut wakes = self.wakes.lock().unwrap_or_else(|e| e.into_inner());
            if self.is_failed() {
                Err(wake)
            } else {
                let id = wakes.next_id;
                wakes.next_id = wakes.next_id.wrapping_add(1).max(1);
                wakes.hooks.push((id, wake));
                Ok(WakeId(id))
            }
        };
        match registered {
            Ok(id) => id,
            Err(wake) => {
                if let Some(reason) = self.reason() {
                    wake(&reason);
                }
                WakeId(0)
            }
        }
    }

    /// Registers a one-shot hook and returns a [`WakeGuard`] that removes it on drop.
    #[doc(hidden)] pub fn add_wake_guard(self: &Arc<Self>, wake: WakeHook) -> WakeGuard {
        let id = self.add_wake(wake);
        WakeGuard {
            latch: if id.0 == 0 { Weak::new() } else { Arc::downgrade(self) },
            id,
        }
    }

    /// Removes a previously registered wake hook by [`WakeId`]. Returns `true` if a matching hook
    /// was present and removed. Drops the hook outside the lock.
    #[doc(hidden)] pub fn remove_wake(&self, id: WakeId) -> bool {
        if id.0 == 0 {
            return false;
        }
        let removed = {
            let mut wakes = self.wakes.lock().unwrap_or_else(|e| e.into_inner());
            wakes
                .hooks
                .iter()
                .position(|(entry_id, _)| *entry_id == id.0)
                .map(|idx| wakes.hooks.swap_remove(idx))
        };
        removed.is_some()
    }

    /// Number of wake hooks currently retained on this latch.
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn wake_count(&self) -> usize {
        self.wakes.lock().unwrap_or_else(|e| e.into_inner()).hooks.len()
    }

    /// Lock-free fast check: true once any terminal failure has latched.
    #[inline]
    #[doc(hidden)] pub fn is_failed(&self) -> bool {
        self.failed.load(Ordering::Acquire)
    }

    /// Number of GPU callback tables currently holding a registration of this latch.
    #[inline]
    #[doc(hidden)] pub fn attached_gpus(&self) -> usize {
        self.attached_gpus.load(Ordering::Acquire)
    }

    /// Records that a GPU callback table added a registration of this latch.
    #[doc(hidden)] pub fn note_gpu_attached(&self) {
        self.attached_gpus.fetch_add(1, Ordering::AcqRel);
    }

    /// Records that a GPU callback table removed a registration of this latch.
    #[doc(hidden)] pub fn note_gpu_detached(&self) {
        self.attached_gpus
            .try_update(Ordering::AcqRel, Ordering::Acquire, |count| {
                Some(count.saturating_sub(1))
            })
            .ok();
    }

    /// Returns the latched first failure reason, or `None` while healthy.
    #[doc(hidden)] pub fn reason(&self) -> Option<String> {
        if !self.is_failed() {
            return None;
        }
        let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        match &*guard {
            LatchState::Failed { message, .. } => Some(message.clone()),
            LatchState::Armed | LatchState::Detached => None,
        }
    }

    /// Returns the latched first failure kind, or `None` while healthy.
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn kind(&self) -> Option<GpuFailureKind> {
        if !self.is_failed() {
            return None;
        }
        let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        match &*guard {
            LatchState::Failed { kind, .. } => Some(*kind),
            LatchState::Armed | LatchState::Detached => None,
        }
    }

    /// Records a `Device::set_device_lost_callback` event. Returns `true` if the latch is now
    /// failed (either newly tripped or already failed), `false` if ignored while `Detached`.
    #[doc(hidden)] pub fn record_device_lost(&self, destroyed: bool, message: impl Into<String>) -> bool {
        self.apply(LatchEvent::DeviceLost {
            destroyed,
            message: message.into(),
        })
    }

    /// Records a non-destroy-callback failure (D3D12 removal, uncaptured error, init/surface
    /// failure). Returns `true` (always failed after this call).
    #[doc(hidden)] pub fn record_failure(&self, kind: GpuFailureKind, message: impl Into<String>) -> bool {
        self.apply(LatchEvent::Failure {
            kind,
            message: message.into(),
        })
    }

    /// Marks the active device intentionally detached before dropping it on clean close or quit.
    #[doc(hidden)] pub fn detach(&self) {
        let _ = self.apply(LatchEvent::Detach);
    }

    /// Re-arms the latch after a fresh healthy device is attached following a clean detach.
    #[doc(hidden)] pub fn rearm(&self) {
        let _ = self.apply(LatchEvent::Rearm);
    }

    fn apply(&self, event: LatchEvent) -> bool {
        let (effects, failed_reason) = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let effects = step(&mut state, event);
            let failed_reason = match &*state {
                LatchState::Failed { message, .. } => {
                    self.failed.store(true, Ordering::Release);
                    Some(message.clone())
                }
                LatchState::Armed | LatchState::Detached => None,
            };
            (effects, failed_reason)
        };
        for effect in effects {
            match effect {
                LatchEffect::Wake => {
                    if let Some(reason) = failed_reason.as_deref() {
                        let wakes = std::mem::take(
                            &mut self.wakes.lock().unwrap_or_else(|e| e.into_inner()).hooks,
                        );
                        for (_, wake) in wakes {
                            wake(reason);
                        }
                    }
                }
            }
        }
        failed_reason.is_some()
    }
}
