use std::time::Duration;

use super::launch;

#[test]
fn macos_process_age_excludes_inherited_pre_execve_time() {
    // Repro from #6752: `/bin/sh -c 'sleep 2; exec ./target/debug/my-app'` forked at T0,
    // slept 2 s, execve'd the binary, `__DATA,__mod_init_func` ran 8 ms after execve,
    // and `App::run` started 1.5 ms later.
    let proc_start_rt = 1_797_000_000_000_000_000u64;
    let img_rt = proc_start_rt + 2_008_000_000;
    let img_mono = 502_008_000_000u64;
    let now_mono = img_mono + 1_500_000;
    let age = launch::macos_process_age(
        Some(proc_start_rt),
        None,
        Some(now_mono),
        Some(img_rt),
        Some(img_mono),
    )
    .expect("age from image entry");
    assert_eq!(age, Duration::from_micros(1_500));
    #[cfg(not(target_arch = "wasm32"))]
    {
        let setup_ms = age.as_secs_f64() * 1000.0;
        assert_eq!(launch::report(setup_ms, 0.0, 1.0, setup_ms + 247.0), None);
    }

    // Real slow setup inside `main` after `exec` is still reported accurately.
    let slow_age = launch::macos_process_age(
        Some(proc_start_rt),
        None,
        Some(img_mono + 250_000_000),
        Some(img_rt),
        Some(img_mono),
    )
    .expect("age includes slow main setup");
    assert_eq!(slow_age, Duration::from_millis(250));
    #[cfg(not(target_arch = "wasm32"))]
    assert!(
        launch::report(250.0, 0.0, 1.0, 400.0)
            .expect("slow main warns")
            .contains("setup in `main` before `run`")
    );

    // Faster wrapper (120 ms before execve) also switches to image entry time.
    let wrapper_img_rt = proc_start_rt + 120_000_000;
    let wrapper_age = launch::macos_process_age(
        Some(proc_start_rt),
        None,
        Some(img_mono + 3_000_000),
        Some(wrapper_img_rt),
        Some(img_mono),
    )
    .expect("age from wrapper execve");
    assert_eq!(wrapper_age, Duration::from_millis(3));
}

#[test]
fn macos_process_age_preserves_loader_time_on_direct_launch_and_ignores_wall_clock_steps() {
    let proc_start_rt = 1_797_000_000_000_000_000u64;
    let img_rt = proc_start_rt + 8_000_000; // 8 ms kernel + dyld loader time
    let img_mono = 500_000_000_000u64;
    let now_mono = img_mono + 2_000_000; // 2 ms in `main` before `App::run`

    let direct = launch::macos_process_age(
        Some(proc_start_rt),
        None,
        Some(now_mono),
        Some(img_rt),
        Some(img_mono),
    )
    .expect("direct launch keeps pre-init loader time");
    assert_eq!(direct, Duration::from_millis(10));

    // Cold direct launch still below MAX_DIRECT_PRE_INIT_NS keeps loader time.
    let cold = launch::macos_process_age(
        Some(proc_start_rt),
        None,
        Some(now_mono),
        Some(proc_start_rt + 40_000_000),
        Some(img_mono),
    )
    .expect("cold direct launch below threshold");
    assert_eq!(cold, Duration::from_millis(42));

    // Wall-clock NTP steps (forward or backward) after image entry do not perturb monotonic age.
    let fwd_step = launch::macos_process_age(
        Some(proc_start_rt),
        Some(img_rt + 10_002_000_000),
        Some(now_mono),
        Some(img_rt),
        Some(img_mono),
    );
    assert_eq!(fwd_step, Some(Duration::from_millis(10)));

    let back_step = launch::macos_process_age(
        Some(proc_start_rt),
        Some(proc_start_rt - 10_000_000_000),
        Some(now_mono),
        Some(img_rt),
        Some(img_mono),
    );
    assert_eq!(back_step, Some(Duration::from_millis(10)));

    // Wall-clock step backward between fork() and __mod_init_func falls back cleanly to monotonic age.
    let pre_init_back = launch::macos_process_age(
        Some(proc_start_rt),
        None,
        Some(now_mono),
        Some(proc_start_rt - 10_000_000_000),
        Some(img_mono),
    );
    assert_eq!(pre_init_back, Some(Duration::from_millis(2)));

    // Without __mod_init_func timestamps, falls back to realtime elapsed since pbi_start.
    let fallback = launch::macos_process_age(
        Some(proc_start_rt),
        Some(proc_start_rt + 12_000_000),
        Some(now_mono),
        None,
        None,
    );
    assert_eq!(fallback, Some(Duration::from_millis(12)));
}

