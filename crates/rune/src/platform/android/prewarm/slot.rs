//! Synchronization for the background GPU and renderer worker.
//!
//! - **Idempotent:** repeated calls to `begin_start` / `prewarm()` hit a lock-free atomic fast
//!   path and spawn at most one worker.
//! - **Zero deadlock:** [`PrewarmSlot`] never holds its mutex across GPU/renderer creation or
//!   while dropping `G`/`R` values, so wgpu drop callbacks cannot invert locks.
//! - **Panic-safe:** the worker catches unwinds and carries an RAII drop guard that transitions
//!   in-flight stages out of `Building` and wakes every waiter on the `Condvar`.
//! - **Coalescing without wrong-format stalls:** `take_renderer` waits for an in-flight worker
//!   only when `target_format == DEFAULT_FORMAT` and the `Gpu` identity matches; any format or
//!   device mismatch cancels immediately without blocking and drops the late result when done.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex};

use super::DEFAULT_FORMAT;

enum GpuStage {
    Idle,
    Building,
    Ready,
    Failed,
}

enum RendererStage<G, R> {
    Idle,
    Building { format: rune_gpu::TextureFormat, gpu: G },
    Ready { format: rune_gpu::TextureFormat, gpu: G, renderer: R },
    Done,
}

struct PrewarmState<G, R> {
    gpu: GpuStage,
    renderer: RendererStage<G, R>,
    cancelled: bool,
}

/// Thread-safe, one-shot two-stage prewarm slot (`Gpu` -> `WarmRenderer`).
pub(crate) struct PrewarmSlot<G, R> {
    started: AtomicBool,
    state: Mutex<PrewarmState<G, R>>,
    cvar: Condvar,
}

impl<G, R> PrewarmSlot<G, R> {
    pub(crate) const fn new() -> Self {
        Self {
            started: AtomicBool::new(false),
            state: Mutex::new(PrewarmState {
                gpu: GpuStage::Idle,
                renderer: RendererStage::Idle,
                cancelled: false,
            }),
            cvar: Condvar::new(),
        }
    }

    /// Transitions the slot from `Idle` to `Building` once. Subsequent calls return `false`
    /// via a lock-free atomic check so repeat `embed::prewarm()` calls are near-free.
    pub(crate) fn begin_start(&self) -> bool {
        if self.started.load(Ordering::Acquire) {
            return false;
        }
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if !matches!(s.gpu, GpuStage::Idle) || s.cancelled {
            self.started.store(true, Ordering::Release);
            return false;
        }
        s.gpu = GpuStage::Building;
        self.started.store(true, Ordering::Release);
        true
    }

