//! Loop-only scratch recycling and `loop_step` entry points shared by [`super`]
//! (`Gate::QuietTimer`) and `WindowFrame`.

use std::cell::{Cell, RefCell};

use rune_core::rest_hooks::{register_thread_rest_hook, register_thread_trim_hook};

use crate::frame::clock::FrameClock;
use crate::runtime::RuntimeCore;
use crate::time::Instant;
use crate::window::DriverBridge;
use crate::window::host::WindowApp;

/// Maximum element capacity kept warm in `LOOP_PATCHED_SCRATCH` after an active thread trim hook.
const ACTIVE_TRIM_CAP: usize = 64;
/// Maximum element capacity kept warm in `LOOP_PATCHED_SCRATCH` between steady-state frames.
const MAX_RETAINED_CAP: usize = 4096;

rune_core::tls::thread_local! {
    static LOOP_PATCHED_SCRATCH: RefCell<Option<Vec<u32>>> = const { RefCell::new(None) };
    static LOOP_PATCHED_IN_FLIGHT: Cell<usize> = const { Cell::new(0) };
    static LOOP_PATCHED_POISONED: Cell<bool> = const { Cell::new(false) };
    static LOOP_PATCHED_TRIMMED: Cell<bool> = const { Cell::new(false) };
    static LOOP_PATCHED_REST_EPOCH: Cell<u64> = const { Cell::new(0) };
    static LOOP_PATCHED_HOOKS_REGISTERED: Cell<bool> = const { Cell::new(false) };
}

#[inline]
fn clear_and_cap_vec(vec: &mut Vec<u32>, max_cap: usize) -> usize {
    vec.clear();
    if vec.capacity() > max_cap {
        vec.shrink_to(max_cap);
        if vec.capacity() > max_cap {
            *vec = Vec::new();
        }
    }
    vec.capacity()
}

#[inline]
fn take_slot() -> Option<Vec<u32>> {
    LOOP_PATCHED_SCRATCH
        .try_with(|cell| cell.try_borrow_mut().ok().and_then(|mut slot| slot.take()))
        .ok()
        .flatten()
}

#[inline]
fn bump_rest_epoch() -> Option<u64> {
    LOOP_PATCHED_REST_EPOCH
        .try_with(|epoch| {
            let next = epoch.get().wrapping_add(1);
            epoch.set(next);
            next
        })
        .ok()
}

fn park_scratch(buf: Vec<u32>, expected_epoch: u64) {
    let stale_epoch = expected_epoch.wrapping_add(1);
    let mut incoming = Some(buf);
    LOOP_PATCHED_SCRATCH
        .try_with(|cell| {
            if let Ok(mut slot) = cell.try_borrow_mut()
                && slot.is_none()
                && !LOOP_PATCHED_POISONED.try_with(Cell::get).unwrap_or(true)
                && LOOP_PATCHED_REST_EPOCH
                    .try_with(Cell::get)
                    .unwrap_or(stale_epoch)
                    == expected_epoch
            {
                *slot = incoming.take();
            }
        })
        .ok();
    drop(incoming);
}

fn trim_loop_patched_scratch() {
    let epoch = bump_rest_epoch();
    if LOOP_PATCHED_IN_FLIGHT.try_with(Cell::get).unwrap_or(0) > 0 {
        LOOP_PATCHED_TRIMMED.try_with(|flag| flag.set(true)).ok();
    }
    let Some(mut buf) = take_slot() else {
        return;
    };
    let Some(epoch) = epoch else {
        drop(buf);
        return;
    };
    if LOOP_PATCHED_POISONED.try_with(Cell::get).unwrap_or(true) {
        drop(buf);
        return;
    }
    if clear_and_cap_vec(&mut buf, ACTIVE_TRIM_CAP) > 0 {
        park_scratch(buf, epoch);
    }
}

fn release_loop_patched_scratch() {
    bump_rest_epoch();
    if LOOP_PATCHED_IN_FLIGHT.try_with(Cell::get).unwrap_or(0) > 0 {
        LOOP_PATCHED_POISONED.try_with(|flag| flag.set(true)).ok();
    }
    let evicted = take_slot();
    drop(evicted);
}

#[cold]
#[inline(never)]
fn register_hooks() {
    register_thread_trim_hook(trim_loop_patched_scratch);
    register_thread_rest_hook(release_loop_patched_scratch);
}

#[inline]
fn ensure_hooks_registered() {
    if !LOOP_PATCHED_HOOKS_REGISTERED
        .try_with(|flag| flag.replace(true))
        .unwrap_or(true)
    {
        register_hooks();
    }
}

/// Takes the UI-thread persistent `loop_step` patched-indices buffer (preserving capacity).
#[inline]
#[doc(hidden)] pub fn take_loop_patched_scratch() -> Vec<u32> {
    ensure_hooks_registered();
    LOOP_PATCHED_IN_FLIGHT
        .try_with(|depth| depth.set(depth.get().saturating_add(1)))
        .ok();
    let poisoned = LOOP_PATCHED_POISONED.try_with(Cell::get).unwrap_or(true);
    let mut out = if poisoned {
        Vec::new()
    } else {
        take_slot().unwrap_or_default()
    };
    out.clear();
    out
}

