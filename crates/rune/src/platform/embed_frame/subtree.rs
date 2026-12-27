//! Shared GPU `Tx::capture_subtree` polling, submission, and teardown helpers for embedded
//! (`LayerHost`, `ErasedLayerHost`) and Android GPU page hosts.
//!
//! Vulkan (and other explicit-poll backends) only run buffer-map readback callbacks while the
//! device is polled, so an idle page would never receive its capture result without background
//! polling. A single process-wide worker thread waits for submitted GPU work and wakes the host;
//! spawning a thread per capture is avoided because the Android emulator's Vulkan driver retains
//! several megabytes per thread that ever called it, even after the thread exits.

#![forbid(unsafe_code)]

use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use crate::render::subtree_readback::SubtreeReadbackQueue;
use crate::render::{Gpu, Renderer};
use crate::runtime::{RuntimeCore, Waker};

const POLL_WAIT_SLICE: Duration = Duration::from_secs(5);
const POLL_MAX_SLICES: usize = 6;

type PollJob = (Arc<Gpu>, Waker);

static POLL_TX: Mutex<Option<mpsc::Sender<PollJob>>> = Mutex::new(None);

fn spawn_poll_worker() -> Option<mpsc::Sender<PollJob>> {
    let (tx, rx) = mpsc::channel::<PollJob>();
    let spawned = std::thread::Builder::new()
        .name("rune-subtree-poll".into())
        .spawn(move || {
            while let Ok((gpu, wake)) = rx.recv() {
                for _ in 0..POLL_MAX_SLICES {
                    if gpu.is_lost() {
                        break;
                    }
                    let wait = rune_gpu::PollType::Wait {
                        submission_index: None,
                        timeout: Some(POLL_WAIT_SLICE),
                    };
                    match rune_gpu::health::poll(&gpu.device, wait) {
                        Ok(_) | Err(rune_gpu::health::PollFailed::Lost) => break,
                        Err(rune_gpu::health::PollFailed::Wait(_)) => continue,
                    }
                }
                wake();
            }
        });
    spawned.ok().map(|_| tx)
}

fn enqueue_poll(gpu: Arc<Gpu>, wake: Waker) -> bool {
    let mut guard = POLL_TX.lock().unwrap_or_else(|e| e.into_inner());
    let mut job = (gpu, wake);
    if let Some(tx) = guard.as_ref() {
        match tx.send(job) {
            Ok(()) => return true,
            Err(err) => {
                job = err.0;
                *guard = None;
            }
        }
    }
    let Some(tx) = spawn_poll_worker() else {
        return false;
    };
    let ok = tx.send(job).is_ok();
    if ok {
        *guard = Some(tx);
    }
    ok
}

/// Polls completed GPU subtree readbacks and delivers them into `rt` before its next frame step.
#[inline]
pub(crate) fn poll(
    rt: &mut RuntimeCore,
    queue: &mut SubtreeReadbackQueue,
    gpu: Option<&Gpu>,
) -> bool {
    if queue.is_empty() {
        return false;
    }
    let completed = queue.poll(gpu.map(|g| &g.device), gpu.is_some_and(Gpu::is_lost));
    rt.resolve_subtree_captures(completed)
}

/// Submits any pending `Tx::capture_subtree` requests on `gpu` after a frame completes and
/// schedules the shared background poll worker when readbacks remain in flight.
///
/// Returns `true` when the host should schedule another frame immediately (either because a
/// request resolved synchronously or because the background poll worker could not be spawned).
pub(crate) fn submit(
    rt: &mut RuntimeCore,
    queue: &mut SubtreeReadbackQueue,
    gpu: &Arc<Gpu>,
    renderer: &mut Renderer,
    wake: &Waker,
) -> bool {
    if !rt.has_pending_subtree_captures() {
        return false;
    }
    let cb_wake = Arc::clone(wake);
    let mut needs_redraw = crate::render::runtime_hooks::submit_gpu_subtree_captures(
        rt,
        queue,
        gpu,
        renderer,
        move || cb_wake(),
    );
    if !queue.is_empty() && !enqueue_poll(Arc::clone(gpu), Arc::clone(wake)) {
        needs_redraw = true;
    }
    needs_redraw
}

/// Post-frame hook shared by embedded and Android GPU hosts: fails in-flight and pending captures
/// on device loss, or submits queued captures once `rt` has a built tree and a live surface.
#[inline]
pub(crate) fn after_frame(
    rt: &mut RuntimeCore,
    queue: &mut SubtreeReadbackQueue,
    gpu: &Arc<Gpu>,
    renderer: &mut Renderer,
    wake: &Waker,
    can_submit: bool,
    animating: &mut bool,
) {
    if gpu.is_lost() {
        fail(rt, queue, "GPU device lost");
        return;
    }
    if can_submit && rt.tree.built && submit(rt, queue, gpu, renderer, wake) {
        *animating = true;
    }
}

/// Fails all in-flight and pending subtree captures with `reason`.
#[inline]
pub(crate) fn fail(rt: &mut RuntimeCore, queue: &mut SubtreeReadbackQueue, reason: &str) {
    crate::render::runtime_hooks::fail_gpu_subtree_captures(rt, queue, reason);
}
