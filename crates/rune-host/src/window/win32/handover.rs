//! Windows: background GPU creation and seamless DirectComposition hand-over from a CPU-opened
//! window (`cpu_frame`) to the GPU renderer.
//!
//! After the first CPU frame, on the loop's first idle turn, a thread at below-normal priority
//! makes the GPU device, Rune's renderer, an uncommitted DirectComposition visual on the window
//! and a swap chain on it (`platform::win32::dcomp_handover`), so none of that competes with the
//! first frame. When it's ready both renderers draw every frame from the same instances; on the
//! first turn that starts with the GPU's previous frame finished, the visual is committed and DWM
//! shows the GPU's swap chain from its next composition, the same pose the CPU last showed or the
//! one after. The CPU's buffer goes on a worker a turn later. A GPU that can't be made leaves the
//! window on the CPU, fully live.

#[cfg(target_os = "windows")]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(target_os = "windows")]
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[cfg(target_os = "windows")]
use super::cpu_frame::{Cpu, Shown};
#[cfg(target_os = "windows")]
use crate::platform::win32::dcomp_handover::Handover;
#[cfg(target_os = "windows")]
use crate::platform::win32::dib::{Dib, free_later};
use crate::gpu::fallback::Policy;
use crate::render::cpu_boot::NeedsGpu;
#[cfg(target_os = "windows")]
use crate::render::{Gpu, Renderer, SurfaceSetupError, format_window_setup_error, with_wine_hwnd_hint};
use crate::window::CpuFirst;
#[doc(hidden)] pub use crate::window::cpu_first::{CpuGpuState, NeedsGpuEscalation, NeedsGpuPaint, NeedsGpuPolicy};
use crate::time::Instant;
#[cfg(all(target_os = "windows", any(test, feature = "test-hooks")))]
#[doc(hidden)] pub use crate::window::warm_frame::warm_frame;
#[cfg(target_os = "windows")]
#[doc(hidden)] pub use crate::window::warm_frame::{
    WarmInstances, warm_frame_prepared, warm_instances,
};
#[cfg(target_os = "windows")]
use crate::window::WakeEvent;
#[cfg(target_os = "windows")]
use crate::window::host::{CompositorFrame, Host};
#[cfg(target_os = "windows")]
use crate::window::surface::{FRAME_LATENCY, Win, acquire, configure_checked, drawable_size, effective_srgb_blend_for_config, is_wide_color_config, max_surface_dim, reblend_core, rebuild_renderer_core, surface_config_with_present_mode};
#[cfg_attr(not(any(target_os = "windows", test, feature = "test-hooks")), allow(unused_imports))]
use waiting::{WaitingTurn, waiting_turn};
#[path = "handover/waiting.rs"]
#[doc(hidden)] pub mod waiting;

#[path = "handover/host.rs"]
#[doc(hidden)] pub mod host;
#[path = "handover/surface.rs"]
#[doc(hidden)] pub mod surface;
#[path = "handover/thread.rs"]
#[doc(hidden)] pub mod thread;

#[cfg(target_os = "windows")]
#[doc(hidden)] pub use surface::{GpuJob, PrepareOutcome, Prepared, Readback, SurfaceMode};
#[cfg(target_os = "windows")]
#[doc(hidden)] pub use thread::warm_gpu_cache;
#[doc(hidden)] pub use surface::hold_premultiplied;
#[doc(hidden)] pub use surface::vrr_alpha_mode;
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub use surface::vrr_guard;

/// Outcome of the background GPU preparation thread (`prepare`), generic over the prepared payload.
#[derive(Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum PrepareResult<P> {
    Ready(P),
    /// Automatic idle handover fell through to a software GPU (`DeviceType::Cpu`): dropped before
    /// configuring a swap chain or compiling shaders.
    SoftwareDeferred,
    Failed(String),
}

/// Pure idle-handover decision for a Windows CPU window whose `GpuJob` is `Waiting`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum IdleHandover {
    /// Not due yet or suppressed (`CpuFirst::Only`).
    Skip,
    /// Only software adapters exist under `CpuFirst::Auto`/`CpuFirst::Gpu` +
    /// `Policy::Automatic`: transition to `GpuJob::SoftwareDeferred` with zero device, swapchain,
    /// or shader work.
    DeferSoftware,
    /// Start background GPU handover; when `defer_software` is true, a fallback to
    /// `DeviceType::Cpu` inside `prepare` drops cleanly into `GpuJob::SoftwareDeferred`.
    /// When `direct_warp_hwnd` is true (e.g. mid-session hard `NeedsGpu` escalation from
    /// `SoftwareDeferred`), `prepare` skips DirectComposition and starts directly on a plain HWND
    /// WARP swap chain unless overridden.
    Start { defer_software: bool, direct_warp_hwnd: bool },
}