#[test]
fn macos_process_age_handles_missing_proc_boundary_and_edge_inputs() {
    assert_eq!(launch::MAX_DIRECT_PRE_INIT_NS, (launch::MAX_DIRECT_PRE_INIT_SECS * 1e9) as u64);

    // proc_bsdinfo (tvsec, tvusec) conversion validates microsecond bounds and overflow.
    assert_eq!(launch::macos_proc_start_ns(1_797_000_000, 123_456), Some(1_797_000_000_123_456_000));
    assert_eq!(launch::macos_proc_start_ns(0, 999_999), Some(999_999_000));
    assert_eq!(launch::macos_proc_start_ns(10, 1_000_000), None);
    assert_eq!(launch::macos_proc_start_ns(u64::MAX, 0), None);

    // Missing proc_bsdinfo falls back to monotonic image age, then realtime image age, then None.
    assert_eq!(
        launch::macos_process_age(None, None, Some(5_000_000), Some(100), Some(2_000_000)),
        Some(Duration::from_millis(3))
    );
    assert_eq!(
        launch::macos_process_age(None, Some(9_000_000), None, Some(4_000_000), None),
        Some(Duration::from_millis(5))
    );
    assert_eq!(launch::macos_process_age(None, Some(9_000_000), Some(5_000_000), None, None), None);

    // Non-monotonic synthetic clock saturates cleanly at zero.
    assert_eq!(
        launch::macos_process_age(None, None, Some(1_000_000), Some(100), Some(2_000_000)),
        Some(Duration::ZERO)
    );

    // Exact boundary around MAX_DIRECT_PRE_INIT_NS (50 ms).
    let proc_start = 1_797_000_000_000_000_000u64;
    let img_mono = 500_000_000_000u64;
    let below = launch::macos_process_age(
        Some(proc_start),
        None,
        Some(img_mono + 2_000_000),
        Some(proc_start + launch::MAX_DIRECT_PRE_INIT_NS - 1_000_000),
        Some(img_mono),
    )
    .expect("below threshold includes pre-init");
    assert_eq!(below, Duration::from_millis(51));

    let at_threshold = launch::macos_process_age(
        Some(proc_start),
        None,
        Some(img_mono + 2_000_000),
        Some(proc_start + launch::MAX_DIRECT_PRE_INIT_NS),
        Some(img_mono),
    )
    .expect("at threshold switches to image start");
    assert_eq!(at_threshold, Duration::from_millis(2));

    // When monotonic clock is unavailable after execve, falls back to realtime image age.
    let rt_fallback_after_exec = launch::macos_process_age(
        Some(proc_start),
        Some(proc_start + 2_005_000_000),
        None,
        Some(proc_start + 2_000_000_000),
        None,
    );
    assert_eq!(rt_fallback_after_exec, Some(Duration::from_millis(5)));

    // When realtime capture fails in `__mod_init_func`, prefer monotonic image age over inherited
    // `pbi_start` so pre-`exec` launcher time is never re-introduced.
    let mono_preferred_without_init_rt = launch::macos_process_age(
        Some(proc_start),
        Some(proc_start + 2_004_000_000),
        Some(img_mono + 4_000_000),
        None,
        Some(img_mono),
    );
    assert_eq!(mono_preferred_without_init_rt, Some(Duration::from_millis(4)));
}

