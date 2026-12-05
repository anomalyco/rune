//! Building and running the event loop every native window shares.
#[cfg(not(target_arch = "wasm32"))]
use std::rc::Rc;
#[cfg(not(target_arch = "wasm32"))]
use winit::event_loop::{ControlFlow, EventLoop};

#[cfg(not(target_arch = "wasm32"))]
use crate::app::App;
use crate::tooling::Args;
#[cfg(not(target_arch = "wasm32"))]
use crate::windows::WindowSpec;
#[cfg(not(target_arch = "wasm32"))]
use super::{WakeEvent, Windows};
use super::Factory;

/// Process-level settings extracted from `App` or `RunOptions` before building the event loop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
struct LaunchConfig {
    accessory: bool,
    open_inactive: bool,
    single_instance_dbus: bool,
    prewarm: bool,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    cpu_first: crate::CpuFirst,
}

impl LaunchConfig {
    #[cfg(not(target_arch = "wasm32"))]
    #[cfg_attr(any(target_os = "android", target_os = "ios"), allow(dead_code))]
    fn for_app<S>(app: &App<S>) -> Self {
        Self {
            accessory: app.accessory,
            open_inactive: app.open_inactive,
            single_instance_dbus: app.single_instance_dbus,
            prewarm: app.gpu.is_none(),
            cpu_first: app.cpu_first,
        }
    }

    #[cfg(not(target_os = "android"))]
    const fn for_windows(options: crate::RunOptions) -> Self {
        Self {
            accessory: options.accessory,
            open_inactive: false,
            single_instance_dbus: true,
            prewarm: true,
            cpu_first: crate::CpuFirst::Auto,
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(any(target_os = "android", target_os = "ios"), allow(dead_code))]
pub fn run<S: 'static>(app: App<S>, args: Args) -> Result<(), String> {
    let config = LaunchConfig::for_app(&app);
    run_configured(Box::new(move |_| vec![WindowSpec::from_app("main", app).into()]), args, config)
}

pub(crate) fn run_windows(factory: Factory, args: Args, options: crate::RunOptions) -> Result<(), String> {
    #[cfg(target_os = "android")]
    {
        let _ = (args, options);
        return crate::platform::android::run_windows(factory);
    }
    #[cfg(not(target_os = "android"))]
    run_configured(factory, args, LaunchConfig::for_windows(options))
}

/// Without a display (no `WAYLAND_DISPLAY` or `DISPLAY`, a refused X11 connection) the event
/// loop can't be built.
#[cfg(not(target_arch = "wasm32"))]
fn event_loop_error(error: winit::error::EventLoopError) -> String {
    format!("event loop: {error}")
}

/// Formats an error returned by `event_loop.run_app`, preferring a captured Wayland display
/// failure over winit's opaque `ExitFailure(code)`.
#[cfg(any(test, not(target_arch = "wasm32")))]
fn format_run_error(error: winit::error::EventLoopError, display_error: Option<&str>) -> String {
    match (error, display_error) {
        (winit::error::EventLoopError::ExitFailure(_), Some(cause)) => {
            format!("run: the display connection failed: {cause}")
        }
        (error, _) => format!("run: {error}"),
    }
}

/// Resolves `try_run`'s result once `event_loop.run_app` returns: re-raises a panic caught at
/// the macOS callback boundary first, then surfaces a loop error or a startup window creation
/// error when no initial window could be created.
#[cfg(any(test, not(target_arch = "wasm32")))]
pub(crate) fn finish_run(
    result: Result<(), winit::error::EventLoopError>,
    display_error: Option<&str>,
    startup_error: Option<String>,
    panic: Option<super::panic_trap::PanicPayload>,
) -> Result<(), String> {
    if let Some(panic) = panic {
        std::panic::resume_unwind(panic);
    }
    match (result, startup_error) {
        (Err(error), _) => Err(format_run_error(error, display_error)),
        (Ok(()), Some(error)) => Err(error),
        (Ok(()), None) => Ok(()),
    }
}

/// How `run_configured` finishes after `shutdown_prewarm()`.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ExitAction {
    /// All warm-up workers exited cleanly (or a caught callback panic must unwind): drop
    /// windows and return from `run_configured` normally.
    Return,
    /// A warm-up worker stayed blocked inside a driver call past the shutdown bound: end the
    /// process without running window or libc exit destructors underneath it.
    EndProcess { code: i32, message: String },
}

