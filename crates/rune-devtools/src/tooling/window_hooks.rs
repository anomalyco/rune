//! Registers desktop window tooling callbacks (`DesktopInspectBridge`, `TraceRecorder`,
//! `WindowScriptSession`, launch/stall perf timers, interaction flush, and standalone headless
//! window entry points) into [`crate::window::tooling_hooks`].

#[cfg(any(
    feature = "tooling",
    feature = "hot",
    all(debug_assertions, feature = "json"),
    test, feature = "test-hooks",
))]
#[allow(unused_imports)] use std::time::Duration;

#[cfg(any(
    feature = "tooling",
    feature = "hot",
    all(debug_assertions, feature = "json"),
    test, feature = "test-hooks",
))]
#[allow(unused_imports)] use crate::time::Instant;
#[cfg(any(
    feature = "tooling",
    feature = "hot",
    all(debug_assertions, feature = "json"),
    test, feature = "test-hooks",
))]
#[allow(unused_imports)] use crate::window::tooling_hooks::{
    WINDOW_SCRIPT_NO_FRAME, WindowScriptSession, WindowScriptTarget, WindowScriptTurn,
};

#[cfg(any(
    feature = "tooling",
    feature = "hot",
    all(debug_assertions, feature = "json"),
    test, feature = "test-hooks",
))]
#[allow(unused_imports)] use super::{Ev, FrameTiming, Kind, Trace};

#[cfg(debug_assertions)]
fn perf_warn_timed(name: &'static str, f: &mut dyn FnMut()) {
    super::perf_warn::timed(name, f);
}

#[cfg(any(
    feature = "tooling",
    feature = "hot",
    all(debug_assertions, feature = "json"),
    test, feature = "test-hooks",
))]
fn start_inspect_bridge(
    path: &std::path::Path,
    wake: crate::runtime::Waker,
    default_window: Option<String>,
    background_locked: bool,
) -> Result<crate::window::tooling_hooks::InspectBridge, String> {
    let server = super::inspect_socket::transport::InspectServer::bind(
        path,
        super::dev_tooling_enabled(),
        wake,
    )?;
    Ok(Box::new(
        super::inspect_socket::desktop_host::InspectBridge::new(
            server,
            default_window,
            background_locked,
        ),
    ))
}

#[cfg(any(
    feature = "tooling",
    feature = "hot",
    all(debug_assertions, feature = "json"),
    test, feature = "test-hooks",
))]
impl crate::window::tooling_hooks::TraceRecorder for Trace {
    fn frame_timed(
        &mut self,
        rt: &mut crate::runtime::RuntimeCore,
        t_ms: f64,
        cpu_ms: f64,
        timing: crate::window::tooling_hooks::TraceFrameTiming,
    ) {
        self.frame_timed_core(
            rt,
            t_ms,
            cpu_ms,
            FrameTiming {
                target_ms: timing.target_ms,
                drawable: timing.drawable,
                continuous: timing.continuous,
                hz: timing.hz,
            },
        );
    }

    fn settle_presents(&mut self, wait: Duration) {
        Trace::settle_presents(self, wait);
    }
}

#[cfg(any(
    feature = "tooling",
    feature = "hot",
    all(debug_assertions, feature = "json"),
    test, feature = "test-hooks",
))]
fn open_window_trace(
    open: crate::window::tooling_hooks::TraceOpen<'_>,
) -> crate::window::tooling_hooks::TraceHandle {
    let mut trace = Trace::open_clock(open.path, open.size, open.fps, open.scale, "wall");
    trace.all = open.all;
    #[cfg(target_os = "macos")]
    if let Some((source, start)) = open.present {
        trace.record_presents(source, start);
    }
    trace.record_surface(open.surface, open.app_stats);
    Box::new(trace)
}

/// Wall-clock replay state for `--window-script FILE`, kept in `crate::tooling` so `window` never
/// names parsed script `Ev`/`Kind` types in production builds.
#[cfg(any(
    feature = "tooling",
    feature = "hot",
    all(debug_assertions, feature = "json"),
    test, feature = "test-hooks",
))]
#[doc(hidden)] pub struct WindowScriptCore {
    events: Vec<Ev>,
    next: usize,
    /// When the window's host was made: the no-frame wait counts from here.
    created: Instant,
    /// The window's first drawn frame: event times count from here.
    start: Option<Instant>,
    last_down: (f32, f32),
    /// Cached target centre for an in-progress `drag` with `"to"`.
    drag_target: Option<(f32, f32)>,
    /// An event could not run, or no frame came (`rune-script-error`): nothing more replays.
    stopped: bool,
    done_told: bool,
}

