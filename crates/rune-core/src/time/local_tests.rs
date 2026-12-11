use super::*;

#[test]
fn at_offset_splits_epoch_leap_day_and_pre_epoch_dates() {
    let epoch = LocalTime::at_offset(0, 0);
    assert_eq!(
        (epoch.year, epoch.month, epoch.day, epoch.hour, epoch.minute, epoch.second, epoch.offset),
        (1970, 1, 1, 0, 0, 0, 0),
    );

    // 2024-02-29 23:30:45 UTC shifted +02:00 rolls into 2024-03-01 01:30:45.
    let leap = LocalTime::at_offset(1_709_249_445_000, 7_200);
    assert_eq!(
        (leap.year, leap.month, leap.day, leap.hour, leap.minute, leap.second, leap.offset),
        (2024, 3, 1, 1, 30, 45, 7_200),
    );

    // 1969-12-31 23:59:59 UTC.
    let pre = LocalTime::at_offset(-1_000, 0);
    assert_eq!(
        (pre.year, pre.month, pre.day, pre.hour, pre.minute, pre.second, pre.offset),
        (1969, 12, 31, 23, 59, 59, 0),
    );
}

#[cfg(unix)]
mod unix_tz_refresh {
    use super::*;
    use std::ffi::OsString;
    use std::path::{Path, PathBuf};

    const CHILD_ENV: &str = "RUNE_LOCAL_TIME_TZ_REFRESH_CHILD";
    /// 2024-07-01 12:00:00 UTC (summer / EDT in America/New_York).
    const SUMMER_MS: i64 = 1_719_835_200_000;
    /// 2024-01-15 12:00:00 UTC (winter / EST in America/New_York).
    const WINTER_MS: i64 = 1_705_320_000_000;

    #[cfg(target_os = "linux")]
    fn assert_no_concurrent_test_threads() {
        let status = std::fs::read_to_string("/proc/self/status").expect("read /proc/self/status");
        let threads: usize = status
            .lines()
            .find_map(|line| line.strip_prefix("Threads:"))
            .and_then(|value| value.trim().parse().ok())
            .expect("parse Threads from /proc/self/status");
        // Under `--exact --test-threads=1`, `libtest` runs this test either on the main thread (1)
        // or on a single test worker thread while the main thread blocks in `recv()` (2).
        assert!(
            (1..=2).contains(&threads),
            "expected at most 2 threads (libtest main + single test worker), found {threads}",
        );
    }

    #[cfg(not(target_os = "linux"))]
    fn assert_no_concurrent_test_threads() {}

    /// RAII guard that captures an environment variable and restores it on `Drop`, including
    /// during panic unwinding.
    struct EnvGuard {
        key: &'static str,
        original: Option<OsString>,
    }

    impl EnvGuard {
        fn capture(key: &'static str) -> Self {
            assert_eq!(
                crate::env::var(CHILD_ENV).as_deref(),
                Some("1"),
                "EnvGuard may only run inside the isolated tz_change_child subprocess",
            );
            assert_no_concurrent_test_threads();
            Self { key, original: crate::env::var_os(key) }
        }

        #[allow(unsafe_code)]
        fn set(&self, value: &str) {
            // SAFETY: `EnvGuard::capture` verifies we are inside the isolated `tz_change_child`
            // subprocess launched with `--exact --test-threads=1` (and checks `/proc/self/status`
            // on Linux). Under `--exact --test-threads=1`, `libtest` runs only this test—either on
            // the main thread or on a single test worker thread while the main thread blocks
            // waiting for completion without reading the environment—and `rune-core` spawns no
            // background threads during this test, so no other thread concurrently reads or writes
            // the process environment.
            unsafe { std::env::set_var(self.key, value) };
        }

        #[allow(unsafe_code)]
        fn remove(&self) {
            // SAFETY: Same isolated `tz_change_child` subprocess precondition enforced by
            // `EnvGuard::capture`: no other test or background thread runs concurrently, and any
            // parked `libtest` main thread performs no environment access while this test runs.
            unsafe { std::env::remove_var(self.key) };
        }
    }