/// Combined decision for a Windows CPU-first `NeedsGpu` frame, including whether an unprobed
/// `Waiting` window just confirmed software-only DXGI adapters and should transition to
/// `GpuJob::SoftwareDeferred`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct Win32NeedsGpuDecision {
    #[doc(hidden)] pub policy: NeedsGpuPolicy,
    #[doc(hidden)] pub defer_software_now: bool,
}

/// Outcome of the CPU painter's most recent `prepare_render` attempt.
///
/// Tracks whether the CPU DIB holds an exact paint of the same scene the GPU just drew, so
/// `hand_over_if_done` only runs pixel-drift comparison when both sides painted the same frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum CpuLastFrame {
    /// No frame painted yet.
    #[default]
    None,
    /// Painted the current frame exact (non-degraded).
    Exact,
    /// Painted the current frame in degraded fallback mode (`Scene::degraded(true)`).
    Degraded,
    /// Kept the previous frame (`KeepPreviousFrame`, `WaitForGpu`, or DIB cap during handover);
    /// the DIB holds an earlier scene than the one the GPU drew.
    Held,
}

/// Pure idle-handover policy for Windows `CpuFirst` modes and adapter fallback policies.
/// Both `CpuFirst::Auto` and `CpuFirst::Gpu` stay off software adapters (`DeviceType::Cpu` / WARP)
/// under `Policy::Automatic`, while `Policy::Pinned` (`WGPU_ADAPTER_NAME`) and hard `NeedsGpu`
/// escalation still permit software GPU handover.
#[doc(hidden)] pub fn idle_handover_action(
    mode: CpuFirst,
    policy: Policy,
    ready_and_due: bool,
    probe_hardware_dxgi: impl FnOnce() -> Option<bool>,
) -> IdleHandover {
    if !mode.gpu_owed(ready_and_due) {
        return IdleHandover::Skip;
    }
    if policy == Policy::Automatic && matches!(mode, CpuFirst::Auto | CpuFirst::Gpu) {
        if probe_hardware_dxgi() == Some(false) {
            return IdleHandover::DeferSoftware;
        }
        return IdleHandover::Start { defer_software: true, direct_warp_hwnd: false };
    }
    IdleHandover::Start { defer_software: false, direct_warp_hwnd: false }
}

/// Whether `prepare` should reject software (WARP) adapters before `request_device`.
#[doc(hidden)] pub const fn should_pick_hardware_only(defer_software: bool, policy: Policy) -> bool {
    defer_software && matches!(policy, Policy::Automatic)
}

/// Maps a hardware-aware surface setup error into `PrepareResult`, deferring
/// `NoHardwareAdapter` to `SoftwareDeferred` when `defer_software` is true.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn prepare_setup_error<P>(
    defer_software: bool,
    err: crate::render::surface_setup::SurfaceSetupFailure,
    format: impl FnOnce(crate::render::SurfaceSetupError) -> String,
) -> PrepareResult<P> {
    use crate::render::surface_setup::SurfaceSetupFailure;
    match err {
        SurfaceSetupFailure::NoHardwareAdapter(_) if defer_software => PrepareResult::SoftwareDeferred,
        SurfaceSetupFailure::NoHardwareAdapter(msg) => PrepareResult::Failed(msg),
        SurfaceSetupFailure::Error(err) => PrepareResult::Failed(format(err)),
    }
}

/// Whether `prepare` should abort and defer when the picked adapter is a software GPU.
#[doc(hidden)] pub const fn should_defer_prepared_adapter(
    defer_software: bool,
    device_type: rune_gpu::DeviceType,
) -> bool {
    defer_software && matches!(device_type, rune_gpu::DeviceType::Cpu)
}