/// Recycles a `loop_step` patched-indices buffer back into the UI-thread scratch slot (bounded).
#[inline]
#[doc(hidden)] pub fn recycle_loop_patched_scratch(mut buf: Vec<u32>) {
    let depth = LOOP_PATCHED_IN_FLIGHT.try_with(Cell::get).unwrap_or(0);
    if depth == 0 {
        drop(buf);
        return;
    }
    let new_d = depth - 1;
    LOOP_PATCHED_IN_FLIGHT.try_with(|d| d.set(new_d)).ok();
    let was_poisoned = LOOP_PATCHED_POISONED.try_with(Cell::get).unwrap_or(true);
    let was_trimmed = LOOP_PATCHED_TRIMMED.try_with(Cell::get).unwrap_or(false);
    if new_d == 0 {
        LOOP_PATCHED_POISONED.try_with(|flag| flag.set(false)).ok();
        LOOP_PATCHED_TRIMMED.try_with(|flag| flag.set(false)).ok();
    }
    if was_poisoned {
        drop(buf);
        if new_d == 0 {
            let evicted = take_slot();
            drop(evicted);
        }
        return;
    }
    buf.clear();
    if buf.capacity() == 0 {
        return;
    }
    let cap_limit = if was_trimmed {
        ACTIVE_TRIM_CAP
    } else {
        MAX_RETAINED_CAP
    };
    let Ok(expected_epoch) = LOOP_PATCHED_REST_EPOCH.try_with(Cell::get) else {
        drop(buf);
        return;
    };
    if clear_and_cap_vec(&mut buf, cap_limit) > 0 {
        park_scratch(buf, expected_epoch);
    }
}

/// RAII guard for a buffer checked out via [`take_loop_patched_scratch`], ensuring early returns
/// and panic unwinds still call [`recycle_loop_patched_scratch`] so `IN_FLIGHT` stays balanced.
#[doc(hidden)] pub struct LoopPatchedGuard {
    buf: Vec<u32>,
    active: bool,
}

impl LoopPatchedGuard {
    #[inline]
    #[doc(hidden)] pub fn take() -> Self {
        Self {
            buf: take_loop_patched_scratch(),
            active: true,
        }
    }

    #[inline]
    #[doc(hidden)] pub fn into_vec(mut self) -> Vec<u32> {
        self.active = false;
        std::mem::take(&mut self.buf)
    }
}

impl std::ops::Deref for LoopPatchedGuard {
    type Target = Vec<u32>;

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.buf
    }
}

impl std::ops::DerefMut for LoopPatchedGuard {
    #[inline]
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.buf
    }
}

impl Drop for LoopPatchedGuard {
    #[inline]
    fn drop(&mut self) {
        if self.active {
            self.active = false;
            let buf = if std::thread::panicking() {
                Vec::new()
            } else {
                std::mem::take(&mut self.buf)
            };
            recycle_loop_patched_scratch(buf);
        }
    }
}

#[cfg(test)]
#[doc(hidden)] pub fn with_loop_patched_scratch_borrowed_for_test<R>(f: impl FnOnce() -> R) -> R {
    LOOP_PATCHED_SCRATCH.with(|cell| {
        let _guard = cell.borrow_mut();
        f()
    })
}

/// A loop-only step for the frame presented at `at` (`Runtime::loop_step`): the instances it
/// wrote and the seconds it stepped, or why it takes an ordinary frame. The frame clock takes
/// the step only when the runtime does.
///
/// Bracketed in [`crate::frame::profile::Phase::Paint`] so `FrameDecision::LoopOnly` instance
/// patching attributes to `FrameStage::Paint` instead of uninstrumented `FrameStage::Runtime`.
#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
#[doc(hidden)] pub fn loop_step(
    clock: &mut FrameClock,
    rt: &mut RuntimeCore,
    at: Instant,
) -> Result<(Vec<u32>, f64), &'static str> {
    let mut patched = Vec::new();
    let dt = loop_step_into(clock, rt, at, &mut patched)?;
    Ok((patched, dt))
}

/// Zero-allocation steady-state variant of `loop_step` filling caller-owned `patched`.
#[doc(hidden)] pub fn loop_step_into(
    clock: &mut FrameClock,
    rt: &mut RuntimeCore,
    at: Instant,
    patched: &mut Vec<u32>,
) -> Result<f64, &'static str> {
    let dt = at.saturating_duration_since(clock.last()).as_secs_f64();
    {
        let _paint = crate::frame::profile::Scope::new(crate::frame::profile::Phase::Paint);
        rt.loop_step_into(dt, patched)?;
    }
    clock.frame_step(at, true);
    rt.frame.set_frame_target(at);
    Ok(dt)
}

/// Variant of [`loop_step_into`] that runs a sole due non-committing app timer once outside
/// `Phase::Paint` when `loop_step` refuses with `"timer due"`, then retries the in-place patch.
/// Any fallback leaves `TimerWake::Asked` armed so the immediately following `clock_advance`
/// skips its initial poll unless another armed deadline comes due first.
#[doc(hidden)] pub fn loop_step_with_timer_poll_into(
    clock: &mut FrameClock,
    app: &mut dyn WindowApp,
    at: Instant,
    patched: &mut Vec<u32>,
) -> Result<f64, &'static str> {
    match loop_step_into(clock, app.rt_mut(), at, patched) {
        Err("timer due") => {}
        other => return other,
    }
    let Some((prev_clock, polled_at)) = app.driver(|rt, drv| rt.try_poll_due_loop_timer(drv)) else {
        return Err("timer due");
    };
    let rt = app.rt_mut();
    rt.clock = prev_clock;
    let retry = loop_step_into(clock, rt, at, patched);
    if rt.clock < polled_at {
        rt.clock = polled_at;
    }
    if retry.is_ok() {
        rt.cancel_timer_frame();
    }
    retry
}
