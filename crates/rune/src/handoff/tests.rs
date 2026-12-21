#![forbid(unsafe_code)]

use std::ffi::OsStr;
use std::path::Path;

use super::*;

#[test]
fn builder_and_reexports_preserve_semantics() {
    let cache = Path::new("/tmp/rune-handoff-cache");
    let builder = Handoff::new()
        .cache_dir(cache)
        .legacy_env_prefix("OPENCODE_UPDATE")
        .stage_warm_banner("my-app 1.0.0 (stable)");
    assert_eq!(builder.cache_dir, Some(cache));
    assert_eq!(builder.legacy_env_prefix, Some("OPENCODE_UPDATE"));
    assert_eq!(builder.stage_warm_banner, Some("my-app 1.0.0 (stable)"));

    let builder_opt = Handoff::new().cache_dir_opt(None);
    assert_eq!(builder_opt.cache_dir, None);

    assert_eq!(RELAUNCH_DROPS, &["--window-script", "--inspect-socket"]);
    assert_eq!(
        strip_pca_compat_layers("DetectorsAppHealth WIN8RTM"),
        Some("WIN8RTM".to_owned())
    );
    assert!(!is_inside_install_dir(
        Path::new("/opt/AppData"),
        Path::new("/opt/App")
    ));
}

#[test]
fn stage_warm_trigger_predicates_match_platform_contracts() {
    assert!(stage_warm::should_stage_warm_macos(Some("--stage-warm")));
    assert!(!stage_warm::should_stage_warm_macos(Some("--version")));
    assert!(!stage_warm::should_stage_warm_macos(None));

    let one = Some(OsStr::new("1"));
    let zero = Some(OsStr::new("0"));
    assert!(stage_warm::should_stage_warm_linux(
        Some("--version"),
        Some("app 1.0"),
        one,
        None,
    ));
    assert!(stage_warm::should_stage_warm_linux(
        Some("--version"),
        Some("app 1.0"),
        None,
        one,
    ));
    assert!(!stage_warm::should_stage_warm_linux(
        Some("--version"),
        None,
        one,
        None,
    ));
    assert!(!stage_warm::should_stage_warm_linux(
        Some("--stage-warm"),
        Some("app 1.0"),
        one,
        None,
    ));
    assert!(!stage_warm::should_stage_warm_linux(
        Some("--version"),
        Some("app 1.0"),
        zero,
        None,
    ));
    assert!(stage_warm::should_warm_linux_gpu(true, None));
    assert!(stage_warm::should_warm_linux_gpu(
        true,
        Some(OsStr::new("auto"))
    ));
    assert!(!stage_warm::should_warm_linux_gpu(
        true,
        Some(OsStr::new("only"))
    ));
    assert!(!stage_warm::should_warm_linux_gpu(false, None));

    assert!(stage_warm::should_exit_after_appimage_install(one));
    assert!(stage_warm::should_exit_after_appimage_install(Some(
        OsStr::new("true")
    )));
    assert!(!stage_warm::should_exit_after_appimage_install(zero));
    assert!(!stage_warm::should_exit_after_appimage_install(Some(
        OsStr::new("false")
    )));
    assert!(!stage_warm::should_exit_after_appimage_install(None));

    // Verify granular phase exports remain available on all targets.
    let _: unsafe fn(Option<&str>) = enter_main;
    let _: fn() = enter_if_not_yet;
    let _: fn(Option<&str>) = enter_if_not_yet_with_legacy;
    let _: unsafe fn(Handoff<'static>) = Handoff::init_scrubbing;
    let _: fn() = shed_pca_compat_layers;
    let _: fn() = leave_install_folder;
    let _: fn(Option<&str>) = stage_warm_macos_if_asked;
    let _: fn(&str) = stage_warm_linux_on_version_if_asked;
    let _: fn() = exit_after_appimage_install_if_asked;
    let _: fn() -> Option<&'static Path> = ready_dir_cached;
    let _: fn() -> Result<(), String> = rune::warm_gpu_cache;
    let _: fn(&rune_gpu::Device, std::time::Duration) -> bool =
        rune_render_core::pipelines::cache::disk::flush_pipeline_cache_sync;
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn save_coordinator_wait_until_flushed_tracks_terminal_transitions() {
    use rune_render_core::pipelines::vulkan_cache::{
        FinishSpawnAction, FinishStep, SaveCoordinator, SyncOutcome,
    };
    use std::sync::{Arc, Barrier};
    use std::time::Duration;

    fn assert_wakes(coord: &Arc<SaveCoordinator>, label: &str, trigger: impl FnOnce()) {
        let barrier = Arc::new(Barrier::new(2));
        let waiter_coord = Arc::clone(coord);
        let waiter_barrier = Arc::clone(&barrier);
        let waiter = std::thread::spawn(move || {
            waiter_barrier.wait();
            waiter_coord.wait_until_flushed(Duration::from_secs(5))
        });
        barrier.wait();
        std::thread::sleep(Duration::from_millis(25));
        assert!(!waiter.is_finished(), "{label}: waiter returned before trigger");
        let triggered_at = rune_core::time::now();
        trigger();
        assert!(waiter.join().expect("waiter thread panicked"), "{label}");
        let wake_elapsed = triggered_at.elapsed();
        assert!(
            wake_elapsed < Duration::from_secs(2),
            "{label}: waiter did not wake promptly after trigger (took {wake_elapsed:?})"
        );
    }

    let coord = Arc::new(SaveCoordinator::new(None));
    assert!(coord.wait_until_flushed(Duration::ZERO));

    coord.mark_dirty();
    let gen_id = coord.try_begin_flush().expect("begin first flush");
    assert!(!coord.wait_until_flushed(Duration::ZERO));
    assert!(!coord.wait_until_flushed(Duration::from_millis(5)));

    coord.mark_dirty();
    let next_gen = coord.finish_step(gen_id, None).expect("continue for newer dirty gen");
    assert!(!coord.wait_until_flushed(Duration::ZERO));
    assert_wakes(&coord, "wakes on idle", || {
        assert!(coord.finish_step(next_gen, None).is_none());
    });

    coord.mark_dirty();
    let fail_gen = coord.try_begin_flush().expect("begin failing flush");
    assert_wakes(&coord, "wakes on failed step", || {
        assert_eq!(
            coord.finish_step_with_release(fail_gen, SyncOutcome::Failed),
            FinishStep::Done { release_ticket: None }
        );
    });

    assert!(coord.try_begin_flush().is_some());
    assert_wakes(&coord, "wakes on abort", || coord.abort_flush());

    assert!(coord.try_begin_flush().is_some());
    assert_wakes(&coord, "wakes on shutdown", || coord.mark_shutdown());
    assert!(coord.wait_until_flushed(Duration::ZERO));

    let spawning = Arc::new(SaveCoordinator::new(None));
    spawning.mark_dirty();
    assert!(spawning.try_begin_spawn().is_some());
    assert!(!spawning.wait_until_flushed(Duration::ZERO));
    assert_wakes(&spawning, "wakes on finish_spawn", || {
        assert_eq!(spawning.finish_spawn(None), FinishSpawnAction::Done);
    });
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
mod subprocess_stage_warm_tests {
    use super::*;
    use std::process::{Command, Stdio};
    use std::time::Duration;

    const CHILD_MODE: &str = "RUNE_STAGE_WARM_TEST_CHILD";

    fn spawn_self(test_name: &str, mode: &str, envs: &[(&str, &str)]) -> std::process::Output {
        let exe = std::env::current_exe().expect("current test exe");
        let mut cmd = Command::new(exe);
        cmd.arg("--exact")
            .arg(test_name)
            .arg("--nocapture")
            .env(CHILD_MODE, mode)
            .env_remove("RUNE_STAGE_WARM")
            .env_remove("OPENCODE_STAGE_WARM")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (k, v) in envs {
            cmd.env(k, v);
        }
        cmd.output().expect("run stage-warm child")
    }

    #[test]
    fn stage_warm_watchdog_terminates_stalled_process_with_zero() {
        if rune_core::env::var(CHILD_MODE).as_deref() == Some("watchdog") {
            assert!(stage_warm::spawn_exit_watchdog(Duration::from_millis(80)));
            std::thread::sleep(Duration::from_secs(5));
            std::process::exit(99);
        }

        let started = crate::time::now();
        let output = spawn_self(
            "handoff::tests::subprocess_stage_warm_tests::stage_warm_watchdog_terminates_stalled_process_with_zero",
            "watchdog",
            &[],
        );
        let elapsed = started.elapsed();
        assert_eq!(output.status.code(), Some(0), "watchdog must _exit(0)");
        assert!(
            elapsed < Duration::from_secs(2),
            "watchdog should exit promptly (took {elapsed:?})"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_stage_warm_prints_exact_banner_silences_fd1_and_exits_zero() {
        if rune_core::env::var(CHILD_MODE).as_deref() == Some("linux_warm") {
            stage_warm::run_linux_with_arg(Some("--version"), Some("rune-test-app 1.2.3 (dev)"));
            std::process::exit(99);
        }

        for env_key in ["RUNE_STAGE_WARM", "OPENCODE_STAGE_WARM"] {
            let output = spawn_self(
                "handoff::tests::subprocess_stage_warm_tests::linux_stage_warm_prints_exact_banner_silences_fd1_and_exits_zero",
                "linux_warm",
                &[
                    (env_key, "1"),
                    ("RUNE_SYSTEM_FONTS", "off"),
                    ("RUNE_CPU_FIRST", "only"),
                ],
            );
            assert_eq!(
                output.status.code(),
                Some(0),
                "{env_key}: stage-warm must exit 0"
            );
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                stdout.contains("rune-test-app 1.2.3 (dev)\n"),
                "{env_key}: missing banner in stdout={stdout:?}"
            );
            assert!(
                stdout.ends_with("rune-test-app 1.2.3 (dev)\n"),
                "{env_key}: nothing must be written to fd 1 after banner flush: {stdout:?}"
            );
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_exit_after_appimage_install_exits_zero() {
        if rune_core::env::var(CHILD_MODE).as_deref() == Some("appimage_exit") {
            exit_after_appimage_install_if_asked();
            std::process::exit(99);
        }
        for val in ["1", "true"] {
            let output = spawn_self(
                "handoff::tests::subprocess_stage_warm_tests::linux_exit_after_appimage_install_exits_zero",
                "appimage_exit",
                &[("APPIMAGE_EXIT_AFTER_INSTALL", val)],
            );
            assert_eq!(
                output.status.code(),
                Some(0),
                "APPIMAGE_EXIT_AFTER_INSTALL={val} must exit 0"
            );
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_stage_warm_prints_exact_banner_and_exits_zero() {
        if rune_core::env::var(CHILD_MODE).as_deref() == Some("macos_warm") {
            stage_warm::run_macos_with_arg(Some("--stage-warm"), Some("rune-test-app 1.2.3 (dev)"));
            std::process::exit(99);
        }

        let output = spawn_self(
            "handoff::tests::subprocess_stage_warm_tests::macos_stage_warm_prints_exact_banner_and_exits_zero",
            "macos_warm",
            &[],
        );
        assert_eq!(output.status.code(), Some(0));
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            stdout.contains("rune-test-app 1.2.3 (dev)\n"),
            "missing banner in stdout={stdout:?}"
        );
    }
}