#[cfg(target_os = "macos")]
#[test]
fn macos_mod_init_func_records_image_start_clocks() {
    let (rt, mono) = launch::macos_image_start_ns();
    assert!(rt.is_some(), "__DATA,__mod_init_func constructor should record CLOCK_REALTIME");
    assert!(mono.is_some(), "__DATA,__mod_init_func constructor should record CLOCK_MONOTONIC");
    assert!(launch::process_age().is_some(), "process_age should return Some on macOS");
}

#[cfg(target_os = "macos")]
#[test]
fn macos_exec_after_shell_sleep_excludes_pre_exec_time() {
    const CHILD_ENV: &str = "RUNE_TEST_MACOS_EXEC_AGE_CHILD";
    const CHILD_MARKER: &str = "MACOS_EXEC_AGE_CHILD_VERIFIED";
    if crate::env::var_os(CHILD_ENV).is_some() {
        let (img_rt, img_mono) = launch::macos_image_start_ns();
        let img_rt = img_rt.expect("__DATA,__mod_init_func should record CLOCK_REALTIME");
        assert!(img_mono.is_some(), "__DATA,__mod_init_func should record CLOCK_MONOTONIC");
        let proc_start = launch::macos_current_proc_start_ns()
            .expect("proc_pidinfo should report pbi_start");
        let pre_init = Duration::from_nanos(img_rt.saturating_sub(proc_start));
        assert!(
            pre_init >= Duration::from_millis(200),
            "expected shell sleep before exec to show in pbi_start -> image_start gap, got {pre_init:?}"
        );
        let age = launch::process_age().expect("process_age should return Some on macOS");
        let raw_rt_age = crate::time::system_now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()
            .and_then(|now| now.checked_sub(Duration::from_nanos(proc_start)))
            .expect("system_now should be after proc_start");
        let excluded = raw_rt_age.saturating_sub(age);
        assert!(
            excluded >= Duration::from_millis(200),
            "process_age ({age:?}) should exclude pre-exec shell sleep (raw_rt_age={raw_rt_age:?}, excluded={excluded:?})"
        );
        println!("{CHILD_MARKER}");
        return;
    }

    let exe = std::env::current_exe().expect("current test executable path");
    let full = concat!(module_path!(), "::macos_exec_after_shell_sleep_excludes_pre_exec_time");
    let test_name = full.strip_prefix(concat!(env!("CARGO_CRATE_NAME"), "::")).unwrap_or(full);
    let out = std::process::Command::new("/bin/sh")
        .args([
            "-c",
            "sleep 0.3; exec \"$1\" --exact \"$2\" --test-threads=1 --nocapture",
            "sh",
        ])
        .arg(&exe)
        .arg(test_name)
        .env(CHILD_ENV, "1")
        .output()
        .expect("spawn /bin/sh exec test child");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success() && stdout.contains(CHILD_MARKER),
        "exec child test failed ({}):\nstdout:\n{stdout}\nstderr:\n{stderr}",
        out.status
    );
}