/// Pure exit decision combining warm-up shutdown outcome, run result, and pixel-check status.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn exit_action(
    warm: crate::render::ShutdownOutcome,
    has_panic: bool,
    run_error: Option<&str>,
    pixel_check_failed: bool,
) -> ExitAction {
    if has_panic {
        return ExitAction::Return;
    }
    match warm {
        crate::render::ShutdownOutcome::Drained => ExitAction::Return,
        crate::render::ShutdownOutcome::TimedOut { remaining } => {
            let secs = crate::render::warm_machine::SHUTDOWN_TIMEOUT.as_secs();
            let note = format!(
                "rune: {remaining} GPU warm-up thread(s) did not finish within {secs} s before exit; ending process without destructors"
            );
            match run_error {
                Some(error) => ExitAction::EndProcess {
                    code: 1,
                    message: format!("rune: {error}\n{note}"),
                },
                None => ExitAction::EndProcess {
                    code: if pixel_check_failed { 3 } else { 0 },
                    message: note,
                },
            }
        }
    }
}

#[cfg(target_arch = "wasm32")]
fn run_configured(_: Factory, _: Args, _: LaunchConfig) -> Result<(), String> {
    Err("native window factories are unsupported on web; use App::run for one canvas".into())
}

#[cfg(not(target_arch = "wasm32"))]
#[allow(unsafe_code)]
fn run_configured(factory: Factory, args: Args, config: LaunchConfig) -> Result<(), String> {
    let _ = (config.accessory, config.open_inactive, config.single_instance_dbus);
    // A relaunch goes on once the app it restarts has exited.
    crate::render::reopen_prewarm();
    crate::relaunch::wait_for_previous();
    super::displays::reset();
    super::display_queue::reset_closed();
    crate::tooling::perf_warn::launch::run_starts();
    crate::platform::ready_signal::run_starts();
    // `App::open_inactive` and `RUNE_OPEN_INACTIVE` leave activation alone at launch while
    // keeping a regular app's Dock icon and default menu bar.
    #[cfg(target_os = "macos")]
    let activation = crate::platform::macos::launch_policy::LaunchActivation::resolve(
        config.accessory,
        config.open_inactive,
        std::env::var_os("RUNE_OPEN_INACTIVE").is_some(),
    );
    // AppKit's saved window state would hold the first window off the screen until the app has
    // launched.
    #[cfg(target_os = "macos")]
    crate::platform::macos::launch::ignore_saved_windows();
    // Beside AppKit's start: whether there is a window server session to launch in (read below,
    // before the loop runs), and what AppKit would otherwise wait for on this thread.
    #[cfg(target_os = "macos")]
    let beside = crate::platform::macos::launch::begin(activation.takes_activation())
        .inspect_err(|_| crate::render::discard_prewarm())?;
    // While AppKit starts up (skip when the app already supplied its own GPU, or on macOS when
    // no Metal device exists / `CpuFirst::Only` opens on the CPU renderer).
    #[cfg(target_os = "macos")]
    let prewarm = config.prewarm && !super::macos::skip_prewarm(config.cpu_first);
    #[cfg(not(target_os = "macos"))]
    let prewarm = config.prewarm;
    if prewarm {
        crate::render::prewarm_gpu();
    }
    #[allow(unused_mut)]
    let mut builder = EventLoop::<WakeEvent>::with_user_event();
    #[cfg(target_os = "macos")]
    if activation.inactive {
        use winit::platform::macos::{ActivationPolicy, EventLoopBuilderExtMacOS};
        if activation.accessory_policy {
            builder.with_activation_policy(ActivationPolicy::Accessory).with_default_menu(false);
        }
        builder.with_activate_ignoring_other_apps(activation.activate_ignoring_other_apps());
    }
    // Create the first window in `applicationDidFinishLaunching:` by default so AppKit finishes
    // Launch Services and Dock handoff before windows, delegate hooks, and winit's running state
    // initialize. `RUNE_WINDOW_BEFORE_LAUNCH` opts back into `applicationWillFinishLaunching:`;
    // `RUNE_WINDOW_AFTER_LAUNCH` always keeps post-launch order.
    #[cfg(target_os = "macos")]
    if crate::platform::macos::launch_policy::should_init_before_finish_launching(
        config.accessory,
        std::env::var_os("RUNE_WINDOW_AFTER_LAUNCH").is_some(),
        std::env::var_os("RUNE_WINDOW_BEFORE_LAUNCH").is_some(),
    ) {
        use winit::platform::macos::EventLoopBuilderExtMacOS;
        builder.with_init_before_finish_launching(true);
    }
    // A regular app's menu bar is made once its first window's first frame is on its way, in
    // the same turn of the launch (`native_menu::bar_ready`): winit's default menu, which it
    // installs before the first window, with it. `RUNE_MENU_BEFORE_WINDOW` keeps the old order.
    #[cfg(target_os = "macos")]
    if !config.accessory && std::env::var_os("RUNE_MENU_BEFORE_WINDOW").is_none() {
        use winit::platform::macos::EventLoopBuilderExtMacOS;
        builder.with_default_menu(false);
        crate::native_menu::bar_waits();
    }
    // The desktop's light or dark preference, asked for on its own thread from here: the first
    // window waits for the answer, and by then has it (`portal_appearance::begin`).
    #[cfg(all(target_os = "linux", feature = "dbus"))]
    crate::platform::portal_appearance::begin();
    let event_loop = builder.build().inspect_err(|_| { let _ = crate::render::shutdown_prewarm(); }).map_err(event_loop_error)?;
    #[cfg(target_os = "macos")]
    if !beside.session() {
        let _ = crate::render::shutdown_prewarm();
        return Err("event loop: no window server session (no one is logged in to this Mac)".into());
    }
    crate::marks::mark("loop.built");
    // winit's table for the keyboard layout, which the first key or mouse message would build on
    // this thread (8-10 ms, every virtual key through `ToUnicodeEx`): built beside the launch.
    #[cfg(target_os = "windows")]
    {
        // SAFETY: no arguments; this thread runs the loop.
        let thread = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
        std::thread::Builder::new().name("rune-keyboard-layout".into()).spawn(move || winit::platform::windows::warm_keyboard_layout(thread)).ok();
    }
    event_loop.set_control_flow(ControlFlow::Wait);
    #[cfg(target_os = "macos")]
    crate::platform::app_icon::launched();
    let proxy = event_loop.create_proxy();
    let turn = proxy.clone();
    crate::popup_menu::start(std::sync::Arc::new(move || {
        // Coalesce pending turns while a modal loop's timer fires so at most one `WakeEvent::Turn`
        // waits in the queue at a time.
        if !TURN_QUEUED.swap(true, std::sync::atomic::Ordering::AcqRel)
            && turn.send_event(WakeEvent::Turn).is_err()
        {
            TURN_QUEUED.store(false, std::sync::atomic::Ordering::Release);
        }
    }));
    let mut windows = Windows {
        factory: Some(factory), args, proxy, hosts: Vec::new(), gpu: Rc::default(),
        any_shown: false, startup_error: None,
        #[cfg(target_os = "macos")]
        panic: super::panic_trap::PanicTrap::default(),
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        display_error: None,
        wayland_wake: super::wayland_wake::State::default(),
        on_display_close: Vec::new(),
        display_watch: super::displays::DisplayWatch::default(),
        power_watch: crate::power::PowerWatch::default(),
        session_lock: super::session_lock::SessionLockController::default(),
        focus_order: super::app_drag::FocusOrder::default(),
        free_overlay_slots: Vec::new(),
        quit_cleanup: crate::quit::cleanup::CleanupDriver::for_process(),
        #[cfg(all(debug_assertions, not(target_os = "android")))]
        dev_state: None,
    };
    crate::open_url::incoming::prepare();
    crate::open_url::instance::start_dbus(config.single_instance_dbus);
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    let wayland_display_ptr = winit::raw_window_handle::HasDisplayHandle::display_handle(&event_loop)
        .ok()
        .and_then(|display| match display.as_raw() {
            winit::raw_window_handle::RawDisplayHandle::Wayland(wl) => Some(wl.display.as_ptr() as usize),
            _ => None,
        });
    crate::marks::mark("loop.run");
    let result = event_loop.run_app(&mut windows);
    crate::marks::mark("loop.exited");
    // Winit owns `wl_display` and has closed it now that `run_app` returned. Mark any surviving
    // pooled `SharedGlobals` dead even if `run_app` errored out before invoking `exiting`.
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    if let Some(ptr) = wayland_display_ptr {
        crate::platform::layer_shell::SharedGlobals::mark_display_dead(ptr);
        crate::platform::wayland::drop::mark_display_dead(ptr);
        crate::platform::wayland::serial::wire::mark_display_dead(ptr);
    }
    // The windows' interaction timing queued its last rollups as they closed.
    crate::tooling::interaction::flush();
    let warm_shutdown = crate::render::shutdown_prewarm();
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    {
        crate::platform::wayland::primary_selection::wire::shutdown();
        crate::platform::wayland::drop::shutdown();
        #[cfg(x11)]
        crate::platform::x11::drag_source::shutdown();
        crate::platform::wayland::backdrop::shutdown();
        crate::platform::wayland::presentation::shutdown();
        crate::platform::wayland::serial::wire::shutdown();
    }
    crate::clipboard::shutdown(); // Also cover an event-loop error before `exiting`.
    crate::platform::ready_signal::clear();
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    let display_error = windows.display_error.take();
    #[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
    let display_error: Option<String> = None;
    let startup_error = windows.startup_error.take();
    #[cfg(target_os = "macos")]
    let panic = windows.panic.take();
    #[cfg(not(target_os = "macos"))]
    let panic = None;
    let pixel_check_failed = crate::render::loop_pixel_check_failed();
    let run_error = match (&result, startup_error.as_deref()) {
        (Err(winit::error::EventLoopError::ExitFailure(_)), _) if display_error.is_some() => {
            Some(format!("run: the display connection failed: {}", display_error.as_deref().unwrap_or("")))
        }
        (Err(error), _) => Some(format!("run: {error}")),
        (Ok(()), Some(error)) => Some(error.to_owned()),
        (Ok(()), None) => None,
    };
    match exit_action(warm_shutdown, panic.is_some(), run_error.as_deref(), pixel_check_failed) {
        ExitAction::Return => {
            // An orderly exit: the windows and their renderers go here. `RUNE_LOOP_CHECK=2` found a
            // differing picture: the process ends with 3, as a fast exit does (`quit::end_process`).
            #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
            if wayland_display_ptr.is_some()
                && (display_error.is_some() || result.is_err())
                && !windows.hosts.is_empty()
            {
                std::mem::forget(windows);
            } else {
                drop(windows);
            }
            #[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
            drop(windows);
            if panic.is_none() && pixel_check_failed { std::process::exit(3); }
            finish_run(result, display_error.as_deref(), startup_error, panic)
        }
        ExitAction::EndProcess { code, message } => {
            eprintln!("{message}");
            std::mem::forget(windows);
            crate::quit::end_process_with_code(code)
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
static TURN_QUEUED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(not(target_arch = "wasm32"))]
impl Windows {
    /// The idle turn winit runs between its message loops, run while a native menu's modal
    /// loop holds winit's (`WakeEvent::Turn`): hosts whose timers are due resume, then
    /// `about_to_wait` draws overlays, answers assistive clients and sets the next wake.
    pub(super) fn turn(&mut self, event_loop: &winit::event_loop::ActiveEventLoop) {
        use std::cell::Cell;
        use winit::application::ApplicationHandler;
        thread_local! {
            static RUNNING: Cell<bool> = const { Cell::new(false) };
        }
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) { RUNNING.with(|r| r.set(false)); }
        }
        TURN_QUEUED.store(false, std::sync::atomic::Ordering::Release);
        if RUNNING.with(|r| r.replace(true)) {
            return;
        }
        let _reset = Reset;
        let now = crate::time::now();
        for host in self.hosts.iter_mut().flatten() {
            if let Some(due) = host.wake_deadline().filter(|&due| due <= now) {
                host.new_events(event_loop, winit::event::StartCause::ResumeTimeReached { start: due, requested_resume: due });
            }
        }
        self.about_to_wait(event_loop);
        self.cleanup(event_loop);
    }
}

