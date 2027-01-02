//! Per-window frame and input observability hooks on [`App`].

use super::*;

impl<S: 'static> App<S> {
    /// Runs on the UI thread after each frame of the app's window, saying what it came to
    /// ([`FrameOutcome`](crate::FrameOutcome)): `Drawn` once it was encoded, submitted and
    /// presented, the first frame during creation and a hidden launcher's frames included;
    /// `Unchanged` for a frame only a timer asked for that drew what was on screen; `Skipped`
    /// for one a covered, minimised or occluded window, or a drawable that never came, kept
    /// from drawing. For logging frame timing: pair [`FrameEncoded::at`](crate::FrameEncoded::at)
    /// with `Tx::input_time` for input latency. It changes nothing about when or what the window
    /// draws; without it, each frame checks an `Option`. A single-window headless run reports
    /// every frame on its virtual clock as `Drawn`, with wall-clock instants and `refresh_hz` at
    /// its `--fps`, so an app's own meter reads its build and encode costs there too. A page
    /// reports each frame it draws, on the CPU canvas or the GPU, as `Drawn`, without
    /// `presents_at` or `refresh_hz` (frames it doesn't draw aren't reported there); the primary
    /// app reports its frames with its [`App::window_key`] (default `"main"`), an island made
    /// from its own `App` reports with its window key, and sibling shared-state islands attach
    /// their own hook via [`crate::WebIsland::on_frame_encoded`]. Multi-window headless runs
    /// never call it; configure overlays with [`crate::OverlaySpec::on_frame_encoded`].
    pub fn on_frame_encoded(mut self, f: impl FnMut(&crate::FrameEncoded) + 'static) -> Self {
        self.on_frame_encoded = Some(Box::new(f));
        self
    }

    /// Runs on the UI thread in submission order once a `Drawn` frame actually reaches the screen
    /// (or is skipped by the system, reported as
    /// [`FramePresented::presented_at`](crate::FramePresented::presented_at) returning `None`).
    ///
    /// [`FramePresented::seq`](crate::FramePresented::seq) matches
    /// [`FrameEncoded::seq`](crate::FrameEncoded::seq) for the same `Drawn` frame, and
    /// `on_frame_encoded` always runs before `on_frame_presented` for a given sequence number.
    /// Pair them to measure real input-to-photon latency or detect missed vsyncs against
    /// [`FrameEncoded::presents_at`](crate::FrameEncoded::presents_at).
    ///
    /// Reports real presentation timestamps on macOS Metal (`MTLDrawable::addPresentedHandler`),
    /// Windows DX12/DXGI flip-model swap chains (`IDXGISwapChain::GetFrameStatistics` /
    /// `GetFrameStatisticsMedia`), and Linux Wayland compositors advertising `wp_presentation`.
    /// Platforms without a reliable scanout clock (Linux X11, Wayland without `wp_presentation`,
    /// Windows CPU-first / bitblt / unsupported DXGI, web, overlays, and headless runs) never
    /// call it instead of faking submit or target times. Without it, no platform hook is
    /// attached and each frame pays only an `Option` check; once in-flight frames land or
    /// settle, watches and poll timers clear automatically so an idle window never wakes.
    ///
    /// ```no_run
    /// use rune::{App, AppSpec, el};
    ///
    /// let spec = AppSpec::new("Demo", (320.0, 240.0), || (), |_, _| el());
    /// App::new(spec)
    ///     .on_frame_presented(|p| {
    ///         let _ = (p.seq(), p.window(), p.presented_at());
    ///     })
    ///     .run();
    /// ```
    pub fn on_frame_presented(mut self, f: impl FnMut(&crate::FramePresented) + 'static) -> Self {
        self.on_frame_presented = Some(Box::new(f));
        self
    }

    /// Runs on the UI thread after each `Drawn` frame of the app's window (desktop windows and
    /// the web runner, and overlays via [`crate::OverlaySpec::on_frame_drawn`]; never on unchanged
    /// or skipped frames), with the runtime as that frame
    /// presented it (`Runtime::elements`, `Runtime::state`), for an app that watches its own
    /// motion or waits for presented frames. Pair it with [`last_input`](crate::last_input) to
    /// tell motion the user caused from motion they didn't. Like `on_frame_encoded`, it changes
    /// nothing about when or what the window draws on the standard host path; on macOS, registering
    /// `on_frame_drawn` keeps opt-in `RetainedLayerSpec::independent_present` windows on the
    /// UI-thread host path so every callback receives `&Runtime<S>`.
    ///
    /// ```no_run
    /// use rune::{App, AppSpec, el};
    ///
    /// let spec = AppSpec::new("Demo", (320.0, 240.0), || 0u32, |_, _| el());
    /// App::new(spec)
    ///     .on_frame_drawn(|rt| {
    ///         let _count = rt.elements().len();
    ///     })
    ///     .run();
    /// ```
    pub fn on_frame_drawn(mut self, f: impl FnMut(&crate::Runtime<S>) + 'static) -> Self {
        self.on_frame_drawn = Some(Box::new(f));
        self
    }

    /// Runs on the UI thread at each CPU wall-time stage boundary ([`FrameStage`](crate::FrameStage),
    /// [`StageBoundary`](crate::StageBoundary)) of this window's frames, nested runtime passes,
    /// glyph/atlas work, text setup warming, and system-font fallback lookups.
    ///
    /// Events inside a frame carry [`FrameStageEvent::seq`](crate::FrameStageEvent::seq) matching
    /// [`FrameEncoded::seq`](crate::FrameEncoded::seq) and
    /// [`FramePresented::seq`](crate::FramePresented::seq), and all stage events for a frame
    /// finish before `on_frame_encoded` runs for that frame. Out-of-frame work (window startup
    /// text setup, idle `Tx::prepare_text` warming, or event-turn fallback) reports `seq() == None`.
    ///
    /// Changes nothing about when or what the window draws on the standard host path (on macOS,
    /// registering `on_frame_stage` or `on_frame_observation_when` keeps opt-in
    /// `RetainedLayerSpec::independent_present` windows on the UI-thread host path); without it,
    /// every boundary checks one
    /// `Option` or thread-local flag and reads no clocks. Runs on desktop windows (GPU, CPU-first,
    /// and Windows drag-resize sync), web (scoped to the primary island; configure sibling
    /// shared-state islands with [`crate::WebIsland::on_frame_stage`],
    /// [`crate::WebIsland::on_frame_stage_when`], or
    /// [`crate::WebIsland::on_frame_observation_when`]), and single-window headless runs.
    ///
    /// ```no_run
    /// use rune::{App, AppSpec, FrameStage, StageBoundary, el};
    ///
    /// let spec = AppSpec::new("Demo", (320.0, 240.0), || (), |_, _| el());
    /// App::new(spec)
    ///     .on_frame_stage(|e| {
    ///         if e.stage() == FrameStage::Acquire && e.boundary() == StageBoundary::End {
    ///             let _ = (e.seq(), e.at());
    ///         }
    ///     })
    ///     .run();
    /// ```
    pub fn on_frame_stage(mut self, f: impl FnMut(&crate::FrameStageEvent) + 'static) -> Self {
        self.observability.on_frame_stage = Some(crate::frame::stage::StageRegistration {
            gate: None,
            hook: Box::new(f),
        });
        self
    }

    /// Like [`App::on_frame_stage`], but only activates when `gate` is enabled at scope entry.
    ///
    /// Sampled once before `FrameStage::Redraw` begins (and separately at out-of-frame scopes),
    /// so toggling `gate` mid-frame never splits a `Begin`/`End` pair. Replaces any prior stage
    /// callback registered on this window without affecting `on_frame_observation_when`.
    pub fn on_frame_stage_when(
        mut self,
        gate: crate::FrameGate,
        f: impl FnMut(&crate::FrameStageEvent) + 'static,
    ) -> Self {
        self.observability.on_frame_stage = Some(crate::frame::stage::StageRegistration {
            gate: Some(gate),
            hook: Box::new(f),
        });
        self
    }

    /// Runs on the UI thread for both stage boundaries and finished frame reports
    /// ([`FrameObservation`](crate::FrameObservation)) whenever `gate` is enabled at redraw entry.
    ///
    /// Keeps any independent `on_frame_encoded` / `on_frame_stage` consumers unaffected,
    /// preserves frame sequence continuity across disabled gaps, and closes `Redraw::End` before
    /// delivering `FrameObservation::Encoded`.
    pub fn on_frame_observation_when(
        mut self,
        gate: crate::FrameGate,
        f: impl FnMut(crate::FrameObservation<'_>) + 'static,
    ) -> Self {
        self.observability.on_frame_observation = Some(crate::frame::stage::ObservationRegistration {
            gate,
            hook: Box::new(f),
        });
        self
    }

    /// Runs on the UI thread when a native key event reaches this window, before Rune maps or
    /// routes it to focused controls or shortcuts.
    ///
    /// Reports only non-sensitive timing and routing metadata
    /// ([`WindowKeyEvent`](crate::WindowKeyEvent): receipt time, platform `input_time`,
    /// press/release, `repeat`, and whether a control had focus) — never key identity or text.
    /// Pair with [`App::on_frame_stage`], [`App::on_frame_encoded`], and
    /// [`App::on_frame_presented`] to separate OS/winit delivery, queueing, runtime/text work,
    /// and presentation latency. Zero-cost when unset.
    pub fn on_window_key(mut self, f: impl FnMut(&crate::WindowKeyEvent) + 'static) -> Self {
        self.observability.on_window_key = Some(Box::new(f));
        self
    }

    /// Runs on the UI thread when this window receives a native focus change, before Rune
    /// dispatches `App::on_focus` or `El::on_window_focus`.
    ///
    /// Unlike [`App::on_focus`] (a `fn` pointer for state updates), this accepts a read-only
    /// observability closure with the receipt timestamp and window key so telemetry stays
    /// independent of app logic. Zero-cost when unset.
    pub fn on_window_focus(mut self, f: impl FnMut(&crate::WindowFocusEvent) + 'static) -> Self {
        self.observability.on_window_focus = Some(Box::new(f));
        self
    }
    /// Runs on the UI thread after Rune dispatches a pointer or scroll interaction (down, up,
    /// synthesized click/tap, move, or scroll) on this window.
    ///
    /// Reports only privacy-safe metadata ([`WindowPointerEvent`](crate::WindowPointerEvent)):
    /// interaction kind, optional mouse button, logical window position, dispatch timestamp, platform `input_time`,
    /// window key, target `node_id`, static `role`, optional compile-time `trace_name`,
    /// `disabled`, and [`PointerHandled`](crate::PointerHandled) (`None`, `BuiltIn`, or
    /// `Handler`) — never dynamic element keys, text, or input content. Zero-cost when unset.
    pub fn on_window_pointer(mut self, f: impl FnMut(&crate::WindowPointerEvent) + 'static) -> Self {
        self.runtime.core.on_window_pointer = Some(std::rc::Rc::new(std::cell::RefCell::new(f)) as crate::frame::stage::SharedWindowPointer);
        self
    }

    /// Sets a process-wide programmatic commit duration threshold (`Duration::ZERO` disables it).
    ///
    /// When an outer commit exceeds `budget` (rate-limited to at most once per second), Rune emits
    /// [`DiagnosticCode::CommitOverBudget`](crate::DiagnosticCode::CommitOverBudget) under
    /// [`DiagnosticSubsystem::Runtime`](crate::DiagnosticSubsystem::Runtime) with phase timings
    /// (`view`, `layout`, `text`, `apply`), commit cause, and window key without writing to
    /// `stderr`. Setting the `RUNE_COMMIT_BUDGET_MS` environment variable to a positive value
    /// overrides this threshold and continues printing the summary line to `stderr` as well.
    /// No-op on `wasm32`.
    pub fn commit_budget(self, budget: std::time::Duration) -> Self {
        rune_runtime::runtime::watchdog::set_commit_budget(budget);
        self
    }

    /// Enables an opt-in native UI-thread stall watchdog for this app's desktop event loop
    /// (`Duration::ZERO` disables it).
    ///
    /// When omitted or zero, no helper thread is spawned. When set to a positive duration on
    /// macOS, Windows, or Linux, a single `"rune-stall-watchdog"` thread parks on a condition
    /// variable while the UI thread is idle between frames (zero polling wakeups) and watches an
    /// atomic phase slot (`view`, `poll`, `handler`, `update`, `layout`, `paint`, `present`) while
    /// a turn is running. If a single turn runs past `threshold`, it emits
    /// [`DiagnosticCode::UiStalled`](crate::DiagnosticCode::UiStalled) once from the watchdog
    /// thread while the UI thread is still blocked (naming the phase, window, elapsed
    /// milliseconds, and UI thread ID), and emits
    /// [`DiagnosticCode::UiResumed`](crate::DiagnosticCode::UiResumed) with the total elapsed
    /// duration once that turn completes. The thread shuts down and joins cleanly when the event
    /// loop exits. No-op on `wasm32`, iOS, Android, and headless runs.
    pub fn stall_watchdog(mut self, threshold: std::time::Duration) -> Self {
        self.stall_watchdog = (!threshold.is_zero()).then_some(threshold);
        self
    }

    /// Opts into sampling the UI thread's call stack when [`Self::stall_watchdog`] reports a
    /// stall, delivering a [`StallReport`](crate::StallReport) from the watchdog thread while the
    /// UI thread is still blocked.
    ///
    /// Has no effect unless [`Self::stall_watchdog`] is also set to a positive duration. When
    /// omitted, the watchdog never suspends the UI thread and emits
    /// [`DiagnosticCode::UiStalled`](crate::DiagnosticCode::UiStalled) unchanged.
    ///
    /// On macOS (`aarch64`, `x86_64`) and Windows (`x86_64`), the watchdog briefly suspends the UI
    /// thread without allocating or taking locks, confirms the same turn is still active, captures
    /// the stack (up to 64 [`CrashFrame`](crate::CrashFrame)s, innermost first), resumes the UI
    /// thread, and only then resolves loaded modules (including libraries loaded after launch) and
    /// unwinds on Windows. On other targets (including Linux, Windows `aarch64`, iOS, Android, and
    /// `wasm32`), no thread is suspended; desktop Linux still receives `StallReport` with an empty
    /// `frames` list, while `wasm32`, iOS, and Android are no-ops.
    ///
    /// `f` runs on the `"rune-stall-watchdog"` thread right after `UiStalled` is emitted, outside
    /// Rune's internal locks and inside [`std::panic::catch_unwind`]. Like
    /// [`on_diagnostic`](crate::on_diagnostic), keep it non-blocking and do not acquire locks the
    /// UI thread may hold.
    #[cfg_attr(target_arch = "wasm32", allow(unused_mut))]
    pub fn on_stall(mut self, f: impl Fn(&crate::StallReport) + Send + Sync + 'static) -> Self {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.on_stall = Some(std::sync::Arc::new(f));
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = f;
        }
        self
    }
}

