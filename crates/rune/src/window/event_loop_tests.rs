use super::exit::format_run_error;
use super::*;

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

    let windows_default = LaunchConfig::for_windows(crate::RunOptions::default(), crate::CpuFirst::Auto);
    assert!(!windows_default.accessory);
    assert!(!windows_default.open_inactive);

    let windows_acc = LaunchConfig::for_windows(crate::RunOptions { accessory: true }, crate::CpuFirst::Auto);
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
    assert!(accessory_windowed.prewarm && accessory_windowed.opens_at_launch && !accessory_windowed.macos_warm_launch() && !accessory_windowed.needs_launch_reason);

    // Deferred login-item windowless decision waits for applicationDidFinishLaunching: and skips
    // speculative prewarm until the launch reason is known.
    let deferred = LaunchConfig::for_app(&App::new(spec()).accessory().windowless_at_login());
    assert!(deferred.needs_launch_reason && !deferred.prewarm && !deferred.opens_at_launch && !deferred.macos_warm_launch());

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

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn owned_display_guard_outlives_windows_and_shutdown_globals_on_return_and_unwind() {
    use std::sync::{Arc, Mutex};

    struct TaggedDrop {
        tag: &'static str,
        log: Arc<Mutex<Vec<String>>>,
    }
    impl Drop for TaggedDrop {
        fn drop(&mut self) {
            self.log.lock().unwrap().push(self.tag.into());
        }
    }

    // Normal post-`run_app` return: dead_display_guard + shutdown_globals + windows drop
    // strictly before `owned_display_guard` disconnects `wl_display`.
    let log = Arc::new(Mutex::new(Vec::new()));
    {
        let owned_display_guard = TaggedDrop { tag: "owned_display.drop", log: Arc::clone(&log) };
        let windows = TaggedDrop { tag: "windows.drop", log: Arc::clone(&log) };
        let mark_log = Arc::clone(&log);
        let dead_display_guard = DisplayCloseGuard::new(Some(0x1111), move |ptr| {
            mark_log.lock().unwrap().push(format!("mark_dead:{ptr:#x}"));
        });
        drop(dead_display_guard);
        log.lock().unwrap().push("shutdown_globals".into());
        drop(windows);
        drop(owned_display_guard);
    }
    assert_eq!(
        *log.lock().unwrap(),
        vec!["mark_dead:0x1111", "shutdown_globals", "windows.drop", "owned_display.drop"],
    );

    // Panic unwind: declaration order (`owned_display_guard` -> `windows` -> `dead_display_guard`)
    // drops `dead_display_guard` (marking dead + shutting down globals) first, then `windows`,
    // and disconnects `owned_display_guard` last.
    let unwind_log = Arc::new(Mutex::new(Vec::new()));
    let unwind_inner = Arc::clone(&unwind_log);
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        let _owned_display_guard =
            TaggedDrop { tag: "owned_display.drop", log: Arc::clone(&unwind_inner) };
        let _windows = TaggedDrop { tag: "windows.drop", log: Arc::clone(&unwind_inner) };
        let mark_log = Arc::clone(&unwind_inner);
        let _dead_display_guard = DisplayCloseGuard::new(Some(0x2222), move |ptr| {
            mark_log.lock().unwrap().push(format!("mark_dead:{ptr:#x}"));
            if std::thread::panicking() {
                mark_log.lock().unwrap().push("shutdown_globals".into());
            }
        });
        panic!("simulated run_app unwind");
    }));
    assert!(caught.is_err());
    assert_eq!(
        *unwind_log.lock().unwrap(),
        vec!["mark_dead:0x2222", "shutdown_globals", "windows.drop", "owned_display.drop"],
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn launch_config_for_windows_honors_cpu_first_and_env_override() {
    use crate::CpuFirst;
    use crate::gpu::fallback::Policy;

    let default_cfg = LaunchConfig::for_windows(crate::RunOptions::default(), CpuFirst::Auto);
    assert_eq!(default_cfg.cpu_first, CpuFirst::Auto);
    assert!(!super::super::macos::should_skip_prewarm_lazy(
        default_cfg.cpu_first.resolve(None),
        Policy::Automatic,
        || true,
    ));

    let only_cfg = LaunchConfig::for_windows(crate::RunOptions::default(), CpuFirst::Only);
    assert_eq!(only_cfg.cpu_first, CpuFirst::Only);
    assert!(only_cfg.prewarm && !only_cfg.accessory);
    assert!(super::super::macos::should_skip_prewarm_lazy(
        only_cfg.cpu_first.resolve(None),
        Policy::Automatic,
        || panic!("CpuFirst::Only must skip prewarm without probing Metal"),
    ));

    let off_cfg = LaunchConfig::for_windows(crate::RunOptions::default(), CpuFirst::Off);
    assert_eq!(off_cfg.cpu_first, CpuFirst::Off);
    assert!(!super::super::macos::should_skip_prewarm_lazy(
        off_cfg.cpu_first.resolve(None),
        Policy::Automatic,
        || false,
    ));
    assert!(!super::super::macos::should_skip_prewarm_lazy(
        off_cfg.cpu_first.resolve(None),
        Policy::Automatic,
        || panic!("CpuFirst::Off must not probe Metal"),
    ));

    // `RUNE_CPU_FIRST` env overrides still win over the launch `CpuFirst` hint.
    assert!(!super::super::macos::should_skip_prewarm_lazy(
        only_cfg.cpu_first.resolve(Some("off")),
        Policy::Automatic,
        || false,
    ));
    assert!(super::super::macos::should_skip_prewarm_lazy(
        default_cfg.cpu_first.resolve(Some("only")),
        Policy::Automatic,
        || panic!("RUNE_CPU_FIRST=only must skip prewarm without probing Metal"),
    ));
    assert!(!super::super::macos::should_skip_prewarm_lazy(
        only_cfg.cpu_first.resolve(Some("auto")),
        Policy::Automatic,
        || true,
    ));
    assert!(super::super::macos::should_skip_prewarm_lazy(
        only_cfg.cpu_first.resolve(Some("auto")),
        Policy::Automatic,
        || false,
    ));
    let gpu_cfg = LaunchConfig::for_windows(crate::RunOptions::default(), CpuFirst::Gpu);
    assert_eq!(gpu_cfg.cpu_first, CpuFirst::Gpu);
    assert!(!super::super::macos::should_skip_prewarm_lazy(
        gpu_cfg.cpu_first.resolve(None),
        Policy::Automatic,
        || true,
    ));
    assert!(super::super::macos::should_skip_prewarm_lazy(
        only_cfg.cpu_first.resolve(Some("gpu")),
        Policy::Automatic,
        || false,
    ));

    #[cfg(target_os = "macos")]
    if crate::env::var("RUNE_CPU_FIRST").is_none() {
        assert!(super::super::macos::skip_prewarm(only_cfg.cpu_first));
        assert!(!super::super::macos::skip_prewarm(off_cfg.cpu_first));
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn launch_config_forwards_custom_app_fonts_and_defaults_to_empty() {
    static CUSTOM_BYTES: &[u8] = b"custom-font-bytes";
    static CUSTOM_FONTS: [&[u8]; 1] = [CUSTOM_BYTES];

    let default_app = App::new(crate::AppSpec::new("default", (200.0, 100.0), || (), |_, _| crate::el()));
    let default_cfg = LaunchConfig::for_app(&default_app);
    assert!(default_cfg.fonts.is_empty());

    let mut custom_spec = crate::AppSpec::new("custom", (200.0, 100.0), || (), |_, _| crate::el());
    custom_spec.fonts = &CUSTOM_FONTS;
    let custom_cfg = LaunchConfig::for_app(&App::new(custom_spec));
    assert_eq!(custom_cfg.fonts.len(), 1);
    assert!(std::ptr::eq(custom_cfg.fonts.as_ptr(), CUSTOM_FONTS.as_ptr()));
    assert!(std::ptr::eq(custom_cfg.fonts[0].as_ptr(), CUSTOM_BYTES.as_ptr()));

    let windows_cfg = LaunchConfig::for_windows(crate::RunOptions::default(), crate::CpuFirst::Auto);
    assert!(windows_cfg.fonts.is_empty());
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn launch_config_defers_linux_gpu_prewarm_until_after_event_loop_build() {
    let spec = || crate::AppSpec::new("test", (200.0, 100.0), || (), |_, _| crate::el());

    let normal = LaunchConfig::for_app(&App::new(spec()));
    assert_eq!(normal.prewarm_timing_for(false), PrewarmTiming::BeforeEventLoopBuild);
    assert_eq!(normal.prewarm_timing_for(true), PrewarmTiming::AfterEventLoopBuild);
    #[cfg(target_os = "linux")]
    assert_eq!(normal.prewarm_timing(), PrewarmTiming::AfterEventLoopBuild);
    #[cfg(not(target_os = "linux"))]
    assert_eq!(normal.prewarm_timing(), PrewarmTiming::BeforeEventLoopBuild);

    let windows = LaunchConfig::for_windows(crate::RunOptions::default(), crate::CpuFirst::Auto);
    assert_eq!(windows.prewarm_timing_for(false), PrewarmTiming::BeforeEventLoopBuild);
    assert_eq!(windows.prewarm_timing_for(true), PrewarmTiming::AfterEventLoopBuild);

    let windowless = LaunchConfig::for_app(&App::new(spec()).windowless());
    assert_eq!(windowless.prewarm_timing_for(false), PrewarmTiming::None);
    assert_eq!(windowless.prewarm_timing_for(true), PrewarmTiming::None);
    assert_eq!(windowless.prewarm_timing(), PrewarmTiming::None);

    let accessory_windows = LaunchConfig::for_windows(crate::RunOptions { accessory: true }, crate::CpuFirst::Auto);
    assert_eq!(accessory_windows.prewarm_timing_for(false), PrewarmTiming::None);
    assert_eq!(accessory_windows.prewarm_timing_for(true), PrewarmTiming::None);

    // Verify `run_configured` runs non-Linux prewarm before `builder.build()` and defers Linux
    // prewarm until after `builder.build()` and `set_linux_display_handle(Some(...))`.
    let src = include_str!("../../../rune-host/src/window/event_loop.rs").replace("\r\n", "\n");
    let fn_start = src.find("fn run_configured(").expect("run_configured in event_loop.rs");
    let body = &src[fn_start..];
    let pre_build = body
        .find("if config.prewarm_timing() == PrewarmTiming::BeforeEventLoopBuild")
        .expect("pre-build prewarm branch");
    let build = body.find("let event_loop = builder.build()").expect("builder.build() call");
    let display_handle = body
        .find("set_linux_display_handle(Some(event_loop.owned_display_handle()))")
        .expect("Linux display-handle registration");
    let post_build = body
        .find("if config.prewarm_timing() == PrewarmTiming::AfterEventLoopBuild")
        .expect("post-build Linux prewarm branch");
    let run_app = body.find("let result = event_loop.run_app(&mut windows);").expect("event_loop.run_app call");
    assert!(pre_build < build, "non-Linux prewarm must start before builder.build()");
    assert!(build < display_handle, "builder.build() must precede set_linux_display_handle");
    assert!(display_handle < post_build, "Linux prewarm must start after set_linux_display_handle");
    assert!(post_build < run_app, "Linux prewarm must start before event_loop.run_app");
}
