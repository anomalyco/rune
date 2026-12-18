//! Hand-over pixel drift readback, GPU queue completion barriers, and WebGL2 `requestAnimationFrame`
//! sync polling.

use std::{cell::{Cell, RefCell}, rc::Rc, time::Duration};
use wasm_bindgen::JsCast;
use rune_window::event_loop::EventLoopProxy;
use crate::time::Instant;
use super::{Wake, gpu::GpuSide};

/// The GPU's hand-over frame, copied where the CPU can read it.
pub(super) struct Readback {
    pub(super) buffer: rune_staging::OwnedBuffer,
    pub(super) row: u32,
    pub(super) size: (u32, u32),
    /// The canvas's format is RGBA (the CPU paints BGRA).
    pub(super) rgba: bool,
    /// Present only on backends whose `map_async` needs explicit `Device::poll` (WebGL2).
    pub(super) poll_device: Option<rune_gpu::Device>,
}

impl Readback {
    /// Counts the pixels of `cpu` (BGRA, `size.0 * 4` bytes a row) this frame drew otherwise, and
    /// appends `[differing, of, max]` to `globalThis.__runeDrift` once the copy is mapped.
    pub(super) fn count(self, cpu: Vec<u8>) {
        let Readback { buffer, row, size: (w, h), rgba, poll_device } = self;
        let buffer = Rc::new(buffer.into_inner());
        let done = Rc::new(Cell::new(false));
        let state = PageOnly((buffer.clone(), done.clone()));
        buffer.slice(..).map_async(rune_gpu::MapMode::Read, move |result| {
            let PageOnly((mapped, mark_done)) = &state;
            mark_done.set(true);
            if result.is_err() {
                mapped.destroy();
                return;
            }
            let (mut differing, mut max) = (0u32, 0u8);
            let mut bbox = [u32::MAX, u32::MAX, 0u32, 0u32];
            let mut worst = [0u32; 8];
            {
                let Ok(gpu) = mapped.slice(..).get_mapped_range() else {
                    mapped.destroy();
                    return;
                };
                for y in 0..h as usize {
                    let g = &gpu[y * row as usize..y * row as usize + w as usize * 4];
                    let c = &cpu[y * w as usize * 4..(y + 1) * w as usize * 4];
                    for (x, (p, q)) in c.chunks_exact(4).zip(g.chunks_exact(4)).enumerate() {
                        let q = if rgba { [q[2], q[1], q[0]] } else { [q[0], q[1], q[2]] };
                        let d = p[..3].iter().zip(&q).map(|(x, y)| x.abs_diff(*y)).max().unwrap_or(0);
                        if d > 1 {
                            let (x, y) = (x as u32, y as u32);
                            bbox = [bbox[0].min(x), bbox[1].min(y), bbox[2].max(x + 1), bbox[3].max(y + 1)];
                        }
                        if d > max { worst = [x as u32, y as u32, u32::from(p[2]), u32::from(p[1]), u32::from(p[0]), u32::from(q[2]), u32::from(q[1]), u32::from(q[0])]; }
                        if d > 0 { differing += 1; max = max.max(d); }
                    }
                }
            }
            mapped.unmap();
            mapped.destroy();
            let Ok(list) = js_sys::Reflect::get(&js_sys::global(), &"__runeDrift".into()) else { return };
            if !js_sys::Array::is_array(&list) { return; }
            let list: js_sys::Array = list.unchecked_into();
            let row = js_sys::Array::of3(&differing.into(), &(w * h).into(), &max.into());
            for v in bbox.into_iter().chain(worst) { row.push(&v.into()); }
            list.push(&row);
        });
        if let Some(device) = poll_device {
            poll_until_done(device, &done, FINISH_LIMIT, None);
        }
    }
}

/// Whether the page asked for the hand-over's drift (`globalThis.__runeDrift`, an array).
pub(super) fn drift_wanted() -> bool {
    js_sys::Reflect::get(&js_sys::global(), &"__runeDrift".into()).is_ok_and(|v| js_sys::Array::is_array(&v))
}

/// Keeps an active `on_submitted_work_done` callback barrier alive. Dropping it cancels any
/// further WebGL2 rAF polling for that barrier and suppresses stale wake delivery.
pub(super) struct DoneBarrier {
    done: Rc<Cell<bool>>,
}

impl DoneBarrier {
    pub(super) fn is_done(&self) -> bool {
        self.done.get()
    }
}

impl Drop for DoneBarrier {
    fn drop(&mut self) {
        // The queue callback retains its own `Rc` clone until it runs or the device drops, so
        // flip the shared flag here to cancel any pending `poll_until_done` animation frame.
        self.done.set(true);
    }
}

/// A barrier the GPU's queue marks done once the work submitted so far finishes, waking the loop.
/// On WebGL2 (`wgpu-core`), schedules non-blocking `Device::poll(PollType::Poll)` checks on
/// `requestAnimationFrame` via `GlSyncPoll` until the callback fires or `FINISH_LIMIT` of active
/// animation-frame polling passes; on WebGPU the browser resolves it from its task queue.
pub(super) fn when_done(side: &GpuSide, proxy: &EventLoopProxy<Wake>, event: Wake) -> DoneBarrier {
    when_done_with_timeout(side, proxy, event, None)
}

/// Like [`when_done`], and sends `timeout` on `proxy` if WebGL2 polling exhausts `FINISH_LIMIT`
/// of active animation-frame polling without the barrier resolving.
pub(super) fn when_done_or_timeout(
    side: &GpuSide,
    proxy: &EventLoopProxy<Wake>,
    event: Wake,
    timeout: Wake,
) -> DoneBarrier {
    when_done_with_timeout(side, proxy, event, Some((proxy.clone(), timeout)))
}

