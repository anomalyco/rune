//! Off-thread Win32 GDI `PresentWorker` with double-DIB `UploadPlan` RAM synchronization.
//!
//! Keeps `back: Dib` owned by the UI thread for `CpuPainter` and moves `front: Dib` onto a
//! dedicated `PresentWorker` thread for `GetDC` + single atomic clipped `BitBlt` + `GdiFlush` +
//! `ReleaseDC`. An explicit `Idle | Presenting` state machine (`dib::sync`) bounds in-flight work
//! to one frame, guarantees zero concurrent access to `front`, and joins the worker strictly
//! before `Win` drops `Arc<Window>` (`DestroyWindow`).

#![allow(unsafe_code)]

use std::sync::{Arc, Mutex};

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::Graphics::Gdi::InvalidateRect;

use super::{Blit, Dib, PresentOutcome, damage, free_later, sync};
use crate::frame::present_worker::PresentWorker;
use crate::render::cpu_boot::UploadPlan;

/// `Send` wrapper for a live `HWND` used solely by the per-window `PresentWorker`.
struct SendHwnd(HWND);

// SAFETY: `SendHwnd` is used on the single per-window `PresentWorker` thread strictly for
// `GetDC`/`BitBlt`/`GdiFlush`/`ReleaseDC` (and `InvalidateRect` on rare `BitBlt` failure). None
// of those calls send synchronous window messages, `GetDC`/`ReleaseDC` stay paired on the worker
// thread, and `AsyncPresenter::drop` / `shutdown_free_later` joins the worker thread strictly
// before `Win` drops `Arc<Window>` (`DestroyWindow`).
unsafe impl Send for SendHwnd {}

struct CompletedPresent {
    front: Dib,
    outcome: PresentOutcome,
}

/// Worker thread + completion slot. Declaration order is critical: `worker` drops first (joining
/// the thread) before `completed` drops any returned `front: Dib`.
struct WorkerChannel {
    worker: PresentWorker,
    completed: Arc<Mutex<Option<CompletedPresent>>>,
}

/// Double-DIB off-thread Win32 GDI presenter (`back: Dib` -> RAM `UploadPlan` sync -> `front: Dib`
/// -> `PresentWorker` single atomic `BitBlt`).
///
/// Lazily allocates its worker thread and `front` DIB on the first steady-state dirty-rect frame
/// so single-frame windows and fast GPU handovers pay zero startup or memory overhead.
#[derive(Default)]
pub(crate) struct AsyncPresenter {
    state: sync::PresentState,
    back_gen: u64,
    channel: Option<WorkerChannel>,
    front: Option<Dib>,
}