impl<S: 'static> crate::WindowSpec<S> {
    /// Reports post-dispatch pointer and scroll interactions on this window, like
    /// [`App::on_window_pointer`].
    pub fn on_window_pointer(mut self, f: impl FnMut(&crate::WindowPointerEvent) + 'static) -> Self {
        self.app = self.app.on_window_pointer(f);
        self
    }
}

/// A UI-thread stall report delivered to [`App::on_stall`] from the watchdog thread while the UI
/// thread is still blocked.
///
/// Reuses [`CrashFrame`] (module basename, platform build ID, and offset from the module's load
/// base) so apps can symbolicate stall stacks with the same pipeline as [`CrashReport`].
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StallReport {
    /// Stable lowercase phase label (`"view"`, `"poll"`, `"handler"`, `"update"`, `"layout"`,
    /// `"paint"`, `"present"`, or `"turn"`), matching
    /// [`DiagnosticCode::UiStalled`](crate::DiagnosticCode::UiStalled).
    pub phase: &'static str,
    /// Active window key, when the stalled turn is scoped to a window.
    pub window: Option<String>,
    /// Elapsed duration of the stalled turn when detected.
    pub elapsed: std::time::Duration,
    /// Configured [`App::stall_watchdog`] threshold.
    pub threshold: std::time::Duration,
    /// The stalled UI thread's [`ThreadId`](std::thread::ThreadId).
    pub thread_id: std::thread::ThreadId,
    /// Sampled UI-thread stack frames, innermost first (up to 64).
    ///
    /// Empty if the turn finished before the thread could be sampled, sampling failed, or the
    /// current target does not support cross-thread stack sampling (currently supported on macOS
    /// `aarch64`/`x86_64` and Windows `x86_64`).
    pub frames: Vec<CrashFrame>,
}

