//! Explicit state machine for opt-in GPU device release while a window stays minimized
//! (`App::release_gpu_when_minimized` / `WindowSpec::release_gpu_when_minimized`).
//!
//! Keeps the native window, node tree, focus, scroll state, and timers intact while releasing
//! the swap-chain surface, `Renderer`, and `Gpu` after the window stays minimized for `after`.
//! Restoring the window reattaches in the remembered [`GpuMode`] ahead of device-loss checks so
//! intentional releases never trip `GpuLossPolicy::Terminal` or burn `SurfaceRetries` strikes.

use std::time::Duration;

use super::Host;
use crate::gpu::fallback::GpuMode;
use crate::machine::{Attempt, Effects, Seq};
use crate::render::Gpu;
use crate::time::Instant;

/// Lifecycle state of a window's GPU while the window is minimized.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum MinimizedGpu {
    /// GPU is kept (window is not minimized, or `release_gpu_when_minimized` is unset / inactive).
    #[default]
    Kept,
    /// Window is minimized and waiting until `due` to release its live GPU.
    Waiting { attempt: Attempt, due: Instant },
    /// Live GPU was intentionally released while minimized; remembers `mode` for restore.
    Released { mode: GpuMode },
}

/// Inputs to [`step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum MinimizedGpuEvent {
    /// Window entered or remained minimized at `now` with configured release delay `after`.
    Minimized { now: Instant, after: Duration },
    /// Window left the minimized state (unminimize, uncover, or non-zero resize).
    Restored,
    /// Event loop woke at `now` while the window is still minimized with active `mode`.
    Woke { attempt: Attempt, now: Instant, mode: GpuMode },
    /// GPU was reattached (or window recreated/torn down), returning the machine to `Kept`.
    Reattached,
}

/// Side effects requested by [`step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum MinimizedGpuEffect {
    /// Intentionally release the live GPU device, renderer, and surface (`Host::release_live_gpu`).
    Release,
    /// Reattach the GPU device, renderer, and surface in `mode` ahead of loss-policy checks.
    Reattach(GpuMode),
}

impl MinimizedGpu {
    /// Event-loop wake deadline when waiting to release a minimized window's GPU.
    #[inline]
    #[doc(hidden)] pub const fn deadline(self) -> Option<Instant> {
        match self {
            Self::Waiting { due, .. } => Some(due),
            Self::Kept | Self::Released { .. } => None,
        }
    }

    /// Pending wait token and deadline, when in [`Self::Waiting`].
    #[inline]
    #[doc(hidden)] pub const fn waiting(self) -> Option<(Attempt, Instant)> {
        match self {
            Self::Waiting { attempt, due } => Some((attempt, due)),
            Self::Kept | Self::Released { .. } => None,
        }
    }

    /// Whether the live GPU is currently intentionally released while minimized.
    #[inline]
    #[doc(hidden)] pub const fn is_released(self) -> bool {
        matches!(self, Self::Released { .. })
    }

    /// Remembered [`GpuMode`] when in [`Self::Released`].
    #[inline]
    #[doc(hidden)] pub const fn released_mode(self) -> Option<GpuMode> {
        match self {
            Self::Released { mode } => Some(mode),
            Self::Kept | Self::Waiting { .. } => None,
        }
    }
}

/// Pure state-machine transition for [`MinimizedGpu`].
///
/// - Entering `Minimized` from `Kept` arms `Waiting { attempt, due: now + after }` (no-op if
///   already `Waiting` or `Released`, or if `now + after` overflows `Instant`).
/// - `Woke` with matching `attempt` and `now >= due` transitions `Waiting -> Released { mode }`
///   and emits [`MinimizedGpuEffect::Release`]; stale attempts or early wakes are no-ops.
/// - `Restored` cancels `Waiting -> Kept` without emitting any effect, and while `Released { mode }`
///   emits [`MinimizedGpuEffect::Reattach`] while staying `Released { mode }` until `Reattached`
///   confirms reattach succeeded (so a temporarily suspended `0x0` restore retries cleanly without
///   burning device-loss strikes).
/// - `Reattached` returns any state to `Kept`.
#[doc(hidden)] pub fn step(
    seq: &mut Seq,
    state: &mut MinimizedGpu,
    event: MinimizedGpuEvent,
) -> Effects<MinimizedGpuEffect> {
    use MinimizedGpu as S;
    use MinimizedGpuEffect as Eff;
    use MinimizedGpuEvent as Ev;
    match (*state, event) {
        (S::Kept, Ev::Minimized { now, after }) => {
            let Some(due) = now.checked_add(after) else {
                return Effects::none();
            };
            let attempt = seq.next();
            *state = S::Waiting { attempt, due };
            Effects::none()
        }
        (S::Waiting { .. } | S::Released { .. }, Ev::Minimized { .. }) => Effects::none(),
        (S::Waiting { attempt, due }, Ev::Woke { attempt: woke, now, mode })
            if attempt == woke && now >= due =>
        {
            *state = S::Released { mode };
            Effects::one(Eff::Release)
        }
        (S::Waiting { .. } | S::Kept | S::Released { .. }, Ev::Woke { .. }) => Effects::none(),
        (S::Waiting { .. }, Ev::Restored) => {
            *state = S::Kept;
            Effects::none()
        }
        (S::Released { mode }, Ev::Restored) => Effects::one(Eff::Reattach(mode)),
        (S::Kept, Ev::Restored) => Effects::none(),
        (S::Kept | S::Waiting { .. } | S::Released { .. }, Ev::Reattached) => {
            *state = S::Kept;
            Effects::none()
        }
    }
}

