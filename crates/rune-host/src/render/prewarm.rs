//! `prewarm_gpu`'s thread and the slot a window takes its result from.

use super::{Gpu, Renderer, warm_machine::ShutdownOutcome, warmup::WarmRenderer};
use crate::compose::GpuHandle;
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::thread::JoinHandle;
use std::time::Duration;

/// A Mac window's target format (`surface_config`), which blends in sRGB space unless the
/// app turns that off, so the window renders with the pipeline compiled here.
const FORMAT: rune_gpu::TextureFormat = rune_gpu::TextureFormat::Bgra8Unorm;

/// Declared with `renderer` before `gpu` so `WarmRenderer` (`effect_warm`, `pinned_building`)
/// cancels and joins background workers strictly before `Gpu` (`DevicePipelineGuard`,
/// `wgpu::Device`) tears down.
#[doc(hidden)] pub struct Prewarmed {
    #[doc(hidden)] pub renderer: WarmRenderer,
    #[doc(hidden)] pub gpu: Gpu,
}

#[derive(Default)]
#[doc(hidden)] pub enum State {
    #[default]
    Idle,
    Running(JoinHandle<Option<Prewarmed>>, crate::CpuFirst),
    Done,
}

#[doc(hidden)] pub struct Slot {
    state: Mutex<State>,
    active: Mutex<usize>,
    changed: Condvar,
}

