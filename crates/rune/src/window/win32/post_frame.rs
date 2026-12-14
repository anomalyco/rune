//! Windows: what a window does once its first frame is up runs one piece a turn, and none while
//! input waits. The pieces: the app's `on_ready`, the drop target and session-lock hooks, the GPU's
//! start, the accessibility adapter, then any view the app asked to have its text laid out ahead
//! (`Tx::prepare_text`). Run together, in the first idle turn, they held the UI
//! thread for 30-50 ms, so a click or key that came as the first frame showed waited behind all of
//! them. Between pieces winit takes what's in the queue, and the frame it asks for comes first.
//!
//! With startup spans on (`rune::marks::spans_on`), each piece is timed where it runs and noted
//! with how it went: `startup.ready`, `startup.hooks` (and each `startup.hook.*` in
//! `run_ready_hooks`), `startup.gpu.start` and `startup.gpu.spawn`. Off, a piece pays two
//! relaxed atomic loads. Timing changes nothing about which piece runs or when. An `on_ready`
//! that panics without panic recovery unwinds past its span, so none is recorded.

#![allow(unsafe_code)]

use crate::window::host::Host;
use crate::window::win32::handover::{GpuJob, SurfaceMode};

/// The window's own pieces still owed: the app's `on_ready`, then the window's hooks (including
/// pre-installing the `RUNI` IME subclass), then optional non-IME `HIMC` pre-warming after GPU
/// handover starts, then none. The GPU's start and the adapter are owed while their own states say
/// so (`GpuJob::Waiting`, `A11yStart::AfterFirstFrame`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::window) enum Chores {
    #[default]
    Done,
    Ready,
    Hooks,
    Ime,
}

/// Whether a key or mouse message is waiting in this thread's queue, so the next piece waits for
/// the turn after winit has taken it: the user's input, or one another app posted (an assistive
/// tool, a test). winit's own wakes are posted messages outside those ranges, and they keep
/// coming while the app starts, so they don't count. Sent messages aren't dispatched here.
pub(in crate::window) fn input_waiting() -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MSG, PM_NOREMOVE, PM_QS_INPUT, PM_QS_POSTMESSAGE, PeekMessageW, WM_KEYFIRST, WM_KEYLAST, WM_MOUSEFIRST, WM_MOUSELAST};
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
    /// One owed piece, unless input waits; true while more are owed, so the loop turns again.
    pub(in crate::window) fn post_frame_turn(&mut self) -> bool {
        self.wake_direct_manipulation_if_pending();
        self.wake_input_pane_if_pending();
        if !self.post_frame_owed() { return false; }
        if input_waiting() { return true; }
        // Start background GPU handover promptly on the very first idle turn after CPU Frame 1
        // instead of waiting behind `Ready -> Hooks -> Ime` turns, and run `rune-gpu-window` at
        // NORMAL priority so handover finishes in parallel with startup chores.
        if self.gpu_owed() {
            self.timed_cpu_idle();
            self.promote_gpu_handover_priority();
            return self.post_frame_owed();
        }
        match self.chores {
            Chores::Ready => {
                self.chores = Chores::Hooks;
                let begin = crate::marks::span_start();
                let finished = self.run_on_ready();
                crate::marks::span_end(begin, ("startup.ready.begin", "startup.ready.end"));
                if begin.is_some() {
                    let outcome = if finished { "ran" } else { "panicked" };
                    crate::marks::span_note("startup.ready", outcome);
                }
            }
            Chores::Hooks => {
                self.chores = Chores::Ime;
                let begin = crate::marks::span_start();
                self.run_ready_hooks();
                // Pre-install the `RUNI` IME subclass off the critical path so the first keystroke
                // never installs a Win32 subclass during a frame.
                if let Some(w) = &self.win {
                    let _ = crate::platform::ime::install(&w.window);
                }
                crate::marks::span_end(begin, ("startup.hooks.begin", "startup.hooks.end"));
                if begin.is_some() {
                    self.note_hooks_ran();
                }
            }
            Chores::Ime => {
                self.chores = Chores::Done;
                if let Some(w) = &self.win {
                    crate::input::host_events::prewarm_win32_ime(
                        &w.window,
                        self.app.rt(),
                        &mut self.ime,
                    );
                }
            }
            Chores::Done if self.a11y_owed() => self.a11y_after_frame(),
            Chores::Done => { let _stages = self.observability.scope_stages(None); self.app.text_idle_turn(); }
        }
        self.post_frame_owed()
    }

    fn post_frame_owed(&self) -> bool {
        self.chores != Chores::Done || self.gpu_owed() || self.a11y_owed() || self.app.text_idle_owed()
    }

    /// Promotes an active `rune-gpu-window` handover thread from `BELOW_NORMAL` to `NORMAL`
    /// priority so DX12 device/renderer preparation finishes promptly without stalling on idle turns.
    fn promote_gpu_handover_priority(&mut self) {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::System::Threading::{SetThreadPriority, THREAD_PRIORITY_NORMAL};
        let Some(w) = self.win.as_mut() else { return };
        if let SurfaceMode::Cpu { job: GpuJob::Building { thread, raised, .. }, .. } = &mut w.native.mode
            && !*raised
        {
            // SAFETY: `thread` is a live JoinHandle whose raw OS handle remains valid while borrowed.
            unsafe { SetThreadPriority(thread.as_raw_handle(), THREAD_PRIORITY_NORMAL) };
            *raised = true;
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