#[cfg(any(
    feature = "tooling",
    feature = "hot",
    all(debug_assertions, feature = "json"),
    test, feature = "test-hooks",
))]
impl WindowScriptCore {
    #[doc(hidden)] pub fn new(events: Vec<Ev>, created: Instant) -> Self {
        Self {
            events,
            next: 0,
            created,
            start: None,
            last_down: (0.0, 0.0),
            drag_target: None,
            stopped: false,
            done_told: false,
        }
    }

    /// The window drew its first frame at `at`; later calls change nothing.
    #[doc(hidden)] pub fn start(&mut self, at: Instant) {
        self.start.get_or_insert(at);
    }

    /// When the loop should next turn for the script: the next event's time, or, before the first
    /// frame, the moment the no-frame wait runs out. None once it ended.
    #[doc(hidden)] pub fn next_at(&self) -> Option<Instant> {
        if self.stopped {
            return None;
        }
        match self.start {
            None => self.created.checked_add(WINDOW_SCRIPT_NO_FRAME),
            Some(_) => self.next_event_at(),
        }
    }

    /// The wall-clock instant at which `event` is scheduled to replay (`start + event.t`).
    fn event_at(&self, event: &Ev) -> Option<Instant> {
        let start = self.start?;
        // A time no duration or instant can hold ends the replay here instead of panicking:
        // 1e300 s is a finite JSON number and a wait no clock can reach.
        let wait = Duration::try_from_secs_f64(event.t.max(0.0)).ok()?;
        start.checked_add(wait)
    }

    fn next_event_at(&self) -> Option<Instant> {
        if self.stopped {
            return None;
        }
        self.event_at(self.events.get(self.next)?)
    }

    /// The events due at `now`, in script order; each is handed out once. None before the first frame.
    #[doc(hidden)] pub fn take_due(&mut self, now: Instant) -> Vec<Ev> {
        let mut due = Vec::new();
        while let Some(at) = self.next_event_at()
            && at <= now
        {
            due.push(self.events[self.next].clone());
            self.next += 1;
        }
        due
    }

    /// Seconds measured since the first drawn frame (before it, since the host was made): what
    /// each printed line carries beside the script's own time.
    fn elapsed(&self, now: Instant) -> f64 {
        now.saturating_duration_since(self.start.unwrap_or(self.created))
            .as_secs_f64()
    }

    /// Runs the events due at `now`. `step` lands and feeds one event (`script_point`, then
    /// `script_input`): its point, and false for a kind a window does not replay, or why it could
    /// not land. Each printed line carries the script's time, then the measured one. A mark prints
    /// once the events before it ran, before the frame that shows them.
    #[doc(hidden)] pub fn replay(
        &mut self,
        now: Instant,
        mut step: impl FnMut(
            &Ev,
            (f32, f32),
            &mut Option<(f32, f32)>,
        ) -> Result<((f32, f32), bool), String>,
    ) -> WindowScriptTurn {
        let elapsed = self.elapsed(now);
        let mut turn = WindowScriptTurn::default();
        if self.start.is_none() {
            if !self.stopped
                && self
                    .created
                    .checked_add(WINDOW_SCRIPT_NO_FRAME)
                    .is_some_and(|at| now >= at)
            {
                turn.lines.push(format!(
                    "rune-script-error 0 {elapsed:.3} no frame was drawn within {} s: the script never started",
                    WINDOW_SCRIPT_NO_FRAME.as_secs()
                ));
                self.stop();
            }
            return turn;
        }
        for e in self.take_due(now) {
            if let Kind::Mark(name) = &e.kind {
                turn.lines
                    .push(format!("rune-mark {name} {} {elapsed:.3}", e.t));
                continue;
            }
            if matches!(e.kind, Kind::AwaitKey { .. }) {
                continue;
            }
            if e.kind.is_down() {
                self.drag_target = None;
            }
            let _input = if e.kind.stamps_input_time() {
                self.event_at(&e)
                    .map(|at| crate::input::time::scope(Some(at)))
            } else {
                None
            };
            match step(&e, self.last_down, &mut self.drag_target) {
                Ok((at, true)) => {
                    if e.kind.is_down() {
                        self.last_down = at;
                    }
                    if e.kind.is_up() {
                        self.drag_target = None;
                    }
                    if e.kind.stamps_input_time() {
                        turn.input = true;
                    }
                    turn.ran = true;
                }
                Ok((_, false)) => {
                    turn.lines.push(format!(
                        "rune-script-error {} {elapsed:.3} a window does not replay {:?}",
                        e.t, e.kind
                    ));
                    self.stop();
                    break;
                }
                Err(why) => {
                    turn.lines
                        .push(format!("rune-script-error {} {elapsed:.3} {why}", e.t));
                    self.stop();
                    break;
                }
            }
        }
        if let Some(t) = self.take_done() {
            turn.lines
                .push(format!("rune-script-done {t} {elapsed:.3}"));
        }
        turn
    }

    /// An event could not run: the replay ends here (the system's pointer stays dropped).
    #[doc(hidden)] pub fn stop(&mut self) {
        self.stopped = true;
    }

    /// The script's last event time, once, after every event has run.
    #[doc(hidden)] pub fn take_done(&mut self) -> Option<f64> {
        if self.stopped || self.done_told || self.start.is_none() || self.next < self.events.len() {
            return None;
        }
        self.done_told = true;
        Some(self.events.last().map_or(0.0, |e| e.t))
    }
}

