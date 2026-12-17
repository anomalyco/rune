//! Windows: what a window does once its first frame is up runs one piece a turn, never while
//! input or a due draw waits, and at most one piece between scheduled frames so startup hooks do
//! not stack into a multi-frame stall. The pieces: background GPU start, `on_ready`, each OS hook
//! individually (`drop_target` after pre-installing the `RUNI` IME subclass, `direct_manipulation`,
//! `session_lock`, `input_pane`), optional IME pre-warm, the accessibility adapter, then any view
//! the app asked to have its text laid out ahead (`Tx::prepare_text`).
//!
//! With startup spans on (`rune::marks::spans_on`), each piece is timed where it runs and noted
//! with how it went: `startup.ready`, `startup.hooks` (spanning from the start of `drop_target` to
//! the end of `input_pane`), each `startup.hook.*`, `startup.gpu.start` and `startup.gpu.spawn`.
//! Off, a piece pays two relaxed atomic loads. Timing changes nothing about which piece runs or
//! when. An `on_ready` that panics without panic recovery unwinds past its span, so none is
//! recorded.

#![allow(unsafe_code)]

use crate::time::Instant;
use crate::window::host::Host;
use crate::window::surface::{Redraw, Win};
use crate::window::win32::handover::{GpuJob, SurfaceMode};

use super::post_frame_machine::{
    HookStep, NEAR_FRAME_HORIZON, PostFrameInputs, PostFramePiece,
};
pub(in crate::window) use super::post_frame_machine::Chores;

/// Whether a key or mouse message is waiting in this thread's queue, so the next piece waits for
/// the turn after winit has taken it: the user's input, or one another app posted (an assistive
/// tool, a test). winit's own wakes are posted messages outside those ranges, and they keep
/// coming while the app starts, so they don't count. Sent messages aren't dispatched here.
pub(in crate::window) fn input_waiting() -> bool {
    use rune_win32::Win32::UI::WindowsAndMessaging::{MSG, PM_NOREMOVE, PM_QS_INPUT, PM_QS_POSTMESSAGE, PeekMessageW, WM_KEYFIRST, WM_KEYLAST, WM_MOUSEFIRST, WM_MOUSELAST};
    [(WM_KEYFIRST, WM_KEYLAST), (WM_MOUSEFIRST, WM_MOUSELAST)].into_iter().any(|(first, last)| {
        // SAFETY: `msg` is written only; PM_NOREMOVE leaves the message in the queue, and the
        // PM_QS_* flags keep sent messages from being dispatched.
        unsafe {
            let mut msg: MSG = std::mem::zeroed();
            PeekMessageW(&mut msg, std::ptr::null_mut(), first, last, PM_NOREMOVE | PM_QS_INPUT | PM_QS_POSTMESSAGE) != 0
        }
    })
}

impl Host {
    /// One owed piece, unless input or a due draw waits or this frame's slot already ran while the
    /// next frame is scheduled; true while the loop should poll again immediately for more work.
    pub(in crate::window) fn post_frame_turn(&mut self) -> bool {
        self.wake_direct_manipulation_if_pending();
        self.wake_input_pane_if_pending();
        let gpu_owed = self.gpu_owed();
        let a11y_owed = self.a11y_owed();
        let text_idle_owed = self.app.text_idle_owed();
        if self.chores.is_done() && !gpu_owed && !a11y_owed && !text_idle_owed {
            return self.chores.finish_turn(false, false);
        }
        let now = crate::time::now();
        let step = self.chores.step(PostFrameInputs {
            gpu_owed,
            a11y_owed,
            text_idle_owed,
            input_waiting: input_waiting(),
            draw_due_now: self.draw_due_now(now),
            next_frame_scheduled: self.next_frame_scheduled(now),
        });
        let Some(piece) = step.piece else {
            return step.poll_again;
        };
        match piece {
            // Start background GPU handover promptly on the very first idle turn after CPU Frame 1
            // instead of waiting behind `Ready -> Hooks -> Ime` turns, and run `rune-gpu-window` at
            // NORMAL priority so handover finishes in parallel with startup chores.
            PostFramePiece::GpuStart => self.timed_cpu_idle(),
            PostFramePiece::Ready => {
                let begin = crate::marks::span_start();
                let finished = self.run_on_ready();
                crate::marks::span_end(begin, ("startup.ready.begin", "startup.ready.end"));
                if begin.is_some() {
                    let outcome = if finished { "ran" } else { "panicked" };
                    crate::marks::span_note("startup.ready", outcome);
                }
            }
            PostFramePiece::Hook(HookStep::DropTarget) => self.run_drop_target_hook(),
            PostFramePiece::Hook(HookStep::DirectManipulation) => self.run_direct_manipulation_hook(),
            PostFramePiece::Hook(HookStep::SessionLock) => self.run_session_lock_hook(),
            PostFramePiece::Hook(HookStep::InputPane) => self.run_input_pane_hook(),
            PostFramePiece::Ime => {
                if let Some(w) = &self.win {
                    crate::input::host_events::prewarm_win32_ime(
                        &w.window,
                        self.app.rt(),
                        &mut self.ime,
                    );
                }
            }
            PostFramePiece::A11y => self.a11y_after_frame(),
            PostFramePiece::TextIdle => {
                let _stages = self.observability.scope_stages(None);
                self.app.text_idle_turn();
            }
        }
        self.chores.finish_turn(
            self.post_frame_owed(),
            self.next_frame_scheduled(crate::time::now()),
        )
    }