impl StallReport {
    /// Formats a concise, human-readable multi-line summary for logs or diagnostics.
    #[must_use]
    pub fn details(&self) -> String {
        use std::fmt::Write as _;
        let mut out = String::new();
        let elapsed_ms = self.elapsed.as_millis();
        let threshold_ms = self.threshold.as_millis();
        match self.window.as_deref() {
            Some(win) => {
                writeln!(
                    out,
                    "stall: thread {:?} phase {} (window {win:?}) for {elapsed_ms} ms (threshold {threshold_ms} ms)",
                    self.thread_id, self.phase
                )
                .ok();
            }
            None => {
                writeln!(
                    out,
                    "stall: thread {:?} phase {} for {elapsed_ms} ms (threshold {threshold_ms} ms)",
                    self.thread_id, self.phase
                )
                .ok();
            }
        }
        for (idx, frame) in self.frames.iter().enumerate() {
            let module = if frame.module.is_empty() { "<unknown>" } else { frame.module.as_str() };
            match &frame.build_id {
                Some(id) => writeln!(out, "  #{idx:<2} {module} + 0x{:x} ({id})", frame.offset).ok(),
                None => writeln!(out, "  #{idx:<2} {module} + 0x{:x}", frame.offset).ok(),
            };
        }
        out
    }
}