#[cfg(any(
    feature = "tooling",
    feature = "hot",
    all(debug_assertions, feature = "json"),
    test, feature = "test-hooks",
))]
impl WindowScriptSession for WindowScriptCore {
    fn start(&mut self, at: Instant) {
        WindowScriptCore::start(self, at);
    }

    fn next_at(&self) -> Option<Instant> {
        WindowScriptCore::next_at(self)
    }

    fn replay_due(
        &mut self,
        now: Instant,
        target: &mut dyn WindowScriptTarget,
    ) -> WindowScriptTurn {
        self.replay(now, |e, last_down, drag_target| {
            let at = super::events::script_point(target.rt(), e, last_down, drag_target)?;
            let mut handled = false;
            target.with_driver(&mut |rt, driver| {
                handled = super::events::script_input_at(rt, driver, &e.kind, at, Some(e.t));
            });
            Ok((at, handled))
        })
    }
}

#[cfg(any(
    feature = "tooling",
    feature = "hot",
    all(debug_assertions, feature = "json"),
    test, feature = "test-hooks",
))]
fn open_window_script(
    args: &crate::app::Args,
    created: Instant,
) -> Option<Box<dyn WindowScriptSession>> {
    super::events::read_window_script(args).map(|events| {
        Box::new(WindowScriptCore::new(events, created)) as Box<dyn WindowScriptSession>
    })
}

#[cfg(any(test, feature = "test-hooks"))]
#[allow(dead_code)]
#[doc(hidden)] pub fn open_window_script_core(
    args: &crate::app::Args,
    created: Instant,
) -> Option<WindowScriptCore> {
    super::events::read_window_script(args).map(|events| WindowScriptCore::new(events, created))
}

#[cfg(any(feature = "tooling", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
fn headless_window_spec(
    spec: crate::AnyWindowSpec,
    args: crate::app::Args,
    scale: f32,
) -> Result<(), crate::app::StartError> {
    #[cfg(any(feature = "tooling", feature = "devtools", test, feature = "test-hooks"))]
    {
        use super::AnyWindowSpecHeadlessExt as _;
        spec.headless(args, scale)
    }
    #[cfg(not(any(feature = "tooling", feature = "devtools", test, feature = "test-hooks")))]
    {
        let _ = (args, scale);
        if spec.is_shared() {
            Err(crate::app::StartError::Headless(format!(
                "shared window {:?} must run alongside its primary window",
                spec.key()
            )))
        } else {
            Err(crate::app::StartError::Window(
                crate::app::WITHOUT_TOOLING.into(),
            ))
        }
    }
}

/// Lazily populates [`crate::window::tooling_hooks`] on first use by desktop `crate::window`.
#[doc(hidden)] pub fn ensure_window_hooks() {
    crate::window::tooling_hooks::register(crate::window::tooling_hooks::WindowToolingHooks {
        #[cfg(any(
            feature = "tooling",
            feature = "hot",
            all(debug_assertions, feature = "devtools"),
            test, feature = "test-hooks",
        ))]
        dev_tooling_enabled: super::dev_tooling_enabled,
        #[cfg(any(
            feature = "tooling",
            feature = "hot",
            all(debug_assertions, feature = "json"),
            test, feature = "test-hooks",
        ))]
        check_inspect_launch_support: || {
            super::inspect_socket::check_launch_support(super::dev_tooling_enabled())
        },
        #[cfg(any(
            feature = "tooling",
            feature = "hot",
            all(debug_assertions, feature = "json"),
            test, feature = "test-hooks",
        ))]
        start_inspect_bridge,
        #[cfg(debug_assertions)]
        launch_run_starts: super::perf_warn::launch::run_starts,
        #[cfg(debug_assertions)]
        launch_first_frame: super::perf_warn::launch::first_frame,
        #[cfg(debug_assertions)]
        perf_warn_timed,
        #[cfg(any(feature = "tooling", feature = "hot", all(feature = "devtools", not(target_arch = "wasm32")), test, feature = "test-hooks"))]
        flush_interaction: super::interaction::flush,
        #[cfg(any(
            feature = "tooling",
            feature = "hot",
            all(debug_assertions, feature = "json"),
            test, feature = "test-hooks",
        ))]
        open_trace: open_window_trace,
        #[cfg(any(
            feature = "tooling",
            feature = "hot",
            all(debug_assertions, feature = "json"),
            test, feature = "test-hooks",
        ))]
        open_window_script,
        #[cfg(any(feature = "tooling", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
        headless_window_spec,
    });
}