    fn post_frame_owed(&self) -> bool {
        !self.chores.is_done() || self.gpu_owed() || self.a11y_owed() || self.app.text_idle_owed()
    }

    fn drawable_win(&self, now: Instant) -> Option<&Win> {
        let w = self.shown_win()?;
        ((self.launcher() || self.life.uncovered()) && !w.minimized() && !w.backing_off(now))
            .then_some(w)
    }

    fn draw_due_now(&self, now: Instant) -> bool {
        let Some(w) = self.drawable_win(now) else {
            return false;
        };
        if w.waits_for_slot() {
            return false;
        }
        let held_back = w.frame_cap_would_defer(now)
            || w.native.settle_pace.get().deadline().is_some_and(|at| at > now)
            || w.cpu_pace_deadline().is_some_and(|at| at > now);
        if !held_back
            && matches!(
                w.redraw.get(),
                Redraw::Asked { .. } | Redraw::Wants | Redraw::PaintingAgain
            )
        {
            return true;
        }
        if w.frame_cap_deadline(now).is_some_and(|at| at <= now) {
            return true;
        }
        !w.paced()
            && w.timer_frame
                .wait(self.poll_deadline(), now)
                .is_some_and(|at| at <= now)
    }

    /// True only when an actual OS wake or deadline within `NEAR_FRAME_HORIZON` is armed (or will
    /// be armed in `turn_ends` for `Redraw::Wants | PaintingAgain`), guaranteeing `draw_inner` or
    /// `new_events`'s due `poll_deadline` branch will wake the loop and call `note_frame_turn()`.
    /// Bare runtime staleness / `live_pending` / `compositor_animating` without an armed wake
    /// deliberately return `false` so yielded chores can never wait indefinitely.
    fn next_frame_scheduled(&self, now: Instant) -> bool {
        let Some(w) = self.drawable_win(now) else {
            return false;
        };
        if w.paced() || w.waits_for_slot() {
            return true;
        }
        let horizon = now.checked_add(NEAR_FRAME_HORIZON);
        let soon = |at: Instant| horizon.is_none_or(|limit| at <= limit);
        if matches!(w.redraw.get(), Redraw::Asked { .. } | Redraw::Painting)
            || (matches!(w.redraw.get(), Redraw::Wants | Redraw::PaintingAgain)
                && w.native.frame_cap.get().next_allowed_at(now).is_none_or(soon))
        {
            return true;
        }
        // `w.frame_cap_deadline(now)` already folds `frame_cap`, `settle_pace`, and
        // `cpu_pace_deadline`, matching `wake_deadline()` and `flush_due_frame_cap(now)`.
        if w.frame_cap_deadline(now).is_some_and(soon) {
            return true;
        }
        // Matches the exact timer deadline armed by `Host::wake_deadline()`.
        w.timer_frame.wait(self.poll_deadline(), now).is_some_and(soon)
    }

    fn run_drop_target_hook(&mut self) {
        use crate::marks::{mark, span_end, span_note, span_start, spans_on};
        const DROP_TARGET: (&str, &str) = (
            "startup.hook.drop_target.begin",
            "startup.hook.drop_target.end",
        );
        if spans_on() {
            mark("startup.hooks.begin");
        }
        let Some(w) = &mut self.win else {
            return;
        };
        // Pre-install the `RUNI` IME subclass first so the first keystroke never installs a Win32
        // subclass during a frame even while later hooks yield across animated frames.
        let _ = crate::input::host_events::ime_install(&w.window);
        // After the first frame: files can only be dragged onto a window a person has seen.
        if w.native.drop_target.is_none() {
            let begin = span_start();
            w.native.drop_target = crate::platform::win32::drop_target::install(&w.window);
            span_end(begin, DROP_TARGET);
            if begin.is_some() {
                let ok = w.native.drop_target.is_some();
                span_note("startup.hook.drop_target", if ok { "installed" } else { "failed" });
            }
        } else {
            span_note("startup.hook.drop_target", "present");
        }
    }