/// Whether a native window's minimized flag (Win32 `IsIconic`, AppKit `isMiniaturized`, X11
/// `_NET_WM_STATE_HIDDEN`) or zero-sized inner rect indicates the window is minimized.
#[inline]
#[doc(hidden)] pub const fn is_minimized_for_gpu_release(
    minimized: bool,
    inner_size: (u32, u32),
) -> bool {
    minimized || inner_size.0 == 0 || inner_size.1 == 0
}

/// Whether releasing a window's `Arc<Gpu>` should evict `gpu_pool`: true when this host is the
/// sole remaining owner (`strong_count <= 1`) or the device is already lost; false when a live
/// sibling window still shares the healthy pooled device.
#[inline]
#[doc(hidden)] pub const fn should_evict_gpu_pool(strong_count: usize, gpu_lost: bool) -> bool {
    strong_count <= 1 || gpu_lost
}

/// Whether a window is eligible to arm or perform an intentional minimized GPU release.
///
/// Requires a shown, non-finished, non-launcher window under `GpuLossPolicy::Recover`
/// (`!terminal_policy && !gpu_loss_failed`) with a live, healthy GPU (`!gpu.is_lost()`), so
/// genuinely lost devices still count against `SurfaceRetries` and `GpuLossPolicy::Terminal`
/// windows never replace their device.
#[inline]
#[doc(hidden)] pub const fn can_release_minimized_gpu(
    shown: bool,
    finished: bool,
    terminal_policy: bool,
    gpu_loss_failed: bool,
    launcher: bool,
    has_healthy_gpu: bool,
) -> bool {
    shown && !finished && !terminal_policy && !gpu_loss_failed && !launcher && has_healthy_gpu
}

/// Returns `true` when RivaTuner Statistics Server's hook DLL is currently loaded in this process.
///
/// RTSS caches the process's `ID3D12CommandQueue*` and crashes on restore when the D3D12 device
/// and queue are intentionally released while minimized or hidden. Checked at GPU-release time (not
/// cached at startup) so mid-session injection is caught, with zero impact when RTSS is absent.
#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
pub(super) fn rtss_hooks_loaded() -> bool {
    use rune_win32::Win32::System::LibraryLoader::GetModuleHandleW;
    #[cfg(target_pointer_width = "64")]
    let name = rune_win32::core::w!("RTSSHooks64.dll");
    #[cfg(not(target_pointer_width = "64"))]
    let name = rune_win32::core::w!("RTSSHooks.dll");
    // SAFETY: `name` is a static NUL-terminated UTF-16 module name; `GetModuleHandleW` only queries
    // the current process's loaded module list without changing its reference count, and the
    // returned handle is only tested for null (never dereferenced).
    let h = unsafe { GetModuleHandleW(name) };
    !h.is_null()
}

#[cfg(not(target_os = "windows"))]
#[inline]
pub(super) const fn rtss_hooks_loaded() -> bool {
    false
}