impl Slot {
    #[doc(hidden)] pub const fn new() -> Self {
        Self {
            state: Mutex::new(State::Idle),
            active: Mutex::new(0),
            changed: Condvar::new(),
        }
    }

    #[doc(hidden)] pub fn start_for(&self, mode: crate::CpuFirst) {
        self.start_for_with(
            mode,
            || (crate::env::var("RUNE_CPU_FIRST"), crate::gpu::pick::env_policy()),
            crate::platform::macos::has_metal_device_for,
        );
    }

    #[doc(hidden)] pub fn start_for_with(
        &self,
        mode: crate::CpuFirst,
        read_config: impl FnOnce() -> (Option<String>, crate::gpu::fallback::Policy),
        has_metal_device: impl FnOnce(crate::CpuFirst) -> bool + Send + 'static,
    ) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if !matches!(*state, State::Idle) {
            return;
        }
        let is_global = std::ptr::eq(self, &GLOBAL);
        let (env, policy) = read_config();
        let resolved = mode.resolve(env.as_deref());
        // Check only zero-cost non-probing skips on the caller thread (`CpuFirst::Only` /
        // `RUNE_CPU_FIRST=only`) so no worker spawns for CPU-only launches, while deferring the
        // Metal/IOKit device probe onto `rune-gpu-prewarm`.
        let skip = cfg!(feature = "cpu-boot")
            && super::device::should_skip_macos_prewarm(
                mode,
                env.as_deref(),
                policy,
                || true,
            );
        if skip {
            if is_global {
                let generation = PREPARED.begin();
                PREPARED.failed(generation);
            }
            *state = State::Done;
            return;
        }
        // This prewarm's turn: a handle a superseded thread makes later is ignored.
        let generation = if is_global { PREPARED.begin() } else { 0 };
        if is_global {
            *self.active.lock().unwrap_or_else(|e| e.into_inner()) += 1;
        }
        let thread = std::thread::Builder::new()
            .name("rune-gpu-prewarm".into())
            .spawn(move || {
                crate::platform::macos::launch::interactive();
                struct ActiveGuard(bool);
                impl Drop for ActiveGuard {
                    fn drop(&mut self) {
                        if self.0 {
                            let mut active =
                                GLOBAL.active.lock().unwrap_or_else(|e| e.into_inner());
                            *active = active.saturating_sub(1);
                            if *active == 0 {
                                GLOBAL.changed.notify_all();
                            }
                        }
                    }
                }
                let _guard = ActiveGuard(is_global);
                rune_objc::autoreleasepool(|| {
                    let failed = || {
                        if is_global {
                            PREPARED.failed(generation)
                        }
                    };
                    if cfg!(feature = "cpu-boot")
                        && super::device::should_skip_macos_prewarm(
                            mode,
                            env.as_deref(),
                            policy,
                            || has_metal_device(resolved),
                        )
                    {
                        failed();
                        return None;
                    }
                    super::gpu_events::starting();
                    #[cfg(all(target_vendor = "apple", not(feature = "metal-backend"), not(feature = "wgpu-metal-fallback")))]
                    {
                        let _ = resolved;
                        failed();
                        None
                    }
                    #[cfg(any(not(target_vendor = "apple"), feature = "metal-backend", feature = "wgpu-metal-fallback"))]
                    {
                        #[cfg(all(target_vendor = "apple", feature = "metal-backend", not(feature = "wgpu-metal-fallback")))]
                        if !crate::gpu::metal::enabled() {
                            failed();
                            return None;
                        }
                        let Ok(gpu) = crate::window::macos::with_intel_deferral(resolved, || {
                            Gpu::try_for_display(Gpu::instance(), rune_gpu::Features::empty())
                        }) else {
                            failed();
                            return None;
                        };
                        #[cfg(any(test, feature = "test-hooks"))]
                        let loads_before = super::metallib::thread_loads();
                        let Ok(mut renderer) = Renderer::try_new_warm(&gpu.device, FORMAT) else {
                            failed();
                            return None;
                        };
                        renderer.device_key = gpu.device_key();
                        if is_global {
                            PREPARED.made(generation, gpu.handle(gpu.device_key()));
                        }
                        #[cfg(any(test, feature = "test-hooks"))]
                        if super::metallib::metallib_enabled() {
                            assert_eq!(
                                super::metallib::thread_loads(),
                                loads_before + 1,
                                "prewarm_gpu loads the precompiled metallib"
                            );
                        }
                        Some(Prewarmed { renderer, gpu })
                    }
                })
            });
        *state = match thread {
            Ok(thread) => State::Running(thread, mode),
            Err(_) => {
                if is_global {
                    PREPARED.failed(generation);
                    let mut active = self.active.lock().unwrap_or_else(|e| e.into_inner());
                    *active = active.saturating_sub(1);
                    if *active == 0 {
                        self.changed.notify_all();
                    }
                }
                State::Done
            }
        };
    }

    #[doc(hidden)] pub fn take(&self) -> Option<(Gpu, Renderer)> {
        let state = std::mem::replace(
            &mut *self.state.lock().unwrap_or_else(|e| e.into_inner()),
            State::Done,
        );
        let State::Running(thread, _) = state else {
            return None;
        };
        thread
            .join()
            .ok()
            .flatten()
            .map(|Prewarmed { renderer, gpu }| (gpu, Renderer::from_warm(renderer)))
    }

    /// Starts a new thread if one is working; that one drops its result when it finishes.
    #[doc(hidden)] pub fn restart(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mode = match *state {
            State::Running(_, mode) => mode,
            _ => return,
        };
        *state = State::Idle;
        drop(state);
        self.start_for(mode);
    }

    /// The thread, if still working, drops its result when it finishes.
    #[doc(hidden)] pub fn discard(&self) {
        let state = std::mem::replace(
            &mut *self.state.lock().unwrap_or_else(|e| e.into_inner()),
            State::Done,
        );
        drop(state);
    }

    /// Discards any unclaimed prewarm and waits up to `timeout` for in-flight prewarm threads
    /// to exit before process teardown.
    #[doc(hidden)] pub fn shutdown(&self, timeout: Duration) -> ShutdownOutcome {
        self.discard();
        let deadline = crate::time::now() + timeout;
        let mut active = self.active.lock().unwrap_or_else(|e| e.into_inner());
        while *active > 0 {
            let now = crate::time::now();
            if now >= deadline {
                return ShutdownOutcome::TimedOut { remaining: *active };
            }
            active = self
                .changed
                .wait_timeout(active, deadline - now)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        ShutdownOutcome::Drained
    }

    #[doc(hidden)] pub fn reopen(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if matches!(*state, State::Done)
            && *self.active.lock().unwrap_or_else(|e| e.into_inner()) == 0
        {
            *state = State::Idle;
        }
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn is_done(&self) -> bool {
        matches!(*self.state.lock().unwrap_or_else(|e| e.into_inner()), State::Done)
    }
}

/// What `prewarm_gpu_with` asks to run with the prewarmed device.
#[doc(hidden)] pub type Prepare = Box<dyn FnOnce(GpuHandle) + Send>;

/// The latest prewarmed device's handle, or what waits for the first (`prewarm_gpu_with`). Each
/// waiting `Prepare` runs on a thread of its own, so a long one never holds up the window that
/// joins the prewarm thread. Each prewarm has a generation: only the current one's thread hands
/// out its handle, and a new, discarded or cancelled one forgets the last handle.
#[doc(hidden)] pub struct Prepared(Mutex<(Handle, u64)>);

#[doc(hidden)] pub enum Handle {
    Unmade(Vec<Prepare>),
    Made(GpuHandle),
}