fn when_done_with_timeout(
    side: &GpuSide,
    proxy: &EventLoopProxy<Wake>,
    event: Wake,
    on_timeout: Option<(EventLoopProxy<Wake>, Wake)>,
) -> DoneBarrier {
    let done = Rc::new(Cell::new(false));
    let set = PageOnly((done.clone(), proxy.clone()));
    side.gpu.queue.on_submitted_work_done(move || {
        let PageOnly((done, proxy)) = &set;
        if !done.replace(true) {
            proxy.send_event(event).ok();
        }
    });
    if super::web_math::needs_device_poll(side.backend) {
        poll_until_done(side.gpu.device.clone(), &done, FINISH_LIMIT, on_timeout);
    }
    DoneBarrier { done }
}

/// Drives `wgpu-core` callbacks on WebGL2 from `requestAnimationFrame` turns (WebGL2 sync
/// objects only transition to `SIGNALED` across browser turns, and polling on rAF stays
/// phase-locked to display vsync instead of drifting on a fixed timer). Anchors `timeout` on the
/// first delivered animation frame and always polls before stopping on timeout, sending
/// `on_timeout` when `timeout` expires without completion or a device error.
pub(super) fn poll_until_done(
    device: rune_gpu::Device,
    flag: &Rc<Cell<bool>>,
    timeout: Duration,
    on_timeout: Option<(EventLoopProxy<Wake>, Wake)>,
) {
    use super::web_math::handover_machine::{GlSyncPoll, GlSyncPollEffect, GlSyncPollEvent};

    struct PollLoop {
        device: rune_gpu::Device,
        weak: std::rc::Weak<Cell<bool>>,
        on_timeout: Option<(EventLoopProxy<Wake>, Wake)>,
        seq: RefCell<crate::machine::Seq>,
        state: RefCell<GlSyncPoll>,
    }

    fn apply(lp: &Rc<PollLoop>, effects: crate::machine::Effects<GlSyncPollEffect>) {
        for effect in effects {
            match effect {
                GlSyncPollEffect::RequestAnimationFrame { attempt } => {
                    if super::panic_hook::is_panicked() { return; }
                    let Some(window) = web_sys::window() else { return };
                    let lp_cb = std::panic::AssertUnwindSafe(Rc::clone(lp));
                    let cleanup_slot: Rc<RefCell<Option<super::panic_hook::CleanupGuard>>> = Rc::default();
                    let cb_slot = std::panic::AssertUnwindSafe(Rc::clone(&cleanup_slot));
                    let cb = wasm_bindgen::closure::Closure::once_into_js(move || {
                        let std::panic::AssertUnwindSafe(cb_slot) = cb_slot;
                        let std::panic::AssertUnwindSafe(lp_cb) = lp_cb;
                        let _ = cb_slot.borrow_mut().take();
                        if super::panic_hook::is_panicked() { return; }
                        let event = match lp_cb.weak.upgrade() {
                            Some(flag) if !flag.get() => {
                                GlSyncPollEvent::AnimationFrame { attempt, now: Instant::now() }
                            }
                            _ => GlSyncPollEvent::Cancel,
                        };
                        let eff = lp_cb.state.borrow_mut().step(&mut lp_cb.seq.borrow_mut(), event);
                        apply(&lp_cb, eff);
                    });
                    match window.request_animation_frame(cb.unchecked_ref()) {
                        Ok(raf_id) => {
                            let cleanup_win = window.clone();
                            *cleanup_slot.borrow_mut() = Some(super::panic_hook::register_cleanup(move || {
                                cleanup_win.cancel_animation_frame(raf_id).ok();
                            }));
                        }
                        Err(_) => {
                            let _ = lp.state.borrow_mut().step(&mut lp.seq.borrow_mut(), GlSyncPollEvent::Cancel);
                        }
                    }
                }
                GlSyncPollEffect::PollDevice { attempt } => {
                    let device_error = lp.device.poll(rune_gpu::PollType::Poll).is_err();
                    let completed = lp.weak.upgrade().is_none_or(|flag| flag.get());
                    let eff = lp.state.borrow_mut().step(
                        &mut lp.seq.borrow_mut(),
                        GlSyncPollEvent::Polled {
                            attempt,
                            completed,
                            device_error,
                            now: Instant::now(),
                        },
                    );
                    apply(lp, eff);
                }
                GlSyncPollEffect::TimedOut => {
                    if let Some((proxy, wake)) = &lp.on_timeout {
                        if lp.weak.upgrade().is_some_and(|flag| !flag.get()) {
                            proxy.send_event(*wake).ok();
                        }
                    }
                }
            }
        }
    }

    let lp = Rc::new(PollLoop {
        device,
        weak: Rc::downgrade(flag),
        on_timeout,
        seq: RefCell::new(crate::machine::Seq::default()),
        state: RefCell::new(GlSyncPoll::default()),
    });
    let eff = lp.state.borrow_mut().step(
        &mut lp.seq.borrow_mut(),
        GlSyncPollEvent::Start { timeout },
    );
    apply(&lp, eff);
}

/// A value moved into a callback wgpu wants `Send`. In a page that callback runs on the page's
/// one thread, from a promise.
pub(super) struct PageOnly<T>(pub(super) T);
// SAFETY: wasm32 without threads: there is one thread, and every callback runs on it.
#[allow(unsafe_code)]
unsafe impl<T> Send for PageOnly<T> {}

/// How long the GPU's hand-over frame may take to finish before the page stays on the CPU.
pub(super) const FINISH_LIMIT: Duration = super::web_math::handover_machine::FINISH_LIMIT;