/// Whether an automatic Windows `Cpu -> Gpu` handover (or opaque `Software` reattach without a
/// committed DirectComposition visual) should use a plain HWND swap chain (`DxgiFromHwnd`) when
/// resolving to software WARP instead of DirectComposition (`DxgiFromVisual`).
///
/// Only applies under `Policy::Automatic` (leaving `WGPU_ADAPTER_NAME`-pinned adapters and
/// `pick_software`'s refusal under `Policy::Pinned` unchanged) and honors an explicit
/// `WGPU_DX12_PRESENTATION_SYSTEM=visual` override.
#[doc(hidden)] pub const fn should_prefer_warp_hwnd_handover(
    policy: Policy,
    env_override: Option<rune_gpu::Dx12SwapchainKind>,
) -> bool {
    matches!(policy, Policy::Automatic)
        && rune_gpu::present_policy::warp_handover_prefers_hwnd(env_override)
}

/// Whether `prepare` should start directly on `Gpu::wgpu_dx12_hwnd_instance()` without opening an
/// uncommitted DirectComposition `Handover` (mid-session escalation from `SoftwareDeferred`, or
/// `CpuFirst::Gpu` idle handover on a confirmed software-only DXGI host).
#[doc(hidden)] pub const fn should_start_warp_hwnd_directly(
    direct_warp_hwnd: bool,
    swapchain_kind: rune_gpu::Dx12SwapchainKind,
    policy: Policy,
    env_override: Option<rune_gpu::Dx12SwapchainKind>,
) -> bool {
    direct_warp_hwnd
        && matches!(swapchain_kind, rune_gpu::Dx12SwapchainKind::DxgiFromVisual)
        && should_prefer_warp_hwnd_handover(policy, env_override)
}

/// Whether `prepare` should fall back from a failed DirectComposition `Handover::new` to a plain
/// HWND swap chain (`Gpu::wgpu_dx12_hwnd_instance()`) while keeping normal hardware-first adapter
/// selection and `should_defer_prepared_adapter`.
///
/// Only applies under `Policy::Automatic` without an explicit
/// `WGPU_DX12_PRESENTATION_SYSTEM=visual` override, so pinned adapters and explicit visual-mode
/// requests preserve the original DirectComposition error unchanged.
#[doc(hidden)] pub const fn should_fallback_dcomp_failure_to_hwnd(
    policy: Policy,
    env_override: Option<rune_gpu::Dx12SwapchainKind>,
) -> bool {
    should_prefer_warp_hwnd_handover(policy, env_override)
}

/// Whether `prepare` (having opened an uncommitted DirectComposition `Handover`) should drop the
/// visual before configuring a swap chain and rebuild on a plain HWND swap chain because the
/// selected adapter is DX12 WARP.
#[doc(hidden)] pub fn should_retry_warp_on_hwnd(
    has_dcomp_handover: bool,
    prefer_warp_hwnd: bool,
    info: &rune_gpu::AdapterInfo,
) -> bool {
    has_dcomp_handover
        && prefer_warp_hwnd
        && rune_gpu::present_policy::is_dx12_warp(info)
}

/// Whether `gpu_ready` should defer attaching an already-built GPU while the view animates.
/// Handovers started or escalated by `NeedsGpu` (`urgent == true`) bypass `QUIET_WAIT` (0 ms).
#[doc(hidden)] pub fn should_defer_quiet_wait(
    ready_ok: bool,
    animating: bool,
    urgent: bool,
    now: Instant,
    ready_since: Instant,
) -> bool {
    ready_ok && animating && !urgent && now < ready_since + QUIET_WAIT
}

/// Whether `hand_over_if_done` should run `count_drift` against the last CPU buffer.
///
/// Only runs when a CPU frame was copied to the window and painted the same scene exact (neither a
/// degraded fallback nor an earlier held frame).
#[doc(hidden)] pub const fn should_count_drift(shown_copied: bool, last_frame: CpuLastFrame) -> bool {
    shown_copied && matches!(last_frame, CpuLastFrame::Exact)
}

/// Pure Windows `NeedsGpu` decision sharing [`CpuFirst::needs_gpu_policy`] and running the
/// zero-device DXGI hardware pre-check when a cosmetic modifier arrives while `GpuJob::Waiting`
/// under `CpuFirst::Auto`/`CpuFirst::Gpu` + `Policy::Automatic`.
#[doc(hidden)] pub fn win32_needs_gpu_decision(
    mode: CpuFirst,
    policy: Policy,
    gpu_state: CpuGpuState,
    first_frame_ready: bool,
    reason: NeedsGpu,
    probe_hardware_dxgi: impl FnOnce() -> Option<bool>,
) -> Win32NeedsGpuDecision {
    let defer_software_now = reason.is_cosmetic_modifier()
        && matches!(gpu_state, CpuGpuState::Waiting)
        && matches!(mode, CpuFirst::Auto | CpuFirst::Gpu)
        && policy == Policy::Automatic
        && probe_hardware_dxgi() == Some(false);
    let effective_state = if defer_software_now {
        CpuGpuState::SoftwareDeferred
    } else {
        gpu_state
    };
    Win32NeedsGpuDecision {
        policy: mode.needs_gpu_policy(policy, effective_state, first_frame_ready, reason),
        defer_software_now,
    }
}