    impl Drop for EnvGuard {
        #[allow(unsafe_code)]
        fn drop(&mut self) {
            match self.original.as_ref() {
                Some(value) => {
                    // SAFETY: `EnvGuard` is constructed only via `EnvGuard::capture` inside the
                    // isolated `tz_change_child` subprocess (`--exact --test-threads=1`), where no
                    // other test or background thread runs concurrently and any parked `libtest`
                    // main thread performs no environment access while this test runs.
                    unsafe { std::env::set_var(self.key, value) };
                }
                None => {
                    // SAFETY: Same isolated `tz_change_child` subprocess precondition as above.
                    unsafe { std::env::remove_var(self.key) };
                }
            }
        }
    }

    struct TempDirGuard(PathBuf);

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).ok();
        }
    }

    fn assert_local(epoch_ms: i64, expected: (i32, u32, u32, u32, u32, u32, i32)) {
        let local = LocalTime::at(epoch_ms);
        assert_eq!(
            (local.year, local.month, local.day, local.hour, local.minute, local.second, local.offset),
            expected,
        );
        assert_eq!(local, LocalTime::at_offset(epoch_ms, expected.6));
    }

    #[test]
    fn local_time_picks_up_tz_changes_across_dst_seasons() {
        let out = std::process::Command::new(std::env::current_exe().expect("current test binary"))
            .args([
                "--exact",
                "time::local::tests::unix_tz_refresh::tz_change_child",
                "--ignored",
                "--test-threads=1",
                "--nocapture",
            ])
            .env(CHILD_ENV, "1")
            .env("TZ", "UTC")
            .output()
            .expect("spawn child test process");
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "child test failed:\nstdout:\n{stdout}\nstderr:\n{stderr}");
        assert!(stdout.contains("1 passed"), "child test did not execute:\nstdout:\n{stdout}\nstderr:\n{stderr}");
    }

    #[test]
    #[ignore = "runs in an isolated child process of local_time_picks_up_tz_changes_across_dst_seasons"]
    fn tz_change_child() {
        if crate::env::var(CHILD_ENV).as_deref() != Some("1") {
            return;
        }
        let tz_guard = EnvGuard::capture("TZ");

        // Starts in TZ=UTC (set by the parent test).
        assert_local(SUMMER_MS, (2024, 7, 1, 12, 0, 0, 0));
        assert_local(WINTER_MS, (2024, 1, 15, 12, 0, 0, 0));

        // Switch to a POSIX TZ string with DST rules (works even without tzdata installed).
        tz_guard.set("EST5EDT,M3.2.0,M11.1.0");
        assert_local(SUMMER_MS, (2024, 7, 1, 8, 0, 0, -14_400));
        assert_local(WINTER_MS, (2024, 1, 15, 7, 0, 0, -18_000));

        // Switch to a positive-offset zone east of UTC and verify converted fields and offsets.
        tz_guard.set("JST-9");
        assert_local(SUMMER_MS, (2024, 7, 1, 21, 0, 0, 32_400));
        assert_local(WINTER_MS, (2024, 1, 15, 21, 0, 0, 32_400));

        // Empty `TZ=""` is distinct from unset `TZ` and resolves to UTC across Unix libcs.
        tz_guard.set("");
        assert!(matches!(TzKey::current(), TzKey::Env { tz, .. } if tz.is_empty()));
        assert_local(SUMMER_MS, (2024, 7, 1, 12, 0, 0, 0));
        assert_local(WINTER_MS, (2024, 1, 15, 12, 0, 0, 0));

        // When the IANA time-zone database is installed, verify tzfile loading across
        // UTC -> America/New_York -> empty TZ="" for both summer (EDT) and winter (EST).
        if Path::new("/usr/share/zoneinfo/America/New_York").is_file() {
            tz_guard.set("UTC");
            assert_local(SUMMER_MS, (2024, 7, 1, 12, 0, 0, 0));
            assert_local(WINTER_MS, (2024, 1, 15, 12, 0, 0, 0));

            tz_guard.set("America/New_York");
            assert_local(SUMMER_MS, (2024, 7, 1, 8, 0, 0, -14_400));
            assert_local(WINTER_MS, (2024, 1, 15, 7, 0, 0, -18_000));

            tz_guard.set("");
            assert_local(SUMMER_MS, (2024, 7, 1, 12, 0, 0, 0));
            assert_local(WINTER_MS, (2024, 1, 15, 12, 0, 0, 0));
        }

        // Exercise the Env -> Localtime transition (unsetting TZ reads `/etc/localtime`).
        tz_guard.remove();
        assert!(matches!(TzKey::current(), TzKey::Localtime(_)));
        let system_summer = LocalTime::at(SUMMER_MS);
        assert!(
            (-86_400..=86_400).contains(&system_summer.offset),
            "unexpected system offset: {}",
            system_summer.offset,
        );
        assert_eq!(system_summer, LocalTime::at_offset(SUMMER_MS, system_summer.offset));

        // Move away from UTC before dropping `tz_guard` so `Drop` proves restoration back to UTC.
        tz_guard.set("JST-9");
        assert_local(SUMMER_MS, (2024, 7, 1, 21, 0, 0, 32_400));
        drop(tz_guard);
        assert_eq!(crate::env::var("TZ").as_deref(), Some("UTC"));
        assert_local(SUMMER_MS, (2024, 7, 1, 12, 0, 0, 0));
        assert_local(WINTER_MS, (2024, 1, 15, 12, 0, 0, 0));

        // Verify `EnvGuard` also restores `TZ` when a block panics mid-mutation.
        let panicked = std::panic::catch_unwind(|| {
            let inner_guard = EnvGuard::capture("TZ");
            inner_guard.set("JST-9");
            assert_local(SUMMER_MS, (2024, 7, 1, 21, 0, 0, 32_400));
            panic!("unwind to verify EnvGuard drop restoration");
        });
        assert!(panicked.is_err());
        assert_eq!(crate::env::var("TZ").as_deref(), Some("UTC"));
        assert_local(SUMMER_MS, (2024, 7, 1, 12, 0, 0, 0));
    }

    #[test]
    fn localtime_stat_tracks_symlink_target_replacement_and_removal() {
        let dir = std::env::temp_dir().join(format!("rune_localtime_stat_{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let _dir_guard = TempDirGuard(dir.clone());
        let zone_a = dir.join("zone_a");
        let zone_b = dir.join("zone_b");
        let link = dir.join("localtime");
        std::fs::write(&zone_a, b"UTC").expect("write zone_a");
        std::fs::write(&zone_b, b"America/New_York").expect("write zone_b");

        assert_eq!(localtime_stat_at(&link), None);

        std::os::unix::fs::symlink(&zone_a, &link).expect("symlink zone_a");
        let stat_a = localtime_stat_at(&link).expect("stat zone_a");
        assert_eq!(localtime_stat_at(&link), Some(stat_a));

        // Nanosecond timestamp differences alone invalidate the cached fingerprint.
        let mut diff_mtime_nsec = stat_a;
        diff_mtime_nsec.mtime_nsec = stat_a.mtime_nsec.wrapping_add(1);
        assert_ne!(stat_a, diff_mtime_nsec);
        let mut diff_ctime_nsec = stat_a;
        diff_ctime_nsec.ctime_nsec = stat_a.ctime_nsec.wrapping_add(1);
        assert_ne!(stat_a, diff_ctime_nsec);

        // Atomically replace symlink to point to zone_b (as timedatectl does).
        let link_tmp = dir.join("localtime.tmp");
        std::os::unix::fs::symlink(&zone_b, &link_tmp).expect("symlink zone_b");
        std::fs::rename(&link_tmp, &link).expect("replace localtime symlink");
        let stat_b = localtime_stat_at(&link).expect("stat zone_b");
        assert_ne!(stat_a, stat_b);

        // In-place target content change also invalidates the metadata fingerprint.
        std::fs::write(&zone_b, b"Asia/Tokyo").expect("rewrite zone_b");
        let stat_c = localtime_stat_at(&link).expect("stat updated zone_b");
        assert_ne!(stat_b, stat_c);

        std::fs::remove_file(&link).expect("remove localtime symlink");
        assert_eq!(localtime_stat_at(&link), None);
    }
}
