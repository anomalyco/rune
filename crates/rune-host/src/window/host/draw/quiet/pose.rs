//! Loop-only scratch recycling and `loop_step` entry points shared by [`super`]
//! (`Gate::QuietTimer`) and `WindowFrame`.

use crate::frame::clock::FrameClock;
use crate::runtime::RuntimeCore;
use crate::time::Instant;
use crate::window::DriverBridge;
use crate::window::host::WindowApp;

thread_local! {
    static LOOP_PATCHED_SCRATCH: std::cell::RefCell<Vec<u32>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Takes the UI-thread persistent `loop_step` patched-indices buffer (preserving capacity).
#[inline]
#[doc(hidden)] pub fn take_loop_patched_scratch() -> Vec<u32> {
    LOOP_PATCHED_SCRATCH.with(|buf| {
        let mut out = std::mem::take(&mut *buf.borrow_mut());
        out.clear();
        out
    })
}

/// Recycles a `loop_step` patched-indices buffer back into the UI-thread scratch slot (bounded).
#[inline]
#[doc(hidden)] pub fn recycle_loop_patched_scratch(mut buf: Vec<u32>) {
    buf.clear();
    if buf.capacity() > 0 && buf.capacity() <= 4096 {
        LOOP_PATCHED_SCRATCH.with(|slot| {
            let mut slot = slot.borrow_mut();
            if buf.capacity() > slot.capacity() {
                *slot = buf;
            }
        });
    }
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