/// Reuses a cached `win32_needs_gpu_decision` only when it was computed for `reason`,
/// re-evaluating `CpuFirst::needs_gpu_policy` when degraded painting failed on a different blocker.
#[doc(hidden)] pub fn resolve_win32_needs_gpu_escalation(
    cached: Option<(NeedsGpu, Win32NeedsGpuDecision)>,
    mode: CpuFirst,
    policy: Policy,
    gpu_state: CpuGpuState,
    first_frame_ready: bool,
    reason: NeedsGpu,
) -> NeedsGpuEscalation {
    let effective_state = match cached {
        Some((prev, d)) if prev == reason => return d.policy.escalation,
        Some((_, d)) if d.defer_software_now => CpuGpuState::SoftwareDeferred,
        _ => gpu_state,
    };
    mode.needs_gpu_policy(policy, effective_state, first_frame_ready, reason).escalation
}

/// Formats a caught panic payload from the background GPU preparation worker.
#[cold]
#[inline(never)]
#[doc(hidden)] pub fn panic_payload_message(payload: &(dyn std::any::Any + Send)) -> String {
    // Exact-size `concat` instead of `format!`'s growing buffer.
    if let Some(msg) = payload.downcast_ref::<&str>() {
        ["the GPU thread panicked: ", *msg].concat()
    } else if let Some(msg) = payload.downcast_ref::<String>() {
        ["the GPU thread panicked: ", msg.as_str()].concat()
    } else {
        "the GPU thread panicked".to_owned()
    }
}

/// Runs `prepare` inside `catch_unwind`, mapping any panic to `PrepareResult::Failed` so `slot` is
/// populated and `WakeEvent::GpuReady` still fires.
#[doc(hidden)] pub fn run_prepare_guarded<P>(f: impl FnOnce() -> PrepareResult<P>) -> PrepareResult<P> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
        Ok(outcome) => outcome,
        Err(payload) => PrepareResult::Failed(panic_payload_message(payload.as_ref())),
    }
}

/// Compares a CPU DIB buffer against a mapped GPU readback buffer using each buffer's own backing
/// dimensions so a resize on the handover frame never indexes past `dib_bytes`.
#[doc(hidden)] pub fn measure_handover_drift(
    dib_bytes: &[u8],
    dib_size: (u32, u32),
    dib_stride: usize,
    gpu_bytes: &[u8],
    readback_size: (u32, u32),
    readback_row: usize,
) -> crate::render::cpu_boot::Drift {
    crate::render::cpu_boot::drift(
        crate::render::cpu_boot::Pixels::bgra(dib_bytes, dib_size.0, dib_size.1, dib_stride),
        crate::render::cpu_boot::Pixels::bgra(gpu_bytes, readback_size.0, readback_size.1, readback_row),
    )
}

/// A GPU thread that hasn't made the GPU after this long runs at normal priority: below normal,
/// a busy machine's other work can hold it off for seconds.
#[cfg(target_os = "windows")]
const RAISE_AFTER: Duration = Duration::from_millis(500);
/// Past this, a GPU thread still making the GPU is logged as slow (it can't be stopped).
#[cfg(target_os = "windows")]
const BUILD_SLOW: Duration = Duration::from_secs(20);
/// While no frame has been drawn by both renderers, one is asked for this often, in sight or not.
#[doc(hidden)] pub const NUDGE_EVERY: Duration = Duration::from_millis(100);
/// The longest the GPU may take to finish the frame both drew: then the hand-over fails.
#[doc(hidden)] pub const FINISH_LIMIT: Duration = Duration::from_secs(5);
/// The longest a GPU that's ready waits for a CPU frame that moves nothing to hand over at: an
/// animation that doesn't end (a spinner) hands over within it.
#[doc(hidden)] pub const QUIET_WAIT: Duration = Duration::from_secs(1);
/// A failed try is made again after this long.
#[cfg(target_os = "windows")]
const RETRY_AFTER: Duration = Duration::from_secs(30);
/// Tries in all before the window stays on the CPU.
#[cfg(target_os = "windows")]
const TRIES: u8 = 3;