impl Prepared {
    #[doc(hidden)] pub const fn new() -> Self {
        Prepared(Mutex::new((Handle::Unmade(Vec::new()), 0)))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, (Handle, u64)> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Runs `prepare` with the handle: now if a device was made, else once one is.
    #[doc(hidden)] pub fn add(&self, prepare: Prepare) {
        let ready = {
            let mut state = self.lock();
            match &mut state.0 {
                Handle::Made(gpu) => Some((prepare, gpu.clone())),
                Handle::Unmade(waiting) => {
                    waiting.push(prepare);
                    None
                }
            }
        };
        if let Some((prepare, gpu)) = ready {
            run(prepare, gpu);
        }
    }

    /// A prewarm starts: the last handle is forgotten (what waits keeps waiting) and this one's
    /// generation returned.
    #[doc(hidden)] pub fn begin(&self) -> u64 {
        self.forget(false)
    }

    /// The prewarm is discarded (`drop_waiting`: cancelled or shut down, so what waits is
    /// dropped without running): a handle its thread makes later is ignored.
    #[doc(hidden)] pub fn forget(&self, drop_waiting: bool) -> u64 {
        let mut state = self.lock();
        state.1 += 1;
        let dropped = if drop_waiting || matches!(state.0, Handle::Made(_)) {
            std::mem::replace(&mut state.0, Handle::Unmade(Vec::new()))
        } else {
            Handle::Unmade(Vec::new())
        };
        let generation = state.1;
        drop(state);
        drop(dropped);
        generation
    }

    /// Prewarm `generation` made its device: what waits gets its handle, and so does what comes
    /// later. A superseded prewarm's handle is ignored.
    #[doc(hidden)] pub fn made(&self, generation: u64, gpu: GpuHandle) {
        let mut state = self.lock();
        if state.1 != generation {
            return;
        }
        let before = std::mem::replace(&mut state.0, Handle::Made(gpu.clone()));
        drop(state);
        if let Handle::Unmade(waiting) = before {
            for prepare in waiting {
                run(prepare, gpu.clone());
            }
        }
    }

    /// Prewarm `generation` made no device: what waits is dropped without running.
    #[doc(hidden)] pub fn failed(&self, generation: u64) {
        let mut state = self.lock();
        if state.1 != generation {
            return;
        }
        let dropped = match &mut state.0 {
            Handle::Unmade(waiting) => std::mem::take(waiting),
            Handle::Made(_) => Vec::new(),
        };
        drop(state);
        drop(dropped);
    }
}

fn run(prepare: Prepare, gpu: GpuHandle) {
    std::thread::Builder::new()
        .name("rune-gpu-prepare".into())
        .spawn(move || prepare(gpu))
        .ok();
}

static GLOBAL: Slot = Slot::new();
static PREPARED: Prepared = Prepared::new();
/// The device a live window or overlay surface draws with on macOS, for shared-device children
/// such as native `PopupHost` panels.
static LIVE: Mutex<Weak<Gpu>> = Mutex::new(Weak::new());

#[doc(hidden)] pub fn surface_gpu(gpu: &Arc<Gpu>) {
    *LIVE.lock().unwrap_or_else(|e| e.into_inner()) = Arc::downgrade(gpu);
}

#[doc(hidden)] pub fn live() -> Option<Arc<Gpu>> {
    LIVE.lock()
        .unwrap_or_else(|e| e.into_inner())
        .upgrade()
        .filter(|gpu| !gpu.is_lost())
}

#[doc(hidden)] pub fn start() {
    start_for(crate::CpuFirst::Auto);
}
#[doc(hidden)] pub fn start_for(mode: crate::CpuFirst) {
    GLOBAL.start_for(mode);
}
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn start_global_for_with(
    mode: crate::CpuFirst,
    env: Option<String>,
    policy: crate::gpu::fallback::Policy,
    has_metal_device: impl FnOnce(crate::CpuFirst) -> bool + Send + 'static,
) {
    GLOBAL.start_for_with(mode, || (env, policy), has_metal_device);
}
#[doc(hidden)] pub fn take() -> Option<(Gpu, Renderer)> {
    GLOBAL.take()
}
#[doc(hidden)] pub fn restart() {
    GLOBAL.restart();
}
#[cfg_attr(any(test, feature = "test-hooks"), allow(dead_code))]
#[doc(hidden)] pub fn discard() {
    GLOBAL.discard();
    PREPARED.forget(false);
}
#[doc(hidden)] pub fn cancel() {
    GLOBAL.discard();
    PREPARED.forget(true);
}
#[doc(hidden)] pub fn shutdown(timeout: Duration) -> ShutdownOutcome {
    // Mark the slot Done before dropping waiting prepare callbacks so a concurrent take() or
    // start() cannot adopt a device whose prewarm_gpu_with callbacks were already discarded.
    GLOBAL.discard();
    PREPARED.forget(true);
    GLOBAL.shutdown(timeout)
}
#[doc(hidden)] pub fn reopen() {
    GLOBAL.reopen();
}
#[doc(hidden)] pub fn prepare(prepare: Prepare) {
    PREPARED.add(prepare);
}
