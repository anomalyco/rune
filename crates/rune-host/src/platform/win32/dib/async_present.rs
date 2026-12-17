//! Off-thread Win32 GDI `PresentWorker` with double-DIB `UploadPlan` RAM synchronization.
//!
//! Keeps `back: Dib` owned by the UI thread for `CpuPainter` and moves `front: Dib` onto a
//! dedicated `PresentWorker` thread for `GetDC` + single atomic clipped `BitBlt` + `GdiFlush` +
//! `ReleaseDC`. An explicit `Idle | Presenting` state machine (`dib::sync`) bounds in-flight work
//! to one frame, guarantees zero concurrent access to `front`, detaches `front`'s worker-created
//! memory `HDC` back on the `PresentWorker` thread before teardown, and joins the worker strictly
//! before `DestroyWindow`.

#![allow(unsafe_code)]

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use rune_win32::Win32::Foundation::HWND;
use rune_win32::Win32::Graphics::Gdi::InvalidateRect;

use super::{Blit, Dib, PresentOutcome, damage, free_later, sync};
use crate::frame::present_worker::PresentWorker;
use crate::render::cpu_boot::UploadPlan;

/// `Send` wrapper for a live `HWND` used solely by the per-window `PresentWorker`.
#[derive(Clone, Copy)]
struct SendHwnd(HWND);

impl SendHwnd {
    /// Extracts the raw `HWND` by consuming `self` so Rust 2024 `move ||` closures capture
    /// `SendHwnd` rather than performing a disjoint capture of the `!Send` `*mut c_void` field.
    #[inline]
    fn get(self) -> HWND {
        self.0
    }
}

// SAFETY: `SendHwnd` is used on the single per-window `PresentWorker` thread strictly for
// `GetDC`/`BitBlt`/`GdiFlush`/`ReleaseDC` (and `InvalidateRect` on rare `BitBlt` failure). None
// of those calls send synchronous window messages, `GetDC`/`ReleaseDC` stay paired on the worker
// thread, and `AsyncPresenter::drop` / `shutdown_free_later` joins the worker thread strictly
// before `DestroyWindow` (including `Win::drop`, fast-close `destroy_window_now`, and fast-exit
// `destroy_own_windows`).
unsafe impl Send for SendHwnd {}

#[doc(hidden)] pub struct CompletedPresent {
    front: Dib,
    outcome: PresentOutcome,
}

/// Worker thread + completion slot. Declaration order is critical: `worker` drops first (joining
/// the thread) before `completed` drops any returned `front: Dib`.
#[doc(hidden)] pub struct WorkerChannel {
    worker: PresentWorker,
    completed: Arc<Mutex<Option<CompletedPresent>>>,
    failed_wake: Arc<AtomicBool>,
}

/// Result of attempting off-thread presentation in [`AsyncPresenter::present_async`].
enum AsyncAttempt {
    /// Frame was handled (empty damage or dispatched off-thread).
    Done(PresentOutcome),
    /// Off-thread present could not run; fall back synchronously (`promote_full` forces
    /// `Blit::All` because a prior async `BitBlt` failed).
    Fallback { promote_full: bool },
}

/// Double-DIB off-thread Win32 GDI presenter (`back: Dib` -> RAM `UploadPlan` sync -> `front: Dib`
/// -> `PresentWorker` single atomic `BitBlt`).
///
/// Lazily allocates its worker thread and `front` DIB on the first steady-state dirty-rect frame
/// so single-frame windows and fast GPU handovers pay zero startup or memory overhead.
#[derive(Default)]
#[doc(hidden)] pub struct AsyncPresenter {
    state: sync::PresentState,
    back_gen: u64,
    wake: Option<Arc<dyn Fn() + Send + Sync>>,
    channel: Option<WorkerChannel>,
    front: Option<Dib>,
}

