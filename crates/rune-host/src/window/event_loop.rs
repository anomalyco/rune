//! Building and running the event loop every native window shares.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use std::rc::Rc;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use winit::event_loop::{ControlFlow, EventLoop};

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use crate::app::App;
use crate::app::Args;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use crate::windows::WindowSpec;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use super::{WakeEvent, Windows};
use super::Factory;

#[cfg(any(test, feature = "test-hooks", not(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))))]
#[doc(hidden)] pub mod exit;

#[cfg(any(test, feature = "test-hooks", not(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))))]
#[doc(hidden)] pub use exit::finish_run;
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub use exit::{ExitAction, exit_action};

/// When `run_configured` starts background GPU prewarm relative to `EventLoop::build()`.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum PrewarmTiming {
    /// Skip startup GPU prewarm (windowless launch or caller-supplied GPU).
    Skip,
    /// Start before `EventLoop::build()` to overlap GPU setup with platform loop startup
    /// (macOS and Windows).
    BeforeEventLoop,
    /// Start after `EventLoop::build()` so background Vulkan loader and ICD `dlopen` calls do not
    /// contend with windowing-library `dlopen`s on glibc's `dl_load_lock` (Linux).
    AfterEventLoop,
}

/// Process-level settings extracted from `App` or `RunOptions` before building the event loop.
#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub struct LaunchConfig {
    #[doc(hidden)] pub accessory: bool,
    #[doc(hidden)] pub open_inactive: bool,
    #[doc(hidden)] pub single_instance_dbus: bool,
    #[doc(hidden)] pub prewarm: bool,
    #[doc(hidden)] pub opens_at_launch: bool,
    #[doc(hidden)] pub needs_launch_reason: bool,
    #[doc(hidden)] pub cpu_first: crate::CpuFirst,
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fonts: &'static [&'static [u8]],
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub service_messages: Vec<String>,
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub stall_watchdog: Option<std::time::Duration>,
}

#[cfg(not(any(target_os = "ios", target_os = "android")))]
impl LaunchConfig {
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn for_app<S: 'static>(app: &App<S>) -> Self {
        let opens_at_launch = app.opens_at_launch();
        Self {
            accessory: app.accessory,
            open_inactive: app.open_inactive,
            single_instance_dbus: app.single_instance_dbus,
            prewarm: app.gpu.is_none() && opens_at_launch,
            opens_at_launch,
            needs_launch_reason: app.needs_launch_reason(),
            cpu_first: app.cpu_first,
            fonts: app.spec.fonts,
            service_messages: app.collect_service_messages(),
            stall_watchdog: app.stall_watchdog,
        }
    }

    #[cfg(any(test, feature = "test-hooks", not(target_os = "android")))]
    #[doc(hidden)] pub fn for_windows(options: crate::RunOptions, cpu_first: crate::CpuFirst) -> Self {
        let opens_at_launch = !options.accessory;
        Self {
            accessory: options.accessory,
            open_inactive: false,
            single_instance_dbus: true,
            prewarm: opens_at_launch,
            opens_at_launch,
            needs_launch_reason: false,
            cpu_first,
            #[cfg(not(target_arch = "wasm32"))]
            fonts: &[],
            #[cfg(not(target_arch = "wasm32"))]
            service_messages: Vec::new(),
            #[cfg(not(target_arch = "wasm32"))]
            stall_watchdog: None,
        }
    }

    #[cfg(any(target_os = "macos", test, feature = "test-hooks"))]
    #[cfg_attr(all(any(test, feature = "test-hooks"), target_arch = "wasm32"), allow(dead_code))]
    #[doc(hidden)] pub const fn macos_warm_launch(&self) -> bool {
        self.opens_at_launch && !self.accessory
    }

    /// Target-parameterized form of [`Self::prewarm_timing`] for cross-platform tests.
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub const fn prewarm_timing_for(&self, is_linux: bool) -> PrewarmTiming {
        if !self.prewarm {
            PrewarmTiming::Skip
        } else if is_linux {
            PrewarmTiming::AfterEventLoop
        } else {
            PrewarmTiming::BeforeEventLoop
        }
    }

    /// When `run_configured` should start background GPU prewarm on the current target.
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub const fn prewarm_timing(&self) -> PrewarmTiming {
        self.prewarm_timing_for(cfg!(target_os = "linux"))
    }
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub fn run<S: 'static>(mut app: App<S>, args: Args) -> Result<(), String> {
    let config = LaunchConfig::for_app(&app);
    let start_prewarm_init = app.prewarm_init_starter();
    let on_stall = app.on_stall.take();
    let key = app.primary_window_key().to_owned();
    run_configured(
        Box::new(move |_| vec![WindowSpec::from_app(key, app).into()]),
        args,
        config,
        start_prewarm_init,
        on_stall,
    )
}

