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
    use std::path::Path;

    const CHILD_ENV: &str = "RUNE_LOCAL_TIME_TZ_REFRESH_CHILD";
    /// 2024-07-01 12:00:00 UTC (summer / EDT in America/New_York).
    const SUMMER_MS: i64 = 1_719_835_200_000;
    /// 2024-01-15 12:00:00 UTC (winter / EST in America/New_York).
    const WINTER_MS: i64 = 1_705_320_000_000;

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
    #[ignore = "runs in a single-threaded child of local_time_picks_up_tz_changes_across_dst_seasons"]
    #[allow(unsafe_code)]
    fn tz_change_child() {
        if crate::env::var(CHILD_ENV).as_deref() != Some("1") {
            return;
        }
        let original_tz = crate::env::var_os("TZ");

        // Starts in TZ=UTC (set by the parent test).
        let summer_utc = LocalTime::at(SUMMER_MS);
        let winter_utc = LocalTime::at(WINTER_MS);
        assert_eq!(summer_utc.offset, 0);
        assert_eq!((summer_utc.year, summer_utc.month, summer_utc.day, summer_utc.hour), (2024, 7, 1, 12));
        assert_eq!(winter_utc.offset, 0);
        assert_eq!((winter_utc.year, winter_utc.month, winter_utc.day, winter_utc.hour), (2024, 1, 15, 12));

        // Switch to a POSIX TZ string with DST rules (works even without tzdata installed).
        // SAFETY: This ignored helper runs exclusively in a single-threaded child process
        // (`--test-threads=1`), so mutating the process environment cannot race with other threads.
        unsafe { std::env::set_var("TZ", "EST5EDT,M3.2.0,M11.1.0") };
        let summer_posix = LocalTime::at(SUMMER_MS);
        let winter_posix = LocalTime::at(WINTER_MS);
        assert_eq!(summer_posix.offset, -14_400);
        assert_eq!((summer_posix.year, summer_posix.month, summer_posix.day, summer_posix.hour), (2024, 7, 1, 8));
        assert_eq!(winter_posix.offset, -18_000);
        assert_eq!((winter_posix.year, winter_posix.month, winter_posix.day, winter_posix.hour), (2024, 1, 15, 7));

        // Switch to a positive-offset zone east of UTC.
        // SAFETY: Single-threaded child process (`--test-threads=1`).
        unsafe { std::env::set_var("TZ", "JST-9") };
        assert_eq!(LocalTime::at(SUMMER_MS).offset, 32_400);

        // When the IANA time-zone database is installed, verify tzfile loading across
        // UTC -> America/New_York for both summer (EDT) and winter (EST).
        if Path::new("/usr/share/zoneinfo/America/New_York").is_file() {
            // SAFETY: Single-threaded child process (`--test-threads=1`).
            unsafe { std::env::set_var("TZ", "UTC") };
            assert_eq!(LocalTime::at(SUMMER_MS).offset, 0);
            assert_eq!(LocalTime::at(WINTER_MS).offset, 0);

            // SAFETY: Single-threaded child process (`--test-threads=1`).
            unsafe { std::env::set_var("TZ", "America/New_York") };
            let summer_ny = LocalTime::at(SUMMER_MS);
            let winter_ny = LocalTime::at(WINTER_MS);
            assert_eq!(summer_ny.offset, -14_400);
            assert_eq!((summer_ny.year, summer_ny.month, summer_ny.day, summer_ny.hour), (2024, 7, 1, 8));
            assert_eq!(winter_ny.offset, -18_000);
            assert_eq!((winter_ny.year, winter_ny.month, winter_ny.day, winter_ny.hour), (2024, 1, 15, 7));
        }

        // Exercise the Env -> Localtime transition (unsetting TZ reads `/etc/localtime`).
        // SAFETY: Single-threaded child process (`--test-threads=1`).
        unsafe { std::env::remove_var("TZ") };
        let system_offset = LocalTime::at(SUMMER_MS).offset;
        assert!((-86_400..=86_400).contains(&system_offset), "unexpected system offset: {system_offset}");

        // Restore the original TZ value and verify the offset switches back to UTC.
        match original_tz {
            Some(tz) => {
                // SAFETY: Single-threaded child process (`--test-threads=1`).
                unsafe { std::env::set_var("TZ", tz) };
            }
            None => {
                // SAFETY: Single-threaded child process (`--test-threads=1`).
                unsafe { std::env::remove_var("TZ") };
            }
        }
        assert_eq!(LocalTime::at(SUMMER_MS).offset, 0);
        assert_eq!(LocalTime::at(WINTER_MS).offset, 0);
    }

    #[test]
    fn localtime_stat_tracks_symlink_target_replacement_and_removal() {
        let dir = std::env::temp_dir().join(format!("rune_localtime_stat_{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let zone_a = dir.join("zone_a");
        let zone_b = dir.join("zone_b");
        let link = dir.join("localtime");
        std::fs::write(&zone_a, b"UTC").expect("write zone_a");
        std::fs::write(&zone_b, b"America/New_York").expect("write zone_b");

        assert_eq!(localtime_stat_at(&link), None);

        std::os::unix::fs::symlink(&zone_a, &link).expect("symlink zone_a");
        let stat_a = localtime_stat_at(&link).expect("stat zone_a");
        assert_eq!(localtime_stat_at(&link), Some(stat_a));

        // Atomically replace symlink to point to zone_b (as timedatectl does).
        let link_tmp = dir.join("localtime.tmp");
        std::os::unix::fs::symlink(&zone_b, &link_tmp).expect("symlink zone_b");
        std::fs::rename(&link_tmp, &link).expect("replace localtime symlink");
        let stat_b = localtime_stat_at(&link).expect("stat zone_b");
        assert_ne!(stat_a, stat_b);

        std::fs::remove_file(&link).expect("remove localtime symlink");
        assert_eq!(localtime_stat_at(&link), None);

        std::fs::remove_dir_all(&dir).expect("clean up temp dir");
    }
}
