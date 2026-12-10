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
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
struct LaunchConfig {
    accessory: bool,
    open_inactive: bool,
    single_instance_dbus: bool,
    prewarm: bool,
    #[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
    opens_at_launch: bool,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    cpu_first: crate::CpuFirst,
    #[cfg(not(target_arch = "wasm32"))]
    service_messages: Vec<String>,
}

impl LaunchConfig {
    #[cfg(not(target_arch = "wasm32"))]
    #[cfg_attr(any(target_os = "android", target_os = "ios"), allow(dead_code))]
    fn for_app<S: 'static>(app: &App<S>) -> Self {
        let opens_at_launch = app.opens_at_launch();
        Self {
            accessory: app.accessory,
            open_inactive: app.open_inactive,
            single_instance_dbus: app.single_instance_dbus,
            prewarm: app.gpu.is_none() && opens_at_launch,
            opens_at_launch,
            cpu_first: app.cpu_first,
            service_messages: app.collect_service_messages(),
        }
    }

    #[cfg(not(target_os = "android"))]
    fn for_windows(options: crate::RunOptions) -> Self {
        let opens_at_launch = !options.accessory;
        Self {
            accessory: options.accessory,
            open_inactive: false,
            single_instance_dbus: true,
            prewarm: opens_at_launch,
            opens_at_launch,
            cpu_first: crate::CpuFirst::Auto,
            #[cfg(not(target_arch = "wasm32"))]
            service_messages: Vec::new(),
        }
    }

    #[cfg(any(target_os = "macos", test))]
    #[cfg_attr(all(test, target_arch = "wasm32"), allow(dead_code))]
    const fn macos_warm_launch(&self) -> bool {
        self.opens_at_launch && !self.accessory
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
        if args.inspect_socket.is_some() {
            return Err("--inspect-socket is not supported on Android".to_owned());
        }
        let _ = options;
        return crate::platform::android::run_windows(factory);
    }
    #[cfg(not(target_os = "android"))]
    run_configured(factory, args, LaunchConfig::for_windows(options))
}

/// Without a display (no `WAYLAND_DISPLAY` or `DISPLAY`, a refused X11 connection) the event
/// loop can't be built.
#[cfg(not(target_arch = "wasm32"))]
#[cold]
#[inline(never)]
fn event_loop_error(error: winit::error::EventLoopError) -> String {
    format!("event loop: {error}")
}

/// Formats an error returned by `event_loop.run_app`, preferring a captured Wayland display
/// failure over winit's opaque `ExitFailure(code)`.
#[cfg(any(test, not(target_arch = "wasm32")))]
#[cold]
#[inline(never)]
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

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
fn mark_wayland_display_dead(ptr: usize) {
    crate::platform::wayland::teardown::mark_display_dead(ptr);
    if std::thread::panicking() {
        crate::platform::wayland::transient::shutdown();
        #[cfg(all(any(test, feature = "native-file-dialog"), target_os = "linux"))]
        crate::platform::wayland::foreign::wire::shutdown();
    }
}

/// Runs `on_drop` once with `display_ptr` on scope exit (normal return or panic unwind).
/// Declared after `Windows` in `run_configured` so foreign-display holders are marked dead
/// before `Windows` drops if `EventLoop::run_app` unwinds after disconnecting `wl_display`.
#[cfg(any(
    all(test, not(target_arch = "wasm32")),
    all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))
))]
struct DisplayCloseGuard<F: FnOnce(usize)> {
    display_ptr: Option<usize>,
    on_drop: Option<F>,
}

#[cfg(any(
    all(test, not(target_arch = "wasm32")),
    all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))
))]
impl<F: FnOnce(usize)> DisplayCloseGuard<F> {
    fn new(display_ptr: Option<usize>, on_drop: F) -> Self {
        Self { display_ptr, on_drop: Some(on_drop) }
    }
}