    fn run_direct_manipulation_hook(&mut self) {
        use crate::marks::{span_end, span_note, span_start};
        const DIRECT_MANIPULATION: (&str, &str) = (
            "startup.hook.direct_manipulation.begin",
            "startup.hook.direct_manipulation.end",
        );
        let Some(w) = &mut self.win else {
            return;
        };
        if w.native.direct_manipulation.is_none() {
            let begin = span_start();
            w.native.direct_manipulation =
                crate::platform::win32::direct_manipulation::install(&w.window);
            span_end(begin, DIRECT_MANIPULATION);
            if begin.is_some() {
                let ok = w.native.direct_manipulation.is_some();
                span_note(
                    "startup.hook.direct_manipulation",
                    if ok { "installed" } else { "failed" },
                );
            }
        } else {
            span_note("startup.hook.direct_manipulation", "present");
        }
    }

    fn run_session_lock_hook(&mut self) {
        use crate::marks::{span_end, span_note, span_start};
        const SESSION_LOCK: (&str, &str) = (
            "startup.hook.session_lock.begin",
            "startup.hook.session_lock.end",
        );
        let Some(w) = &self.win else {
            return;
        };
        // Win+L wipes a secret left on the clipboard.
        let begin = span_start();
        let session_lock = crate::platform::win32::session_lock::install(&w.window);
        span_end(begin, SESSION_LOCK);
        if begin.is_some() {
            span_note("startup.hook.session_lock", session_lock.name());
        }
    }

    fn run_input_pane_hook(&mut self) {
        self.install_windows_input_pane();
        if crate::marks::spans_on() {
            crate::marks::mark("startup.hooks.end");
            self.note_hooks_ran();
        }
    }

    /// Startup spans only: how the hooks turn went, and a GPU start `CpuFirst::Only` skips.
    #[cold]
    fn note_hooks_ran(&self) {
        let Some(w) = self.win.as_ref() else {
            crate::marks::span_note("startup.hooks", "no_window");
            return;
        };
        crate::marks::span_note("startup.hooks", "ran");
        let on_cpu = matches!(w.native.mode, SurfaceMode::Cpu { .. });
        if on_cpu && self.effective_cpu_first() == crate::CpuFirst::Only {
            crate::marks::span_note("startup.gpu.start", "skipped_cpu_only");
        }
    }

    /// `cpu_idle`, the GPU's start, timed while startup spans are on: `startup.gpu.start` holds
    /// the DXGI probe (`startup.dxgi_probe`, `CpuFirst::Auto` with an automatic adapter), the
    /// copy of the frame's instances (`startup.gpu.warm_copy`) and the thread's spawn
    /// (`startup.gpu.spawn`: from the copy's end to `gpu.window.start`).
    fn timed_cpu_idle(&mut self) {
        let begin = crate::marks::span_start();
        self.cpu_idle();
        if begin.is_none() {
            return;
        }
        crate::marks::span_end(begin, ("startup.gpu.start.begin", "startup.gpu.start.end"));
        crate::marks::span_note("startup.gpu.start", self.gpu_job_outcome());
        let marks = crate::marks::marks();
        let at = |name: &str| marks.iter().find(|(n, _)| *n == name).map(|(_, at)| *at);
        let copied = at("startup.gpu.warm_copy.end");
        // Both from this try: a retry's start must not pair with an earlier try's copy.
        if let (Some(copied), Some(started)) = (copied, at("gpu.window.start"))
            && begin.is_some_and(|b| copied >= b && started >= copied)
        {
            crate::marks::mark_at("startup.gpu.spawn.begin", copied);
            crate::marks::mark_at("startup.gpu.spawn.end", started);
        }
    }

    /// Where the window's GPU stands, as a startup-span outcome (`startup.gpu.*` notes).
    pub(in crate::window::win32) fn gpu_job_outcome(&self) -> &'static str {
        let Some(w) = self.win.as_ref() else {
            return "no_window";
        };
        match &w.native.mode {
            SurfaceMode::Cpu { job, .. } => match job {
                GpuJob::Building { urgent: true, .. } => "started_urgent",
                GpuJob::Building { .. } => "started",
                GpuJob::SoftwareDeferred => "software_deferred",
                GpuJob::Waiting { retry_at: None, .. } => "skipped",
                GpuJob::Waiting { .. } => "failed_retry",
                GpuJob::Failed => "failed",
            },
            SurfaceMode::HandingOver { .. } => "handing_over",
            SurfaceMode::Gpu => "on_gpu",
            SurfaceMode::Handed { .. } | SurfaceMode::Rebinding { .. } => "on_gpu",
        }
    }
}