#[test]
fn an_event_loop_that_cant_start_is_an_error_naming_the_event_loop() {
    let error = event_loop_error(winit::error::EventLoopError::RecreationAttempt);
    assert!(error.starts_with("event loop: ") && error.contains("recreated"), "{error}");
}

#[test]
fn run_exit_failure_reports_captured_display_error() {
    let proto = format_run_error(
        winit::error::EventLoopError::ExitFailure(71),
        Some("Protocol error 2 on object wl_surface@7"),
    );
    assert_eq!(proto, "run: the display connection failed: Protocol error 2 on object wl_surface@7");

    let io = format_run_error(
        winit::error::EventLoopError::ExitFailure(32),
        Some("Broken pipe (os error 32)"),
    );
    assert_eq!(io, "run: the display connection failed: Broken pipe (os error 32)");

    // Without a captured display error, ExitFailure keeps winit's message.
    let opaque = format_run_error(winit::error::EventLoopError::ExitFailure(1), None);
    assert_eq!(opaque, "run: Exit Failure: 1");

    // Non-ExitFailure errors are never replaced by a display error string.
    let other = format_run_error(
        winit::error::EventLoopError::RecreationAttempt,
        Some("Broken pipe (os error 32)"),
    );
    assert!(other.starts_with("run: ") && other.contains("recreated"), "{other}");
}