#[cfg(any(
    all(test, not(target_arch = "wasm32")),
    all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))
))]
impl<F: FnOnce(usize)> Drop for DisplayCloseGuard<F> {
    fn drop(&mut self) {
        if let (Some(ptr), Some(on_drop)) = (self.display_ptr.take(), self.on_drop.take()) {
            on_drop(ptr);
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
    #[cfg(any(feature = "tooling", feature = "hot", debug_assertions, test))]
    if args.inspect_socket.is_some() {
        crate::tooling::inspect_socket::check_launch_support(crate::tooling::dev_tooling_enabled())?;
    }
    #[cfg(not(any(feature = "tooling", feature = "hot", debug_assertions, test)))]
    {
        if args.inspect_socket.is_some() {
            return Err(crate::tooling::inspect_socket::TOOLING_DISABLED_ERROR.to_owned());
        }
        if args.window_script.is_some() || args.trace.is_some() {
            return Err(crate::tooling::WITHOUT_TOOLING.to_owned());
        }
    }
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
    )
    .with_inspect_background(
        args.inspect_background && crate::tooling::dev_tooling_enabled(),
    );
    // AppKit's saved window state would hold the first window off the screen until the app has
    // launched.
    #[cfg(target_os = "macos")]
    crate::platform::macos::launch::ignore_saved_windows();
    // Beside AppKit's start: whether there is a window server session to launch in (read below,
    // before the loop runs), and what AppKit would otherwise wait for on this thread.
    #[cfg(target_os = "macos")]
    let beside = crate::platform::macos::launch::begin(
        activation.takes_activation(),
        config.macos_warm_launch(),
    )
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
        if activation.prohibited_policy {
            builder.with_activation_policy(ActivationPolicy::Prohibited).with_default_menu(false);
        } else if activation.accessory_policy {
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
    if !config.accessory && !activation.prohibited_policy && std::env::var_os("RUNE_MENU_BEFORE_WINDOW").is_none() {
        use winit::platform::macos::EventLoopBuilderExtMacOS;
        builder.with_default_menu(false);
        crate::native_menu::bar_waits();
    }
    // The desktop's light or dark preference, asked for on its own thread from here: the first
    // window waits for the answer, and by then has it (`portal_appearance::begin`).
    #[cfg(all(target_os = "linux", feature = "dbus"))]
    crate::platform::portal_appearance::begin();
    let event_loop = builder.build().inspect_err(|_| { let _ = crate::render::shutdown_prewarm(); }).map_err(event_loop_error)?;
    #[cfg(target_os = "linux")]
    crate::platform::text_scale::set_linux_display(
        winit::platform::wayland::EventLoopExtWayland::is_wayland(&event_loop),
    );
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
    #[cfg(any(feature = "tooling", feature = "hot", debug_assertions, test))]
    let inspect = if let Some(path) = args.inspect_socket.as_deref() {
        let wake_proxy = proxy.clone();
        let wake: crate::runtime::Waker = std::sync::Arc::new(move || {
            wake_proxy.send_event(WakeEvent::InspectSocket).ok();
        });
        let server = crate::tooling::inspect_socket::transport::InspectServer::bind(
            path,
            crate::tooling::dev_tooling_enabled(),
            wake,
        )?;
        Some(super::host::inspect::InspectBridge::new(server, args.window.clone(), args.inspect_background))
    } else {
        None
    };
    let mut windows = Windows {
        factory: Some(factory), args, proxy, hosts: Vec::new(), gpu: Rc::default(),
        retired_gpus: super::retire::RetireSet::default(),
        any_shown: false, startup_error: None,
        #[cfg(target_os = "macos")]
        panic: super::panic_trap::PanicTrap::default(),
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        display_error: None,
        wayland_wake: super::wayland_wake::State::default(),
        on_display_close: Vec::new(),
        display_watch: super::displays::DisplayWatch::default(),
        power_watch: crate::power::PowerWatch::default(),
        clipboard_watch: crate::clipboard::watch::ClipboardWatch::default(),
        session_lock: super::session_lock::SessionLockController::default(),
        focus_order: super::app_drag::FocusOrder::default(),
        free_overlay_slots: Vec::new(),
        quit_cleanup: crate::quit::cleanup::CleanupDriver::for_process(),
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        deferred_flash_quit: Default::default(),
        #[cfg(all(debug_assertions, not(target_os = "android")))]
        dev_state: None,
        #[cfg(any(feature = "tooling", feature = "hot", debug_assertions, test))]
        inspect,
    };
    crate::open_url::incoming::prepare();
    crate::app::service::prepare(&config.service_messages);
    crate::open_url::instance::start_dbus(config.single_instance_dbus);
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    let wayland_display_ptr = winit::raw_window_handle::HasDisplayHandle::display_handle(&event_loop)
        .ok()
        .and_then(|display| match display.as_raw() {
            winit::raw_window_handle::RawDisplayHandle::Wayland(wl) => Some(wl.display.as_ptr().addr()),
            _ => None,
        });
    // Declared after `windows` so on panic unwind out of `run_app` (after winit drops
    // `event_loop` and disconnects `wl_display`) foreign-display handles are marked dead *before*
    // `windows` drops.
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    if let Some(ptr) = wayland_display_ptr {
        crate::platform::wayland::popup::wire::register_display_thread(ptr);
    }
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    let dead_display_guard = DisplayCloseGuard::new(wayland_display_ptr, mark_wayland_display_dead);
    #[cfg(target_os = "linux")]
    let linux_display_guard = {
        struct Guard;
        impl Drop for Guard {
            fn drop(&mut self) { crate::render::set_linux_display_handle(None); }
        }
        crate::render::set_linux_display_handle(Some(event_loop.owned_display_handle()));
        Guard
    };
    crate::marks::mark("loop.run");
    let result = event_loop.run_app(&mut windows);
    crate::marks::mark("loop.exited");
    // Winit owns `wl_display` and has closed it now that `run_app` returned. Mark every surviving
    // `SharedGlobals` (including evicted entries) and wire controller dead, and detach any
    // surviving `SessionLockWire` directly without relying on `DisplayPool` or `wl_display` ptr.
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    {
        drop(dead_display_guard);
        windows.session_lock.forget_wayland();
    }
    // The windows' interaction timing queued its last rollups as they closed.
    crate::tooling::interaction::flush();
    let warm_shutdown = crate::render::shutdown_prewarm();
    #[cfg(target_os = "linux")]
    drop(linux_display_guard);
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    {
        crate::platform::wayland::teardown::shutdown_globals();
        #[cfg(x11)]
        crate::platform::x11::drag_source::shutdown();
    }
    crate::app::service::shutdown();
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
    assert!(windows_default.prewarm && windows_default.opens_at_launch && windows_default.macos_warm_launch());
    assert!(!windows_acc.prewarm && !windows_acc.opens_at_launch && !windows_acc.macos_warm_launch());
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn launch_config_skips_prewarm_and_warm_launch_for_windowless_and_accessory_apps() {
    let spec = || crate::AppSpec::new("test", (200.0, 100.0), || (), |_, _| crate::el());

    // Normal windowed app: prewarm and macOS warm launch stay enabled.
    let normal = LaunchConfig::for_app(&App::new(spec()));
    assert!(normal.prewarm && normal.opens_at_launch && normal.macos_warm_launch());

    // Inactive windowed app still opens a window at launch: prewarm stays enabled.
    let inactive = LaunchConfig::for_app(&App::new(spec()).open_inactive());
    assert!(inactive.prewarm && inactive.opens_at_launch && inactive.macos_warm_launch());

    // Windowless app (regular or accessory): skips GPU prewarm and macOS warm launch.
    let windowless = LaunchConfig::for_app(&App::new(spec()).windowless());
    assert!(!windowless.prewarm && !windowless.opens_at_launch && !windowless.macos_warm_launch());

    let accessory_windowless = LaunchConfig::for_app(&App::new(spec()).accessory().windowless());
    assert!(!accessory_windowless.prewarm && !accessory_windowless.opens_at_launch && !accessory_windowless.macos_warm_launch());

    // Accessory app that opens a window at launch keeps GPU prewarm but skips foreground parallel launch.
    let accessory_windowed = LaunchConfig::for_app(&App::new(spec()).accessory());
    assert!(accessory_windowed.prewarm && accessory_windowed.opens_at_launch && !accessory_windowed.macos_warm_launch());

    // Windowless primary + windowless secondary stays windowless; adding a visible secondary opens at launch.
    let mut all_windowless = App::new(spec()).windowless();
    let _sub_hidden = all_windowless.window(WindowSpec::from_app("sub", App::new(spec()).windowless()));
    let all_windowless_cfg = LaunchConfig::for_app(&all_windowless);
    assert!(!all_windowless_cfg.prewarm && !all_windowless_cfg.opens_at_launch);

    let mut with_visible_sub = App::new(spec()).windowless();
    let _sub_visible = with_visible_sub.window(WindowSpec::from_app("sub", App::new(spec())));
    let with_visible_sub_cfg = LaunchConfig::for_app(&with_visible_sub);
    assert!(with_visible_sub_cfg.prewarm && with_visible_sub_cfg.opens_at_launch);

    // Non-prewarmed overlay stays windowless; prewarmed overlay opens at launch.
    let mut lazy_overlay = App::new(spec()).windowless();
    let _lazy_hud = lazy_overlay.overlay(crate::OverlaySpec::new("hud", (100.0, 40.0), |_: &(), _| crate::el()), ());
    let lazy_overlay_cfg = LaunchConfig::for_app(&lazy_overlay);
    assert!(!lazy_overlay_cfg.prewarm && !lazy_overlay_cfg.opens_at_launch);

    let mut warm_overlay = App::new(spec()).windowless();
    let _warm_hud = warm_overlay.overlay(
        crate::OverlaySpec::new("hud", (100.0, 40.0), |_: &(), _| crate::el())
            .options(crate::OverlayOptions { prewarm: true, ..crate::OverlayOptions::default() }),
        (),
    );
    let warm_overlay_cfg = LaunchConfig::for_app(&warm_overlay);
    assert!(warm_overlay_cfg.prewarm && warm_overlay_cfg.opens_at_launch);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn display_close_guard_marks_display_dead_before_holder_drops_on_return_and_unwind() {
    use std::sync::{Arc, Mutex};

    struct Holder {
        log: Arc<Mutex<Vec<String>>>,
    }
    impl Drop for Holder {
        fn drop(&mut self) {
            self.log.lock().unwrap().push("holder.drop".into());
        }
    }

    // Normal return: explicit drop marks dead once before holder drops.
    let log = Arc::new(Mutex::new(Vec::new()));
    {
        let holder = Holder { log: Arc::clone(&log) };
        let mark_log = Arc::clone(&log);
        let guard = DisplayCloseGuard::new(Some(0x1234), move |ptr| {
            mark_log.lock().unwrap().push(format!("mark_dead:{ptr:#x}"));
        });
        drop(guard);
        drop(holder);
    }
    assert_eq!(*log.lock().unwrap(), vec!["mark_dead:0x1234", "holder.drop"]);

    // Panic unwind: guard declared after holder drops first, marking display dead before holder drops.
    let unwind_log = Arc::new(Mutex::new(Vec::new()));
    let unwind_log_inner = Arc::clone(&unwind_log);
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        let _holder = Holder { log: Arc::clone(&unwind_log_inner) };
        let mark_log = Arc::clone(&unwind_log_inner);
        let _guard = DisplayCloseGuard::new(Some(0x5678), move |ptr| {
            mark_log.lock().unwrap().push(format!("mark_dead:{ptr:#x}"));
        });
        panic!("simulated run_app unwind");
    }));
    assert!(caught.is_err());
    assert_eq!(*unwind_log.lock().unwrap(), vec!["mark_dead:0x5678", "holder.drop"]);

    // Absent display pointer (e.g. X11 / non-Wayland): callback is not invoked.
    let none_log = Arc::new(Mutex::new(Vec::new()));
    let mark_none = Arc::clone(&none_log);
    let guard = DisplayCloseGuard::new(None, move |ptr| {
        mark_none.lock().unwrap().push(format!("mark_dead:{ptr:#x}"));
    });
    drop(guard);
    assert!(none_log.lock().unwrap().is_empty());
}