#[doc(hidden)] pub fn run_windows(factory: Factory, args: Args, options: crate::RunOptions, cpu_first: crate::CpuFirst) -> Result<(), String> {
    #[cfg(target_os = "android")]
    {
        let inspect = args.inspect_socket.map(|p| p.to_string_lossy().into_owned());
        let _ = (options, cpu_first);
        crate::platform::target_hooks::android_run_windows(factory, inspect, None)
    }
    #[cfg(target_os = "ios")]
    {
        let _ = (factory, args, options, cpu_first);
        Err("native window factories are unsupported on iOS; use App::run or rune::platform::ios".into())
    }
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    run_configured(
        factory,
        args,
        LaunchConfig::for_windows(options, cpu_first),
        None,
        #[cfg(not(target_arch = "wasm32"))]
        None,
    )
}

/// Without a display (no `WAYLAND_DISPLAY` or `DISPLAY`, a refused X11 connection) the event
/// loop can't be built.
#[cfg(any(test, feature = "test-hooks", not(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))))]
#[cold]
#[inline(never)]
#[doc(hidden)] pub fn event_loop_error(error: winit::error::EventLoopError) -> String {
    format!("event loop: {error}")
}

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
fn mark_wayland_display_dead(ptr: usize) {
    crate::platform::wayland::teardown::mark_display_dead(ptr);
    if std::thread::panicking() {
        crate::platform::wayland::teardown::shutdown_globals();
    }
}

/// Runs `on_drop` once with `display_ptr` on scope exit (normal return or panic unwind).
/// Declared after `Windows` in `run_configured` so foreign-display holders are marked dead
/// before `Windows` drops if `EventLoop::run_app` unwinds after disconnecting `wl_display`.
#[cfg(any(
    all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")),
    all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))
))]
#[doc(hidden)] pub struct DisplayCloseGuard<F: FnOnce(usize)> {
    #[doc(hidden)] pub display_ptr: Option<usize>,
    #[doc(hidden)] pub on_drop: Option<F>,
}

#[cfg(any(
    all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")),
    all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))
))]
impl<F: FnOnce(usize)> DisplayCloseGuard<F> {
    #[doc(hidden)] pub fn new(display_ptr: Option<usize>, on_drop: F) -> Self {
        Self { display_ptr, on_drop: Some(on_drop) }
    }
}