#[test]
fn android_zygote_launch_preserves_proc_age_across_dlopen_gap() {
    // On Android, Zygote forks at `start_ticks` (1000.00 s at 100 Hz; tick end 1000.01 s) and
    // ART initializes for 80-350 ms before `System.loadLibrary` (`dlopen`) runs `.init_array`.
    // Android (`check_pre_init_cutoff = false`) keeps `/proc/self/stat`, while desktop Linux
    // (`check_pre_init_cutoff = true`) still clips >= 50 ms pre-`execve` launcher time.
    let start_ticks = 100_000.0;
    let ticks = 100.0;

    for (dlopen_gap_ms, ran_secs, expected_midpoint_s, expected_ran_blocked_s) in [
        (180u64, 0.182f64, 0.180f64, 0.1835f64),
        (350u64, 0.353f64, 0.350f64, 0.3540f64),
    ] {
        let image_start_ns = 1_000_000_000_000 + dlopen_gap_ms * 1_000_000;
        let now_ns = image_start_ns + 5_000_000; // 5 ms after `dlopen` `.init_array`

        // Without `schedstat` (`ran_secs = None`): midpoint of the 10 ms start tick.
        let android_no_sched = launch::linux_process_age_with_cutoff(
            Some((start_ticks, ticks)),
            None,
            false,
            now_ns,
            Some(image_start_ns),
            false,
        )
        .expect("Android keeps /proc/self/stat age across Zygote/dlopen gap");
        assert!(
            (android_no_sched.as_secs_f64() - expected_midpoint_s).abs() < 1e-6,
            "gap={dlopen_gap_ms}ms expected ~{expected_midpoint_s}s, got {android_no_sched:?}"
        );

        // With `schedstat` after blocking during ART startup: averaged with tick latest bound.
        let android_with_sched = launch::linux_process_age_with_cutoff(
            Some((start_ticks, ticks)),
            Some(ran_secs),
            false,
            now_ns,
            Some(image_start_ns),
            false,
        )
        .expect("Android keeps /proc/self/stat + schedstat age across Zygote/dlopen gap");
        assert!(
            (android_with_sched.as_secs_f64() - expected_ran_blocked_s).abs() < 1e-6,
            "gap={dlopen_gap_ms}ms expected ~{expected_ran_blocked_s}s, got {android_with_sched:?}"
        );

        // Desktop Linux (`check_pre_init_cutoff = true`) still clips the same gap to `image_age`.
        let desktop_no_sched = launch::linux_process_age_with_cutoff(
            Some((start_ticks, ticks)),
            None,
            false,
            now_ns,
            Some(image_start_ns),
            true,
        )
        .expect("desktop Linux clips pre-execve gap");
        assert_eq!(desktop_no_sched, Duration::from_millis(5));

        let desktop_with_sched = launch::linux_process_age_with_cutoff(
            Some((start_ticks, ticks)),
            Some(ran_secs),
            false,
            now_ns,
            Some(image_start_ns),
            true,
        )
        .expect("desktop Linux clips pre-execve gap with schedstat");
        assert_eq!(desktop_with_sched, Duration::from_millis(5));
    }
}

#[test]
fn android_process_age_falls_back_to_init_array_when_proc_stat_unavailable() {
    let image_start_ns = 1_000_180_000_000u64;
    let now_ns = image_start_ns + 5_000_000;

    // Missing `/proc/self/stat` falls back to `.init_array` `CLOCK_BOOTTIME` elapsed duration.
    assert_eq!(
        launch::linux_process_age_with_cutoff(None, None, false, now_ns, Some(image_start_ns), false),
        Some(Duration::from_millis(5))
    );

    // Non-positive `sysconf(_SC_CLK_TCK)` (`0.0` or `-1.0`) also falls back to `.init_array`.
    assert_eq!(
        launch::linux_process_age_with_cutoff(
            Some((100_000.0, 0.0)),
            None,
            false,
            now_ns,
            Some(image_start_ns),
            false,
        ),
        Some(Duration::from_millis(5))
    );
    assert_eq!(
        launch::linux_process_age_with_cutoff(
            Some((100_000.0, -1.0)),
            None,
            false,
            now_ns,
            Some(image_start_ns),
            false,
        ),
        Some(Duration::from_millis(5))
    );

    // Without either `/proc/self/stat` or `.init_array`, returns `None`; backward clock saturates.
    assert_eq!(launch::linux_process_age_with_cutoff(None, None, false, now_ns, None, false), None);
    assert_eq!(
        launch::linux_process_age_with_cutoff(None, None, false, image_start_ns - 1_000_000, Some(image_start_ns), false),
        Some(Duration::ZERO)
    );
}

#[test]
fn android_proc_stat_parses_package_and_nested_comm_names() {
    let pkg = "12345 (com.example.tv:player) S 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 456789 20";
    assert_eq!(launch::parse_linux_stat_start_ticks(pkg), Some(456_789.0));

    let nested = "12345 (com.example.app (worker)) S 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 654321 20";
    assert_eq!(launch::parse_linux_stat_start_ticks(nested), Some(654_321.0));

    let missing_close = "12345 (com.example.tv:player S 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 456789 20";
    assert_eq!(launch::parse_linux_stat_start_ticks(missing_close), None);
    assert_eq!(launch::parse_linux_stat_start_ticks("12345 (com.example.tv:player) S 1 2 3"), None);
}