    /// Marks the slot failed if spawning the prewarm background thread itself fails.
    pub(crate) fn spawn_failed(&self) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if matches!(s.gpu, GpuStage::Building) {
            s.gpu = GpuStage::Failed;
        }
        s.renderer = RendererStage::Done;
        self.cvar.notify_all();
    }

    /// Executes the two-stage background build with panic safety and zero locks held during
    /// creation or drops.
    pub(crate) fn run_worker(
        &self,
        build_gpu: impl FnOnce() -> Option<G>,
        build_renderer: impl FnOnce(&G, rune_gpu::TextureFormat) -> Option<R>,
    ) where
        G: Clone,
    {
        struct WorkerGuard<'a, G, R> {
            slot: &'a PrewarmSlot<G, R>,
            finished: bool,
        }
        impl<G, R> Drop for WorkerGuard<'_, G, R> {
            fn drop(&mut self) {
                if self.finished {
                    return;
                }
                let dropped_renderer = {
                    let mut s = self.slot.state.lock().unwrap_or_else(|e| e.into_inner());
                    if matches!(s.gpu, GpuStage::Building) {
                        s.gpu = GpuStage::Failed;
                    }
                    let prev = std::mem::replace(&mut s.renderer, RendererStage::Done);
                    self.slot.cvar.notify_all();
                    prev
                };
                drop(dropped_renderer);
            }
        }

        let mut guard = WorkerGuard { slot: self, finished: false };

        let gpu = std::panic::catch_unwind(std::panic::AssertUnwindSafe(build_gpu))
            .ok()
            .flatten();
        let Some(gpu) = gpu else {
            return;
        };

        let proceed = {
            let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if s.cancelled {
                s.gpu = GpuStage::Failed;
                s.renderer = RendererStage::Done;
                self.cvar.notify_all();
                false
            } else {
                s.gpu = GpuStage::Ready;
                s.renderer = RendererStage::Building {
                    format: DEFAULT_FORMAT,
                    gpu: gpu.clone(),
                };
                self.cvar.notify_all();
                true
            }
        };
        if !proceed {
            guard.finished = true;
            drop(gpu);
            return;
        }

        let built = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            build_renderer(&gpu, DEFAULT_FORMAT)
        }))
        .ok()
        .flatten();

        let (dropped_prev, dropped_built, dropped_gpu) = {
            let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let prev = std::mem::replace(&mut s.renderer, RendererStage::Done);
            let out = if !s.cancelled
                && matches!(prev, RendererStage::Building { .. })
                && let Some(renderer) = built
            {
                s.renderer = RendererStage::Ready {
                    format: DEFAULT_FORMAT,
                    gpu,
                    renderer,
                };
                (prev, None, None)
            } else {
                (prev, built, Some(gpu))
            };
            self.cvar.notify_all();
            out
        };
        guard.finished = true;
        drop(dropped_prev);
        drop(dropped_built);
        drop(dropped_gpu);
    }

    /// Blocks only while the background worker is still building the surfaceless `Gpu`.
    /// Returns immediately when prewarm was never started, already published a `Gpu`, or failed.
    pub(crate) fn wait_gpu(&self) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        while matches!(s.gpu, GpuStage::Building) && !s.cancelled {
            s = self.cvar.wait(s).unwrap_or_else(|e| e.into_inner());
        }
    }

    /// Consumes the prewarmed renderer if it belongs to the same `Gpu` and matches
    /// `target_format`, discarding cleanly otherwise.
    ///
    /// Waits for an in-flight prewarm ONLY when `target_format == DEFAULT_FORMAT` and the target
    /// `Gpu` matches (avoiding duplicate parallel compilation of the same shader). Mismatches
    /// cancel and return `None` immediately without blocking.
    pub(crate) fn take_renderer(
        &self,
        same_gpu: impl Fn(&G) -> bool,
        target_format: rune_gpu::TextureFormat,
        gpu_lost: bool,
    ) -> Option<R> {
        if gpu_lost {
            self.discard();
            return None;
        }
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            match &s.renderer {
                RendererStage::Ready { .. } => {
                    let prev = std::mem::replace(&mut s.renderer, RendererStage::Done);
                    drop(s);
                    let RendererStage::Ready { format, gpu, renderer } = prev else {
                        unreachable!();
                    };
                    let matched = format == target_format && same_gpu(&gpu);
                    drop(gpu);
                    return matched.then_some(renderer);
                }
                RendererStage::Building { format, gpu } => {
                    if *format == target_format && same_gpu(gpu) {
                        s = self.cvar.wait(s).unwrap_or_else(|e| e.into_inner());
                    } else {
                        s.cancelled = true;
                        self.started.store(true, Ordering::Release);
                        let prev = std::mem::replace(&mut s.renderer, RendererStage::Done);
                        self.cvar.notify_all();
                        drop(s);
                        drop(prev);
                        return None;
                    }
                }
                RendererStage::Idle => {
                    if matches!(s.gpu, GpuStage::Building) && !s.cancelled {
                        if target_format == DEFAULT_FORMAT {
                            s = self.cvar.wait(s).unwrap_or_else(|e| e.into_inner());
                        } else {
                            s.cancelled = true;
                            self.started.store(true, Ordering::Release);
                            s.renderer = RendererStage::Done;
                            self.cvar.notify_all();
                            return None;
                        }
                    } else {
                        return None;
                    }
                }
                RendererStage::Done => return None,
            }
        }
    }

    /// Cancels any in-flight prewarm and drops any retained `Gpu` / `WarmRenderer` handles
    /// outside the mutex.
    pub(crate) fn discard(&self) {
        let dropped_renderer = {
            let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
            s.cancelled = true;
            self.started.store(true, Ordering::Release);
            if matches!(s.gpu, GpuStage::Ready) {
                s.gpu = GpuStage::Failed;
            }
            let renderer = std::mem::replace(&mut s.renderer, RendererStage::Done);
            self.cvar.notify_all();
            renderer
        };
        drop(dropped_renderer);
    }
}