impl AsyncPresenter {
    /// Creates a lazy presenter that wakes the UI event loop via `wake` when an off-thread
    /// `BitBlt` fails so idle windows still recover even if `WM_PAINT` swallows `InvalidateRect`.
    #[doc(hidden)] pub fn with_wake(wake: Arc<dyn Fn() + Send + Sync>) -> Self {
        let mut this = Self::default();
        this.wake = Some(wake);
        this
    }

    /// Consumes a pending off-thread `BitBlt` failure wake flag posted to the UI event loop.
    #[doc(hidden)] pub fn take_failed_wake(&self) -> bool {
        self.channel
            .as_ref()
            .is_some_and(|ch| ch.failed_wake.swap(false, Ordering::AcqRel))
    }

    /// Waits for any in-flight worker job and reclaims `self.front` + whether it failed.
    fn wait_and_reclaim(&mut self) -> bool {
        let Some(channel) = self.channel.as_mut() else {
            return false;
        };
        channel.worker.wait();
        channel.failed_wake.store(false, Ordering::Release);
        let completed = {
            let mut guard = channel.completed.lock().unwrap_or_else(|e| e.into_inner());
            guard.take()
        };
        match completed {
            Some(CompletedPresent { front, outcome }) => {
                self.front = Some(front);
                outcome == PresentOutcome::Failed
            }
            None => true,
        }
    }

    /// Detaches `front`'s worker-created memory `HDC` on the `PresentWorker` thread while that
    /// thread is still alive so `DeleteDC` always executes on its creating thread, leaving only
    /// process-owned `HBITMAP`/`HRGN` handles for `Drop` or `free_later`.
    fn detach_front_dc_on_worker(&mut self) {
        let Some(mut front) = self.front.take() else {
            return;
        };
        if front.dc().is_null() {
            self.front = Some(front);
            return;
        }
        let Some(channel) = self.channel.as_mut() else {
            self.front = Some(front);
            return;
        };
        let completed = Arc::clone(&channel.completed);
        channel.worker.run(move || {
            front.detach_dc();
            let mut guard = completed.lock().unwrap_or_else(|e| e.into_inner());
            *guard = Some(CompletedPresent {
                front,
                outcome: PresentOutcome::Empty,
            });
        });
        let _ = self.wait_and_reclaim();
    }

    /// Records that `back` was mutated by a non-empty paint so incremental `front` sync tracks
    /// consecutive generations accurately.
    #[inline]
    #[doc(hidden)] pub fn note_back_painted(&mut self, changed: bool) {
        if changed {
            self.back_gen = self.back_gen.wrapping_add(1);
        }
    }

    /// Reclaims any completed/in-flight off-thread `BitBlt`, transitioning `Presenting -> Idle`.
    /// Returns `true` if the reclaimed async `BitBlt` failed (so the caller forces `Blit::All`).
    #[doc(hidden)] pub fn collect_completed(&mut self) -> bool {
        if !matches!(self.state, sync::PresentState::Presenting { .. }) {
            return false;
        }
        let failed = self.wait_and_reclaim();
        let effects = sync::step_present(&mut self.state, sync::PresentEvent::Completed { failed });
        debug_assert!(effects.is_empty());
        failed
    }

    /// Waits until the worker is idle (before synchronous `BitBlt`, resize, handover, or drop).
    /// Returns `true` if a drained async `BitBlt` failed.
    fn drain(&mut self, invalidate_front: bool) -> bool {
        let mut failed = false;
        for effect in sync::step_present(
            &mut self.state,
            sync::PresentEvent::Drain { invalidate_front },
        ) {
            if effect == sync::PresentEffect::WaitWorker {
                failed |= self.wait_and_reclaim();
                if failed {
                    self.state = sync::PresentState::Idle { synced: None };
                }
            }
        }
        failed
    }

    /// Drains any in-flight present, detaches the worker-owned DC, and frees the front DIB
    /// off-thread after `back` is replaced.
    #[doc(hidden)] pub fn reset_front_free_later(&mut self) {
        let _ = self.drain(true);
        self.detach_front_dc_on_worker();
        if let Some(old_front) = self.front.take() {
            free_later(old_front);
        }
    }

    /// Drains any in-flight present, detaches the worker-owned DC on the worker thread, joins the
    /// worker thread, and frees the front DIB off-thread (GPU handover, fast-close, fast-exit).
    #[doc(hidden)] pub fn shutdown_free_later(&mut self) {
        if !std::thread::panicking() {
            let _ = self.drain(true);
            self.detach_front_dc_on_worker();
        }
        self.channel = None;
        if let Some(front) = self.front.take() {
            free_later(front);
        }
    }

    /// Drains any in-flight off-thread `BitBlt` and presents synchronously from `back`, promoting
    /// to `Blit::All` if the drained async `BitBlt` failed.
    #[doc(hidden)] pub fn present_sync(
        &mut self,
        back: &mut Dib,
        hwnd: HWND,
        client: (u32, u32),
        blit: Blit<'_>,
    ) -> PresentOutcome {
        let prior_failed = self.drain(false);
        let effective = if prior_failed { Blit::All } else { blit };
        back.present(hwnd, client, effective)
    }

    /// Presents a steady-state dirty-rect frame off-thread when `allow_async` is `true`, falling
    /// back synchronously to `back.present` for `Blit::All`, resize, handover, `after_presented`,
    /// or setup/prior failure. Returns `(outcome, full_blitted)` where `full_blitted` is `true`
    /// when a synchronous `Blit::All` succeeded (including promoted recovery).
    #[doc(hidden)] pub fn present_frame(
        &mut self,
        back: &mut Dib,
        hwnd: HWND,
        client: (u32, u32),
        blit: Blit<'_>,
        upload: &UploadPlan<'_>,
        allow_async: bool,
    ) -> (PresentOutcome, bool) {
        let promote_full = if allow_async && matches!(blit, Blit::Rects(_)) {
            match self.present_async(hwnd, back, client, upload) {
                AsyncAttempt::Done(out) => return (out, false),
                AsyncAttempt::Fallback { promote_full } => promote_full,
            }
        } else {
            self.drain(false)
        };
        let effective = if promote_full { Blit::All } else { blit };
        let is_all = matches!(effective, Blit::All);
        let out = back.present(hwnd, client, effective);
        (out, is_all && out == PresentOutcome::Blitted)
    }

    /// Syncs `front` from `back` using `upload` and dispatches one atomic clipped `BitBlt` to
    /// `PresentWorker`.
    fn present_async(
        &mut self,
        hwnd: HWND,
        back: &Dib,
        client: (u32, u32),
        upload: &UploadPlan<'_>,
    ) -> AsyncAttempt {
        let back_size = back.size();
        let size = (client.0.min(back_size.0), client.1.min(back_size.1));
        let plan = damage::plan_damage(upload.present_rects, size);
        if plan == damage::BlitPlan::Empty {
            return AsyncAttempt::Done(PresentOutcome::Empty);
        }

        // Reclaim any prior in-flight job first; if it failed, promote fallback to `Blit::All`.
        if self.collect_completed() {
            return AsyncAttempt::Fallback { promote_full: true };
        }

        if self.channel.is_none() {
            let Some(worker) = PresentWorker::spawn() else {
                return AsyncAttempt::Fallback {
                    promote_full: false,
                };
            };
            self.channel = Some(WorkerChannel {
                worker,
                completed: Arc::new(Mutex::new(None)),
                failed_wake: Arc::new(AtomicBool::new(false)),
            });
        }

        let front_matches = self.front.as_ref().is_some_and(|f| f.size() == back_size);
        if !front_matches {
            self.detach_front_dc_on_worker();
            if let Some(old) = self.front.take() {
                free_later(old);
            }
            let effects = sync::step_present(
                &mut self.state,
                sync::PresentEvent::Drain {
                    invalidate_front: true,
                },
            );
            debug_assert!(effects.is_empty());
            let Some(fresh) = Dib::new_detached(back_size.0, back_size.1) else {
                return AsyncAttempt::Fallback {
                    promote_full: false,
                };
            };
            self.front = Some(fresh);
        }

        let stride = back.stride();
        let target = sync::FrontSync {
            generation: self.back_gen,
            size,
            stride,
        };
        let effects = sync::step_present(&mut self.state, sync::PresentEvent::Submit { target });
        for effect in effects {
            match effect {
                sync::PresentEffect::WaitWorker => {
                    if self.wait_and_reclaim() {
                        let done = sync::step_present(
                            &mut self.state,
                            sync::PresentEvent::Completed { failed: true },
                        );
                        debug_assert!(done.is_empty());
                        return AsyncAttempt::Fallback { promote_full: true };
                    }
                }
                sync::PresentEffect::SyncIncremental => {
                    let ok = self.front.as_mut().is_some_and(|front| {
                        sync::sync_front_incremental(
                            front.bytes(),
                            back.bytes_ref(),
                            stride,
                            size,
                            upload,
                        )
                    });
                    if !ok {
                        let done = sync::step_present(
                            &mut self.state,
                            sync::PresentEvent::Completed { failed: true },
                        );
                        debug_assert!(done.is_empty());
                        return AsyncAttempt::Fallback {
                            promote_full: false,
                        };
                    }
                }
                sync::PresentEffect::SyncFull => {
                    let ok = self.front.as_mut().is_some_and(|front| {
                        sync::sync_front_full(front.bytes(), back.bytes_ref(), stride, size)
                    });
                    if !ok {
                        let done = sync::step_present(
                            &mut self.state,
                            sync::PresentEvent::Completed { failed: true },
                        );
                        debug_assert!(done.is_empty());
                        return AsyncAttempt::Fallback {
                            promote_full: false,
                        };
                    }
                }
                sync::PresentEffect::DispatchWorker => {
                    let (Some(mut front), Some(channel)) =
                        (self.front.take(), self.channel.as_mut())
                    else {
                        let done = sync::step_present(
                            &mut self.state,
                            sync::PresentEvent::Completed { failed: true },
                        );
                        debug_assert!(done.is_empty());
                        return AsyncAttempt::Fallback {
                            promote_full: false,
                        };
                    };
                    let completed = Arc::clone(&channel.completed);
                    let failed_wake = Arc::clone(&channel.failed_wake);
                    let wake = self.wake.clone();
                    let target_hwnd = SendHwnd(hwnd);
                    channel.worker.run(move || {
                        let hwnd = target_hwnd.get();
                        // SAFETY: `AsyncPresenter::drop` / `shutdown_free_later` joins this worker
                        // strictly before `DestroyWindow`, and `GetDC`/`ReleaseDC` both execute on
                        // this worker thread.
                        let outcome = unsafe { front.present_plan(hwnd, plan, false, true) };
                        if outcome == PresentOutcome::Failed {
                            failed_wake.store(true, Ordering::Release);
                            // SAFETY: `hwnd` is live until this worker exits; `InvalidateRect`
                            // posts an async `WM_PAINT` without sending synchronous window
                            // messages.
                            unsafe {
                                InvalidateRect(hwnd, std::ptr::null(), 0);
                            }
                            if let Some(wake) = wake.as_ref() {
                                wake();
                            }
                        }
                        let mut guard = completed.lock().unwrap_or_else(|e| e.into_inner());
                        *guard = Some(CompletedPresent { front, outcome });
                    });
                }
            }
        }
        AsyncAttempt::Done(PresentOutcome::Blitted)
    }
}

impl Drop for AsyncPresenter {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            let _ = self.drain(true);
            self.detach_front_dc_on_worker();
        }
        // Drop `WorkerChannel` explicitly now (`worker` joins before `completed` drops) so the
        // worker thread has exited strictly before `front` drops and before `Win` drops `window`.
        self.channel = None;
        self.front = None;
    }
}