impl Host {
    /// Whether this host's live native window currently reports minimized or zero-sized geometry.
    #[doc(hidden)] pub fn is_minimized_now(&self) -> bool {
        self.win.as_ref().is_some_and(|w| {
            let s = w.window.inner_size();
            is_minimized_for_gpu_release(w.is_minimized_native(), (s.width, s.height))
        })
    }

    /// Current GPU tier (`Hardware` vs `Software`) remembered across minimized GPU release.
    fn current_gpu_mode(&self) -> GpuMode {
        if self
            .gpu
            .as_ref()
            .is_some_and(|(gpu, _)| gpu.adapter.get_info().device_type == rune_gpu::DeviceType::Cpu)
        {
            GpuMode::Software
        } else {
            self.win
                .as_ref()
                .and_then(|w| w.surface_retries.mode())
                .unwrap_or(GpuMode::Hardware)
        }
    }

    /// Whether this host currently satisfies all preconditions for an intentional minimized release.
    fn eligible_for_minimized_gpu_release(&self) -> bool {
        if rtss_hooks_loaded() {
            return false;
        }
        let has_healthy_gpu = self.gpu.as_ref().is_some_and(|(gpu, _)| !gpu.is_lost());
        can_release_minimized_gpu(
            self.life.shown(),
            self.life.finished(),
            self.is_terminal_gpu_policy(),
            self.gpu_loss_failed(),
            self.launcher(),
            has_healthy_gpu,
        )
    }

    /// Notes that the window entered (or remained) minimized at `now`, arming the opt-in
    /// `release_gpu_when_minimized` deadline when eligible.
    #[doc(hidden)] pub fn note_window_minimized(&mut self, now: Instant) {
        let Some(after) = self.release_gpu_minimized else {
            return;
        };
        if !self.eligible_for_minimized_gpu_release() {
            return;
        }
        let effects = step(
            &mut self.minimized_gpu_seq,
            &mut self.minimized_gpu,
            MinimizedGpuEvent::Minimized { now, after },
        );
        debug_assert!(effects.is_empty());
    }

    /// Notes that the window is restoring from minimized state: cancels a pending `Waiting` timer,
    /// or reattaches the released GPU in its remembered [`GpuMode`] ahead of loss-policy checks.
    #[doc(hidden)] pub fn note_window_restored(&mut self) {
        if self.minimized_gpu == MinimizedGpu::Kept {
            return;
        }
        for effect in step(
            &mut self.minimized_gpu_seq,
            &mut self.minimized_gpu,
            MinimizedGpuEvent::Restored,
        ) {
            match effect {
                MinimizedGpuEffect::Release => self.release_live_gpu(),
                MinimizedGpuEffect::Reattach(mode) => {
                    if self.restore_minimized_gpu(mode)
                        && let Some(w) = self.win.as_ref()
                    {
                        w.request_redraw();
                    }
                }
            }
        }
    }

    /// Cancels a pending `Waiting` timer when a window hides while keeping its native window alive,
    /// preserving `Released { mode }` so a later `show` restores cleanly without loss strikes.
    #[doc(hidden)] pub fn cancel_minimized_gpu_wait(&mut self) {
        if matches!(self.minimized_gpu, MinimizedGpu::Waiting { .. }) {
            self.reset_minimized_gpu();
        }
    }

    /// Resets `MinimizedGpu` to `Kept` (after reattach succeeds, or when the native window is
    /// created, released, destroyed, finished, or terminally latched).
    #[doc(hidden)] pub fn reset_minimized_gpu(&mut self) {
        if self.minimized_gpu == MinimizedGpu::Kept {
            return;
        }
        let effects = step(
            &mut self.minimized_gpu_seq,
            &mut self.minimized_gpu,
            MinimizedGpuEvent::Reattached,
        );
        debug_assert!(effects.is_empty());
    }

    /// Advances a due `MinimizedGpu::Waiting` deadline on event-loop wake (`new_events_in_turn`),
    /// releasing the live GPU only if the window is still shown, healthy, non-terminal, and
    /// minimized.
    #[doc(hidden)] pub fn tick_minimized_gpu(&mut self, now: Instant) {
        let Some((attempt, due)) = self.minimized_gpu.waiting() else {
            return;
        };
        if now < due {
            return;
        }
        if !self.eligible_for_minimized_gpu_release() {
            self.reset_minimized_gpu();
            return;
        }
        if !self.is_minimized_now() {
            self.note_window_restored();
            return;
        }
        let mode = self.current_gpu_mode();
        for effect in step(
            &mut self.minimized_gpu_seq,
            &mut self.minimized_gpu,
            MinimizedGpuEvent::Woke { attempt, now, mode },
        ) {
            match effect {
                MinimizedGpuEffect::Release => self.release_live_gpu(),
                MinimizedGpuEffect::Reattach(mode) => {
                    let _ = self.restore_minimized_gpu(mode);
                }
            }
        }
    }

    /// Reattaches a window whose GPU was intentionally released while minimized (`Released { mode }`),
    /// ahead of device-loss policy checks so clean releases never burn `SurfaceRetries` strikes.
    #[doc(hidden)] pub fn restore_minimized_gpu(&mut self, mode: GpuMode) -> bool {
        let result = self.reattach(mode);
        if !matches!(&result, Err(err) if err.is_suspended()) {
            self.reset_minimized_gpu();
        }
        self.finish_reattach(
            result,
            crate::time::now(),
            Gpu::env_fallback_policy(),
            crate::gpu::fallback::software_fallback_available(),
        )
    }
}