#[cfg(any(
    all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")),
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
fn run_configured(_: Factory, _: Args, _: LaunchConfig, _: Option<Box<dyn FnOnce()>>) -> Result<(), String> {
    Err("native window factories are unsupported on web; use App::run for one canvas".into())
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[allow(unsafe_code)]
fn run_configured(
    factory: Factory,
    args: Args,
    config: LaunchConfig,
    start_prewarm_init: Option<Box<dyn FnOnce()>>,
    on_stall: Option<crate::watchdog::OnStall>,
) -> Result<(), String> {
    let _ = (config.accessory, config.open_inactive, config.single_instance_dbus);
    if args.inspect_socket.is_some() {
        super::tooling_hooks::check_inspect_launch_support()?;
    }
    #[cfg(not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks")))]
    if args.window_script.is_some() || args.trace.is_some() {
        return Err(crate::app::WITHOUT_TOOLING.to_owned());
    }
    // Enter lazy update-handoff (`'M'` + Linux `'G'` gate) before waiting on `RUNE_RELAUNCH_AFTER`.
    rune_core::handoff::enter_if_not_yet();
    // A relaunch goes on once the app it restarts has exited.
    crate::render::reopen_prewarm();
    crate::relaunch::wait_for_previous();
    super::shell_hooks::handoff_drain_prev_pid_asn();
    super::displays::reset();
    super::display_queue::reset_closed();
    super::tooling_hooks::launch_run_starts();
    crate::platform::ready_signal::run_starts();
    // Start GPU (non-Linux) and font prewarm before macOS `NSUserDefaults` / `launch::begin` and
    // `EventLoop::build()` (`NSApplication::sharedApplication`). Neither touches AppKit or
    // SkyLight off the main thread, preserving macOS Dock handoff while maximizing overlap with
    // AppKit startup. On macOS, `prewarm_gpu_for` skips `CpuFirst::Only` synchronously and defers
    // the Metal device probe to the worker thread (returning immediately if already started).
    // Linux defers GPU prewarm until after `EventLoop::build()` below to avoid `dl_load_lock`
    // contention between the Vulkan loader/ICD and windowing libraries.
    let prewarm_timing = config.prewarm_timing();
    if prewarm_timing == PrewarmTiming::BeforeEventLoop {
        crate::render::prewarm_gpu_for(config.cpu_first);
    }
    if config.opens_at_launch {
        let fonts = config.fonts;
        static FONT_PREWARM: std::sync::Once = std::sync::Once::new();
        FONT_PREWARM.call_once(|| {
            std::thread::Builder::new()
                .name("rune-font-prewarm".into())
                .spawn(move || {
                    #[cfg(target_os = "macos")]
                    crate::platform::macos::launch::interactive();
                    rune_text::fonts::face_weights::warm_fonts(fonts);
                })
                .ok();
        });
    }
    // `App::open_inactive` and `RUNE_OPEN_INACTIVE` leave activation alone at launch while
    // keeping a regular app's Dock icon and default menu bar.
    #[cfg(target_os = "macos")]
    let activation = crate::platform::macos::launch_policy::LaunchActivation::resolve(
        config.accessory,
        config.open_inactive,
        std::env::var_os("RUNE_OPEN_INACTIVE").is_some(),
    )
    .with_inspect_background(
        args.inspect_background && super::tooling_hooks::dev_tooling_enabled(),
    )
    .with_handover_incoming(rune_core::handover::is_incoming());
    #[cfg(target_os = "macos")]
    {
        crate::platform::macos::handover::register();
        crate::platform::macos::handover::note_launch_regular(!config.accessory);
    }
    #[cfg(target_os = "windows")]
    crate::platform::win32::handover::register();
    // AppKit's saved window state would hold the first window off the screen until the app has
    // launched.
    #[cfg(target_os = "macos")]
    crate::platform::macos::launch::ignore_saved_windows();
    // Deliver events at once and keep main-thread display links from being capped to a slower main
    // display's refresh rate (for example a 120 Hz screen beside a 60 Hz main display).
    #[cfg(target_os = "macos")]
    crate::platform::macos::launch::take_events_at_once();
    // Beside AppKit's start: whether there is a window server session to launch in (read below,
    // before the loop runs), and what AppKit would otherwise wait for on this thread.
    #[cfg(target_os = "macos")]
    let beside = crate::platform::macos::launch::begin(
        activation.takes_activation(),
        config.macos_warm_launch(),
    )
    .inspect_err(|_| { let _ = crate::render::shutdown_prewarm(); })?;
    // Overlap user `App::init_send` prewarm on `"rune-app-init"` (P-cores on macOS) with
    // `EventLoop::build()` (`NSApplication::sharedApplication`), strictly after graphic-session
    // validation so headless / no-session exits never invoke user init closures.
    if let Some(start) = start_prewarm_init {
        start();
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
    if !config.needs_launch_reason
        && crate::platform::macos::launch_policy::should_init_before_finish_launching(
        config.accessory,
        std::env::var_os("RUNE_WINDOW_AFTER_LAUNCH").is_some(),
        std::env::var_os("RUNE_WINDOW_BEFORE_LAUNCH").is_some(),
    ) {
        use winit::platform::macos::EventLoopBuilderExtMacOS;
        builder.with_init_before_finish_launching(true);
    }
    // Default macOS builds (`macos-standard-menus`) preserve automatic Edit and Window menus
    // on regular apps without requiring `App::standard_menus`. Lean `default-features = false`
    // menu-free apps leave `NATIVE_MENU_HOOK` unregistered so `native_menu::macos` dead-strips
    // while winit keeps its built-in default Application menu (`⌘Q`, `⌘H`, About, Services).
    #[cfg(all(target_os = "macos", feature = "macos-standard-menus"))]
    if !config.accessory && !activation.prohibited_policy {
        crate::overlay::runtime_hooks::shell_presenters::native_menu_register_standard();
    }
    // A regular app's menu bar is made once its first window's first frame is on its way, in
    // the same turn of the launch (`native_menu::hooks::bar_ready`): winit's default menu, which
    // it installs before the first window, with it. `RUNE_MENU_BEFORE_WINDOW` keeps the old order.
    // When `NATIVE_MENU_HOOK` is unregistered, `bar_waits()` returns `false` so winit keeps its
    // built-in default menu without linking `native_menu::macos`.
    #[cfg(target_os = "macos")]
    if !config.accessory
        && !activation.prohibited_policy
        && std::env::var_os("RUNE_MENU_BEFORE_WINDOW").is_none()
        && crate::overlay::runtime_hooks::shell_presenters::native_menu_bar_waits()
    {
        use winit::platform::macos::EventLoopBuilderExtMacOS;
        builder.with_default_menu(false);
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
        let thread = unsafe { rune_win32::Win32::System::Threading::GetCurrentThreadId() };
        std::thread::Builder::new().name("rune-keyboard-layout".into()).spawn(move || winit::platform::windows::warm_keyboard_layout(thread)).ok();
    }
    event_loop.set_control_flow(ControlFlow::Wait);
    #[cfg(target_os = "macos")]
    crate::platform::app_icon::launched();
    let proxy = event_loop.create_proxy();
    #[cfg(any(target_os = "windows", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
    let _app_icon_guard = {
        let icon_proxy = proxy.clone();
        crate::platform::app_icon::install_waker(std::sync::Arc::new(move || {
            icon_proxy.send_event(WakeEvent::AppIconChanged).ok();
        }))
    };
    let turn = proxy.clone();
    crate::overlay::runtime_hooks::shell_presenters::popup_menu_start(std::sync::Arc::new(move || {
        // Coalesce pending turns while a modal loop's timer fires so at most one `WakeEvent::Turn`
        // waits in the queue at a time.
        if !TURN_QUEUED.swap(true, std::sync::atomic::Ordering::AcqRel)
            && turn.send_event(WakeEvent::Turn).is_err()
        {
            TURN_QUEUED.store(false, std::sync::atomic::Ordering::Release);
        }
    }));
    #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
    let inspect = if let Some(path) = args.inspect_socket.as_deref() {
        let wake_proxy = proxy.clone();
        let wake: crate::runtime::Waker = std::sync::Arc::new(move || {
            wake_proxy.send_event(WakeEvent::InspectSocket).ok();
        });
        Some(super::tooling_hooks::start_inspect_bridge(
            path,
            wake,
            args.window.clone(),
            args.inspect_background,
        )?)
    } else {
        None
    };
    // Declared BEFORE `windows` so winit's `OwnedDisplayHandle` keeps `wl_display` alive across
    // both `teardown::shutdown_globals()` and `windows` drop on normal return and panic unwind.
    #[cfg(target_os = "linux")]
    let linux_display_guard = {
        struct Guard;
        impl Drop for Guard {
            fn drop(&mut self) { crate::render::set_linux_display_handle(None); }
        }
        crate::render::set_linux_display_handle(Some(event_loop.owned_display_handle()));
        Guard
    };
    // On Linux, start GPU prewarm after `EventLoop::build()` and display-handle registration so
    // background `libvulkan` / Vulkan ICD `dlopen` calls do not contend with windowing-library
    // `dlopen`s on glibc's `dl_load_lock`, and so prewarm neither races
    // `set_linux_display_handle` nor starts when building the event loop fails.
    if prewarm_timing == PrewarmTiming::AfterEventLoop {
        crate::render::prewarm_gpu_for(config.cpu_first);
    }
    #[cfg(all(unix, not(target_os = "linux"), not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    let wayland_owned_display = event_loop.owned_display_handle();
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
        active_space_watch: super::displays::ActiveSpaceWatch::default(),
        power_watch: super::shell_hooks::PowerWatch::default(),
        clipboard_watch: Default::default(),
        memory_pressure: crate::platform::memory_pressure::MemoryPressureWatch::default(),
        network_watch: crate::platform::network::NetworkWatch::default(),
        input_source_watch: crate::platform::input_source::InputSourceWatch::default(),
        clock_watch: crate::clock::ClockWatch::default(),
        session_lock: super::session_lock::SessionLockController::default(),
        focus_order: super::app_drag::FocusOrder::default(),
        free_overlay_slots: Vec::new(),
        quit_cleanup: crate::quit::cleanup::CleanupDriver::for_process(),
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        deferred_flash_quit: Default::default(),
        #[cfg(all(debug_assertions, not(target_os = "android")))]
        dev_state: None,
        #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
        inspect,
    };
    super::shell_hooks::incoming_prepare();
    #[cfg(target_os = "macos")]
    let _launch_reason_guard = crate::app::launch_reason::install_macos_guard();
    #[cfg(target_os = "macos")]
    let _remote_notifications_guard = {
        crate::app::remote_notification::prepare();
        crate::platform::macos::remote_notification::install_guard()
    };
    crate::app::service::prepare(&config.service_messages);
    super::shell_hooks::instance_start_dbus(config.single_instance_dbus);
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    let wayland_display_ptr = winit::raw_window_handle::HasDisplayHandle::display_handle(&event_loop)
        .ok()
        .and_then(|display| match display.as_raw() {
            winit::raw_window_handle::RawDisplayHandle::Wayland(wl) => Some(wl.display.as_ptr().addr()),
            _ => None,
        });
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    if let Some(ptr) = wayland_display_ptr {
        let _ = crate::platform::wayland::teardown::mark_display_live(ptr);
        crate::platform::wayland::popup::wire::register_display_thread(ptr);
    }
    // Declared after `windows` so on panic unwind out of `run_app` foreign-display handles are
    // marked dead and global TLS helpers shut down *before* `windows` drops and before
    // `linux_display_guard` / `wayland_owned_display` closes `wl_display`.
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    let dead_display_guard = DisplayCloseGuard::new(wayland_display_ptr, mark_wayland_display_dead);
    #[cfg(target_os = "linux")]
    let desktop_pointer_wayland =
        winit::platform::wayland::EventLoopExtWayland::is_wayland(&event_loop);
    #[cfg(not(target_os = "linux"))]
    let desktop_pointer_wayland = false;
    let desktop_pointer_proxy = windows.proxy.clone();
    let _desktop_pointer_guard = super::shell_hooks::desktop_pointer_enter_running(
        desktop_pointer_wayland,
        std::sync::Arc::new(move || {
            desktop_pointer_proxy.send_event(WakeEvent::DesktopPointer).is_ok()
        }),
    );
    let _io_source_guard = crate::app::io_source::enter_running(event_loop.io_source_registry());
    crate::marks::mark("loop.run");
    let stall_watchdog = config
        .stall_watchdog
        .and_then(|threshold| crate::watchdog::StallWatchdog::start_with_hook(threshold, on_stall));
    let result = event_loop.run_app(&mut windows);
    drop(stall_watchdog);
    crate::marks::mark("loop.exited");
    drop(_io_source_guard);
    drop(_desktop_pointer_guard);
    #[cfg(any(target_os = "windows", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
    drop(_app_icon_guard);
    #[cfg(target_os = "macos")]
    drop(_remote_notifications_guard);
    #[cfg(target_os = "macos")]
    drop(_launch_reason_guard);
    // Mark every surviving Wayland helper dead, detach any surviving `SessionLockWire`, and shut
    // down global TLS helpers *before* `linux_display_guard` / `wayland_owned_display` drops the
    // last `OwnedDisplayHandle` and closes `wl_display`.
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    {
        drop(dead_display_guard);
        windows.session_lock.forget_wayland();
        crate::platform::wayland::teardown::shutdown_globals();
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
        crate::overlay::runtime_hooks::shell_presenters::drag_out_shutdown_x11();
    }
    // The windows' interaction timing queued its last rollups as they closed.
    super::tooling_hooks::flush_interaction();
    let warm_shutdown = crate::render::shutdown_prewarm();
    crate::app::service::shutdown();
    crate::overlay::runtime_hooks::shell_presenters::clipboard_shutdown(); // Also cover an event-loop error before `exiting`.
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
            // An orderly exit: the windows and their renderers go here while `wl_display` is still
            // kept open by `linux_display_guard` / `wayland_owned_display`. `RUNE_LOOP_CHECK=2`
            // found a differing picture: the process ends with 3, as a fast exit does (`quit::end_process`).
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
            #[cfg(target_os = "linux")]
            drop(linux_display_guard);
            #[cfg(all(unix, not(target_os = "linux"), not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
            drop(wayland_owned_display);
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

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
static TURN_QUEUED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
impl Windows {
    /// The idle turn winit runs between its message loops, run while a native menu's modal
    /// loop holds winit's (`WakeEvent::Turn`): hosts whose timers are due resume, then
    /// `about_to_wait` draws overlays, answers assistive clients and sets the next wake.
    #[doc(hidden)] pub fn turn(&mut self, event_loop: &winit::event_loop::ActiveEventLoop) {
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