impl AsyncPresenter {
    /// Waits for any in-flight worker job and reclaims `self.front` + whether it failed.
    fn wait_and_reclaim(&mut self) -> bool {
        let Some(channel) = self.channel.as_mut() else {
            return false;
        };
        channel.worker.wait();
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

    /// Records that `back` was mutated by a non-empty paint so incremental `front` sync tracks
    /// consecutive generations accurately.
    #[inline]
    pub(crate) fn note_back_painted(&mut self, changed: bool) {
        if changed {
            self.back_gen = self.back_gen.wrapping_add(1);
        }
    }

    /// Reclaims any completed/in-flight off-thread `BitBlt`, transitioning `Presenting -> Idle`.
    /// Returns `true` if the reclaimed async `BitBlt` failed (so the caller forces `Blit::All`).
    pub(crate) fn collect_completed(&mut self) -> bool {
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

    /// Drains any in-flight present and frees the front DIB off-thread after `back` is replaced.
    pub(crate) fn reset_front_free_later(&mut self) {
        let _ = self.drain(true);
        if let Some(old_front) = self.front.take() {
            free_later(old_front);
        }
    }

    /// Drains, joins the worker thread, and frees the front DIB off-thread (GPU handover).
    pub(crate) fn shutdown_free_later(&mut self) {
        let _ = self.drain(true);
        self.channel = None;
        if let Some(front) = self.front.take() {
            free_later(front);
        }
    }

    /// Drains any in-flight off-thread `BitBlt` and presents synchronously from `back`.
    pub(crate) fn present_sync(
        &mut self,
        back: &mut Dib,
        hwnd: HWND,
        client: (u32, u32),
        blit: Blit<'_>,
    ) -> PresentOutcome {
        let _ = self.drain(false);
        back.present(hwnd, client, blit)
    }

    /// Presents a steady-state dirty-rect frame off-thread when `allow_async` is `true`, falling
    /// back synchronously to `back.present` for `Blit::All`, resize, handover, or setup failure.
    pub(crate) fn present_frame(
        &mut self,
        back: &mut Dib,
        hwnd: HWND,
        client: (u32, u32),
        blit: Blit<'_>,
        upload: &UploadPlan<'_>,
        allow_async: bool,
    ) -> PresentOutcome {
        if allow_async && matches!(blit, Blit::Rects(_)) {
            if let Some(out) = self.present_async(hwnd, back, client, upload) {
                return out;
            }
        }
        self.present_sync(back, hwnd, client, blit)
    }

    /// Syncs `front` from `back` using `upload` and dispatches one atomic clipped `BitBlt` to
    /// `PresentWorker`. Returns `None` if worker/front setup fails or a prior in-flight `BitBlt`
    /// failed, signalling the caller to fall back synchronously to `back.present`.
    fn present_async(
        &mut self,
        hwnd: HWND,
        back: &Dib,
        client: (u32, u32),
        upload: &UploadPlan<'_>,
    ) -> Option<PresentOutcome> {
        let back_size = back.size();
        let size = (client.0.min(back_size.0), client.1.min(back_size.1));
        let plan = damage::plan_damage(upload.present_rects, size);
        if plan == damage::BlitPlan::Empty {
            return Some(PresentOutcome::Empty);
        }

        // Reclaim any prior in-flight job first; if it failed, let caller recover synchronously
        // instead of issuing a partial dirty-rect blit.
        if self.collect_completed() {
            return None;
        }

        if self.channel.is_none() {
            let worker = PresentWorker::spawn()?;
            self.channel = Some(WorkerChannel {
                worker,
                completed: Arc::new(Mutex::new(None)),
            });
        }

        let front_matches = self.front.as_ref().is_some_and(|f| f.size() == back_size);
        if !front_matches {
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
            self.front = Some(Dib::new_detached(back_size.0, back_size.1)?);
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
                        return None;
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
                        return None;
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
                        return None;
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
                        return None;
                    };
                    let completed = Arc::clone(&channel.completed);
                    let target_hwnd = SendHwnd(hwnd);
                    channel.worker.run(move || {
                        // SAFETY: `AsyncPresenter::drop` / `shutdown_free_later` joins this worker
                        // strictly before `Win` drops `Arc<Window>` (`DestroyWindow`), and
                        // `GetDC`/`ReleaseDC` both execute on this worker thread.
                        let outcome =
                            unsafe { front.present_plan(target_hwnd.0, plan, false, true) };
                        if outcome == PresentOutcome::Failed {
                            // SAFETY: `target_hwnd.0` is live until this worker exits;
                            // `InvalidateRect` posts an async `WM_PAINT` without sending
                            // synchronous window messages so an idle window recovers via `Blit::All`.
                            unsafe {
                                InvalidateRect(target_hwnd.0, std::ptr::null(), 0);
                            }
                        }
                        let mut guard = completed.lock().unwrap_or_else(|e| e.into_inner());
                        *guard = Some(CompletedPresent { front, outcome });
                    });
                }
            }
        }
        Some(PresentOutcome::Blitted)
    }
}

impl Drop for AsyncPresenter {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            let _ = self.drain(true);
        }
        // Drop `WorkerChannel` explicitly now (`worker` joins before `completed` drops) so the
        // worker thread has exited strictly before `front` drops and before `Win` drops `window`.
        self.channel = None;
        self.front = None;
    }
}