#[test]
fn finish_run_returns_startup_window_error_when_the_loop_exits_cleanly() {
    assert_eq!(finish_run(Ok(()), None, None, None), Ok(()));
    assert_eq!(
        finish_run(Ok(()), None, Some("could not create the window main: no GPU adapter".into()), None),
        Err("could not create the window main: no GPU adapter".into()),
    );
    assert_eq!(
        finish_run(
            Err(winit::error::EventLoopError::ExitFailure(71)),
            Some("Protocol error 2 on object wl_surface@7"),
            Some("could not create the window main: no GPU adapter".into()),
            None,
        ),
        Err("run: the display connection failed: Protocol error 2 on object wl_surface@7".into()),
    );
}

#[test]
fn finish_run_resumes_a_captured_panic_ahead_of_exit_status_and_startup_errors() {
    let err = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        finish_run(
            Err(winit::error::EventLoopError::ExitFailure(71)),
            Some("Protocol error 2"),
            Some("startup error".into()),
            Some(Box::new("original callback panic")),
        )
    })).expect_err("captured panic must unwind out of finish_run");
    assert_eq!(err.downcast_ref::<&str>(), Some(&"original callback panic"));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn exit_action_returns_when_drained_and_ends_process_without_destructors_on_timeout() {
    use crate::render::ShutdownOutcome;

    assert_eq!(exit_action(ShutdownOutcome::Drained, false, None, false), ExitAction::Return);
    assert_eq!(exit_action(ShutdownOutcome::Drained, false, Some("err"), false), ExitAction::Return);
    assert_eq!(exit_action(ShutdownOutcome::TimedOut { remaining: 1 }, true, None, false), ExitAction::Return);

    let secs = crate::render::warm_machine::SHUTDOWN_TIMEOUT.as_secs();
    assert_eq!(
        exit_action(ShutdownOutcome::TimedOut { remaining: 1 }, false, None, false),
        ExitAction::EndProcess {
            code: 0,
            message: format!("rune: 1 GPU warm-up thread(s) did not finish within {secs} s before exit; ending process without destructors"),
        },
    );
    assert_eq!(
        exit_action(ShutdownOutcome::TimedOut { remaining: 2 }, false, None, true),
        ExitAction::EndProcess {
            code: 3,
            message: format!("rune: 2 GPU warm-up thread(s) did not finish within {secs} s before exit; ending process without destructors"),
        },
    );
    assert_eq!(
        exit_action(ShutdownOutcome::TimedOut { remaining: 1 }, false, Some("run: display failed"), false),
        ExitAction::EndProcess {
            code: 1,
            message: format!("rune: run: display failed\nrune: 1 GPU warm-up thread(s) did not finish within {secs} s before exit; ending process without destructors"),
        },
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn launch_config_forwards_open_inactive_and_preserves_normal_launch_activation() {
    #[cfg(target_os = "macos")]
    use crate::platform::macos::launch_policy::LaunchActivation;
    #[cfg(not(target_os = "macos"))]
    use crate::platform::macos_launch_policy::LaunchActivation;

    let normal = App::new(crate::AppSpec::new("normal", (200.0, 100.0), || (), |_, _| crate::el()));
    let normal_cfg = LaunchConfig::for_app(&normal);
    assert!(!normal_cfg.accessory);
    assert!(!normal_cfg.open_inactive);
    let normal_act = LaunchActivation::resolve(normal_cfg.accessory, normal_cfg.open_inactive, false);
    assert!(!normal_act.inactive);
    assert!(normal_act.takes_activation());
    assert!(normal_act.activate_ignoring_other_apps());

    let inactive = App::new(crate::AppSpec::new("inactive", (200.0, 100.0), || (), |_, _| crate::el()))
        .open_inactive();
    let inactive_cfg = LaunchConfig::for_app(&inactive);
    assert!(!inactive_cfg.accessory);
    assert!(inactive_cfg.open_inactive);
    let inactive_act = LaunchActivation::resolve(inactive_cfg.accessory, inactive_cfg.open_inactive, false);
    assert!(inactive_act.inactive);
    assert!(!inactive_act.accessory_policy, "open_inactive must keep the regular Dock icon and menu");
    assert!(!inactive_act.takes_activation());
    assert!(!inactive_act.activate_ignoring_other_apps());

    let accessory = App::new(crate::AppSpec::new("acc", (200.0, 100.0), || (), |_, _| crate::el()))
        .accessory();
    let accessory_cfg = LaunchConfig::for_app(&accessory);
    assert!(accessory_cfg.accessory);
    assert!(!accessory_cfg.open_inactive);
    let accessory_act = LaunchActivation::resolve(accessory_cfg.accessory, accessory_cfg.open_inactive, false);
    assert!(accessory_act.inactive);
    assert!(accessory_act.accessory_policy);
    assert!(!accessory_act.takes_activation());
    assert!(!accessory_act.activate_ignoring_other_apps());

    let windows_default = LaunchConfig::for_windows(crate::RunOptions::default());
    assert!(!windows_default.accessory);
    assert!(!windows_default.open_inactive);

    let windows_acc = LaunchConfig::for_windows(crate::RunOptions { accessory: true });
    assert!(windows_acc.accessory);
    assert!(!windows_acc.open_inactive);
}
