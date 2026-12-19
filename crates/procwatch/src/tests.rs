use super::*;

#[global_allocator]
static ALLOC: alloc::Counting = alloc::Counting::system();

#[test]
fn counts_this_threads_allocations_and_live_heap() {
    let live = alloc::heap().unwrap().live;
    let before = alloc::thread_allocations();
    let held = std::hint::black_box(vec![0u8; 1 << 20]);
    assert_eq!(alloc::thread_allocations() - before, 1);
    // Other tests allocate in parallel, so allow slack.
    assert!(alloc::heap().unwrap().live - live >= (1 << 20) - (256 << 10));
    drop(held);
    let quiet = alloc::thread_allocations();
    let _ = std::hint::black_box(1 + 1);
    assert_eq!(alloc::thread_allocations(), quiet);
}

#[test]
#[allow(unsafe_code)]
fn thread_bytes_count_requests_not_frees_on_this_thread_only() {
    use std::alloc::{GlobalAlloc, Layout};
    let allocator = alloc::Counting::system();
    let before = alloc::thread_allocated_bytes().unwrap();
    // SAFETY: valid layouts, checked allocations, each freed once with its layout.
    unsafe {
        let layout = Layout::from_size_align(128, 8).unwrap();
        let p = allocator.alloc_zeroed(layout);
        assert!(!p.is_null());
        let p = allocator.realloc(p, layout, 256);
        assert!(!p.is_null());
        allocator.dealloc(p, Layout::from_size_align(256, 8).unwrap());
    }
    assert_eq!(alloc::thread_allocated_bytes().unwrap() - before, 384);
    let threads: Vec<_> = (0..8)
        .map(|_| {
            std::thread::spawn(|| {
                let start = alloc::thread_allocated_bytes().unwrap();
                for _ in 0..10_000 {
                    drop(std::hint::black_box(vec![42u8; 128]));
                }
                alloc::thread_allocated_bytes().unwrap() - start
            })
        })
        .collect();
    for thread in threads {
        assert_eq!(thread.join().unwrap(), 1_280_000);
    }
}

/// XNU raises the lifetime peak only when a ledger credit is checked, so a read can find
/// the footprint a page or so above its peak (seen: 16 KiB). Allow 1 MiB: a misread field
/// is far off, and a zero peak still fails.
#[cfg(target_os = "macos")]
fn peak_keeps_up(footprint: u64, peak: u64) -> bool {
    peak > 0 && peak + (1 << 20) >= footprint
}

#[cfg(any(target_os = "macos", windows, target_os = "linux", target_os = "android"))]
fn assert_cpu_time_advances(before: Duration) -> Duration {
    let mut acc = 0u64;
    let t0 = now();
    let after = loop {
        for _ in 0..1_000_000 {
            acc = std::hint::black_box(acc.wrapping_add(1));
        }
        let cur = usage().cpu_time.unwrap();
        assert!(cur >= before, "cpu_time moved backwards: {before:?} -> {cur:?}");
        if cur > before || t0.elapsed() >= Duration::from_secs(2) {
            break cur;
        }
    };
    std::hint::black_box(acc);
    assert!(after > before, "expected cpu_time to advance while spinning: {before:?} -> {after:?}");
    after
}

#[test]
fn usage_default_leaves_all_fields_none() {
    let u = Usage::default();
    assert_eq!(u.footprint, None);
    assert_eq!(u.footprint_peak, None);
    assert_eq!(u.resident, None);
    assert_eq!(u.resident_peak, None);
    assert_eq!(u.private_commit, None);
    assert_eq!(u.anonymous_resident, None);
    assert_eq!(u.fds, None);
    assert_eq!(u.cpu_time, None);
}

#[test]
fn mach_tick_conversion_handles_timebases_and_bounds() {
    assert_eq!(usage::duration_from_mach_ticks(0, 0, 1, 1), Some(Duration::ZERO));
    // Intel 1:1 (ticks are nanoseconds).
    assert_eq!(
        usage::duration_from_mach_ticks(1_250_000_000, 750_000_000, 1, 1),
        Some(Duration::from_secs(2))
    );
    // Apple Silicon 125/3 (24 MHz clock: 24_000_000 ticks == 1 second).
    assert_eq!(
        usage::duration_from_mach_ticks(18_000_000, 6_000_000, 125, 3),
        Some(Duration::from_secs(1))
    );
    assert_eq!(usage::duration_from_mach_ticks(1, 0, 125, 3), Some(Duration::from_nanos(41)));
    // Large values exceeding u64::MAX nanoseconds convert without overflow.
    assert_eq!(
        usage::duration_from_mach_ticks(u64::MAX, u64::MAX, 125, 3),
        Some(Duration::new(1_537_228_672_809, 129_301_250))
    );
    // Zero numerator/denominator and Duration second overflow are rejected.
    assert_eq!(usage::duration_from_mach_ticks(10, 20, 0, 1), None);
    assert_eq!(usage::duration_from_mach_ticks(10, 20, 1, 0), None);
    assert_eq!(usage::duration_from_mach_ticks(u64::MAX, u64::MAX, u32::MAX, 1), None);
}

#[test]
fn linux_timeval_conversion_handles_carries_and_bounds() {
    assert_eq!(usage::linux::duration_from_timevals(0, 0, 0, 0), Some(Duration::ZERO));
    assert_eq!(
        usage::linux::duration_from_timevals(1, 250_000, 2, 500_000),
        Some(Duration::new(3, 750_000_000))
    );
    // Microsecond carry across user + system.
    assert_eq!(
        usage::linux::duration_from_timevals(0, 999_999, 0, 999_999),
        Some(Duration::new(1, 999_998_000))
    );
    // Maximum signed 64-bit seconds with microsecond carry fit in u64::MAX seconds.
    assert_eq!(
        usage::linux::duration_from_timevals(
            i128::from(i64::MAX),
            999_999,
            i128::from(i64::MAX),
            999_999,
        ),
        Some(Duration::new(u64::MAX, 999_998_000))
    );
    // Negative components or overflow past Duration::MAX are rejected.
    assert_eq!(usage::linux::duration_from_timevals(-1, 0, 0, 0), None);
    assert_eq!(usage::linux::duration_from_timevals(0, -1, 0, 0), None);
    assert_eq!(usage::linux::duration_from_timevals(0, 0, -1, 0), None);
    assert_eq!(usage::linux::duration_from_timevals(0, 0, 0, -1), None);
    assert_eq!(usage::linux::duration_from_timevals(i128::from(u64::MAX), 0, 1, 0), None);
}

#[cfg(target_os = "macos")]
#[test]
fn memory_usage_reads_macos_memory_without_allocs_fds_or_cpu() {
    let allocs_before = alloc::thread_allocations();
    let u = memory_usage();
    assert_eq!(alloc::thread_allocations(), allocs_before);
    let footprint = u.footprint.unwrap();
    assert!(footprint > 0 && peak_keeps_up(footprint, u.footprint_peak.unwrap()), "{u:?}");
    assert!(u.resident.unwrap() > 0, "{u:?}");
    assert_eq!(u.fds, None);
    assert_eq!(u.cpu_time, None);
}

#[cfg(target_os = "macos")]
#[test]
fn usage_reads_memory_and_files_without_threads() {
    let u = usage();
    let footprint = u.footprint.unwrap();
    assert!(footprint > 0 && peak_keeps_up(footprint, u.footprint_peak.unwrap()), "{u:?}");
    assert!(u.resident.unwrap() > 0 && u.fds.unwrap() >= 3, "{u:?}");
    let cpu_before = u.cpu_time.unwrap();
    let snap = snapshot().unwrap();
    let cpu_after = assert_cpu_time_advances(cpu_before);
    assert!(
        snap.cpu_s + 1e-6 >= cpu_before.as_secs_f64() && cpu_after.as_secs_f64() + 1e-6 >= snap.cpu_s,
        "before={cpu_before:?} snap={} after={cpu_after:?}",
        snap.cpu_s
    );
    let opened: Vec<_> = (0..8).map(|_| std::fs::File::open("Cargo.toml").unwrap()).collect();
    assert!(usage().fds.unwrap() >= u.fds.unwrap() + 4);
    drop(opened);
}

#[cfg(windows)]
#[test]
fn memory_usage_reads_windows_memory_without_allocs_or_cpu() {
    let allocs_before = alloc::thread_allocations();
    let u = memory_usage();
    assert_eq!(alloc::thread_allocations(), allocs_before);
    let resident = u.resident.unwrap();
    let peak = u.resident_peak.unwrap();
    let private = u.private_commit.unwrap();
    assert!(resident > 0, "{u:?}");
    assert!(peak >= resident, "{u:?}");
    assert!(private > 0, "{u:?}");
    if let Some(pws) = u.anonymous_resident {
        assert!(pws > 0 && pws <= resident, "{u:?}");
    }
    assert_eq!(u.footprint, None);
    assert_eq!(u.footprint_peak, None);
    assert_eq!(u.fds, None);
    assert_eq!(u.cpu_time, None);
}

#[cfg(windows)]
#[test]
fn usage_reads_windows_memory_counters() {
    let allocs_before = alloc::thread_allocations();
    let u = usage();
    assert_eq!(alloc::thread_allocations(), allocs_before);
    let resident = u.resident.unwrap();
    let peak = u.resident_peak.unwrap();
    let private = u.private_commit.unwrap();
    assert!(resident > 0, "{u:?}");
    assert!(peak >= resident, "{u:?}");
    assert!(private > 0, "{u:?}");
    if let Some(pws) = u.anonymous_resident {
        assert!(pws > 0 && pws <= resident, "{u:?}");
    }
    let cpu_before = u.cpu_time.unwrap();
    assert_cpu_time_advances(cpu_before);
    assert_eq!(u.footprint, None);
    assert_eq!(u.footprint_peak, None);
    assert_eq!(u.fds, None);
}

#[cfg(windows)]
#[test]
#[allow(unsafe_code)]
fn windows_memory_counters_ex2_layout_and_fallback() {
    use std::mem::{offset_of, size_of};
    use usage::windows::{ProcessMemoryCountersEx, ProcessMemoryCountersEx2};

    let cb_ex = size_of::<ProcessMemoryCountersEx>() as u32;
    let cb_ex2 = size_of::<ProcessMemoryCountersEx2>() as u32;
    #[cfg(target_pointer_width = "64")]
    assert_eq!((cb_ex, cb_ex2), (80, 96));
    #[cfg(target_pointer_width = "32")]
    assert_eq!((cb_ex, cb_ex2), (44, 56));
    assert_eq!(
        offset_of!(ProcessMemoryCountersEx2, private_working_set_size),
        size_of::<ProcessMemoryCountersEx>()
    );
    assert_eq!(
        offset_of!(ProcessMemoryCountersEx2, shared_commit_usage),
        size_of::<ProcessMemoryCountersEx>() + size_of::<usize>()
    );

    // Full EX2 fill populates anonymous_resident from PrivateWorkingSetSize.
    let mut calls = Vec::new();
    let full = usage::windows::read_with(|ptr, cb| {
        calls.push(cb);
        let p = ptr.cast::<ProcessMemoryCountersEx2>();
        // SAFETY: `read_with` allocates and zero-initializes `ProcessMemoryCountersEx2` for `cb_ex2`.
        unsafe {
            assert_eq!((*p).cb, cb_ex2);
            (*p).cb = cb_ex2;
            (*p).working_set_size = 16_384;
            (*p).peak_working_set_size = 32_768;
            (*p).private_usage = 12_288;
            (*p).private_working_set_size = 8_192;
            (*p).shared_commit_usage = 4_096;
        }
        1
    });
    assert_eq!(calls, [cb_ex2]);
    assert_eq!(full.resident, Some(16_384));
    assert_eq!(full.resident_peak, Some(32_768));
    assert_eq!(full.private_commit, Some(12_288));
    assert_eq!(full.anonymous_resident, Some(8_192));

    // EX2 succeeding with a truncated `cb` (EX-only) leaves anonymous_resident None without retry.
    calls.clear();
    let short = usage::windows::read_with(|ptr, cb| {
        calls.push(cb);
        let p = ptr.cast::<ProcessMemoryCountersEx2>();
        // SAFETY: `read_with` allocates and zero-initializes `ProcessMemoryCountersEx2` for `cb_ex2`.
        unsafe {
            (*p).cb = cb_ex;
            (*p).working_set_size = 16_384;
            (*p).peak_working_set_size = 20_480;
            (*p).private_usage = 10_240;
            (*p).private_working_set_size = 999;
        }
        1
    });
    assert_eq!(calls, [cb_ex2]);
    assert_eq!(short.resident, Some(16_384));
    assert_eq!(short.private_commit, Some(10_240));
    assert_eq!(short.anonymous_resident, None);

    // When EX2 fails (older Windows), read_with falls back to EX cleanly.
    calls.clear();
    let fallback = usage::windows::read_with(|ptr, cb| {
        calls.push(cb);
        if cb == cb_ex2 {
            return 0;
        }
        assert_eq!(cb, cb_ex);
        let p = ptr.cast::<ProcessMemoryCountersEx>();
        // SAFETY: `read_with` allocates and zero-initializes `ProcessMemoryCountersEx` for `cb_ex`.
        unsafe {
            assert_eq!((*p).cb, cb_ex);
            (*p).cb = cb_ex;
            (*p).working_set_size = 4_096;
            (*p).peak_working_set_size = 8_192;
            (*p).private_usage = 2_048;
        }
        1
    });
    assert_eq!(calls, [cb_ex2, cb_ex]);
    assert_eq!(fallback.resident, Some(4_096));
    assert_eq!(fallback.resident_peak, Some(8_192));
    assert_eq!(fallback.private_commit, Some(2_048));
    assert_eq!(fallback.anonymous_resident, None);
}

#[cfg(windows)]
#[test]
#[allow(unsafe_code)]
fn windows_failed_call_never_reads_output() {
    use std::mem::size_of;
    use usage::windows::{ProcessMemoryCountersEx, ProcessMemoryCountersEx2};

    let cb_ex2 = size_of::<ProcessMemoryCountersEx2>() as u32;
    let cb_ex = size_of::<ProcessMemoryCountersEx>() as u32;
    let mut seen = Vec::new();
    let u = usage::windows::read_with(|ptr, cb| {
        seen.push(cb);
        if cb == cb_ex2 {
            let p = ptr.cast::<ProcessMemoryCountersEx2>();
            // SAFETY: `read_with` allocates and zero-initializes the EX2 buffer for this callback.
            unsafe {
                assert_eq!((*p).cb, cb);
                (*p).working_set_size = 999;
                (*p).peak_working_set_size = 999;
                (*p).private_usage = 999;
                (*p).private_working_set_size = 999;
            }
        } else {
            assert_eq!(cb, cb_ex);
            let p = ptr.cast::<ProcessMemoryCountersEx>();
            // SAFETY: `read_with` allocates and zero-initializes the EX buffer for this callback.
            unsafe {
                assert_eq!((*p).cb, cb);
                (*p).working_set_size = 999;
                (*p).peak_working_set_size = 999;
                (*p).private_usage = 999;
            }
        }
        0
    });
    assert_eq!(seen, [cb_ex2, cb_ex]);
    assert_eq!(u, Usage::default());
}

#[cfg(windows)]
#[test]
#[allow(unsafe_code)]
fn windows_cpu_time_conversion_and_failure_isolation() {
    use usage::windows::FileTime;

    assert_eq!(
        usage::windows::duration_from_filetimes(FileTime::default(), FileTime::default()),
        Some(Duration::ZERO)
    );
    // 1.25 s kernel + 0.75 s user in 100 ns ticks.
    assert_eq!(
        usage::windows::duration_from_filetimes(
            FileTime { dw_low_date_time: 12_500_000, dw_high_date_time: 0 },
            FileTime { dw_low_date_time: 7_500_000, dw_high_date_time: 0 },
        ),
        Some(Duration::from_secs(2))
    );
    // High/low 32-bit reassembly and single-tick precision (100 ns).
    assert_eq!(
        usage::windows::duration_from_filetimes(
            FileTime { dw_low_date_time: u32::MAX, dw_high_date_time: 0 },
            FileTime { dw_low_date_time: 1, dw_high_date_time: 0 },
        ),
        Some(Duration::new(429, 496_729_600))
    );
    // Maximum u64 kernel + u64 user ticks do not overflow.
    let max_ft = FileTime { dw_low_date_time: u32::MAX, dw_high_date_time: u32::MAX };
    assert_eq!(
        usage::windows::duration_from_filetimes(max_ft, max_ft),
        Some(Duration::new(3_689_348_814_741, 910_323_000))
    );

    // Failed GetProcessTimes never reads outputs.
    let failed = usage::windows::read_cpu_time_with(|_, _, kernel, user| {
        // SAFETY: `read_cpu_time_with` passes valid writable `FileTime` pointers.
        unsafe {
            *kernel = FileTime { dw_low_date_time: 10_000_000, dw_high_date_time: 0 };
            *user = FileTime { dw_low_date_time: 20_000_000, dw_high_date_time: 0 };
        }
        0
    });
    assert_eq!(failed, None);

    // Memory read failure preserves cpu_time.
    let cpu_only = usage::windows::read_usage_with(
        |_, _| 0,
        |_, _, kernel, user| {
            // SAFETY: `read_cpu_time_with` passes valid writable `FileTime` pointers.
            unsafe {
                *kernel = FileTime { dw_low_date_time: 5_000_000, dw_high_date_time: 0 };
                *user = FileTime { dw_low_date_time: 15_000_000, dw_high_date_time: 0 };
            }
            1
        },
    );
    assert_eq!(cpu_only.resident, None);
    assert_eq!(cpu_only.cpu_time, Some(Duration::from_secs(2)));

    // CPU time read failure preserves memory counters.
    let mem_only = usage::windows::read_usage_with(
        |ptr, cb| {
            assert_eq!(cb as usize, std::mem::size_of::<usage::windows::ProcessMemoryCountersEx2>());
            let p = ptr.cast::<usage::windows::ProcessMemoryCountersEx2>();
            // SAFETY: `read_with` first passes a zero-initialized `ProcessMemoryCountersEx2` buffer.
            unsafe {
                (*p).cb = cb;
                (*p).working_set_size = 4096;
                (*p).peak_working_set_size = 8192;
                (*p).private_usage = 2048;
                (*p).private_working_set_size = 1024;
            }
            1
        },
        |_, _, _, _| 0,
    );
    assert_eq!(mem_only.resident, Some(4096));
    assert_eq!(mem_only.resident_peak, Some(8192));
    assert_eq!(mem_only.private_commit, Some(2048));
    assert_eq!(mem_only.anonymous_resident, Some(1024));
    assert_eq!(mem_only.cpu_time, None);
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn assert_proc_status_memory(u: Usage) {
    #[cfg(target_os = "linux")]
    {
        let resident = u.resident.unwrap();
        let peak = u.resident_peak.unwrap();
        assert!(resident > 0, "{u:?}");
        assert!(peak >= resident, "{u:?}");
        assert!(u.anonymous_resident.is_some(), "{u:?}");
    }
    #[cfg(target_os = "android")]
    {
        // Restricted Android SELinux policies or kernels may deny `/proc/self/status` or omit
        // `RssAnon`; validate invariants whenever counters are reported.
        if let Some(resident) = u.resident {
            assert!(resident > 0, "{u:?}");
            if let Some(peak) = u.resident_peak {
                assert!(peak >= resident, "{u:?}");
            }
        }
        if let Some(peak) = u.resident_peak {
            assert!(peak > 0, "{u:?}");
        }
    }
    assert_eq!(u.footprint, None);
    assert_eq!(u.footprint_peak, None);
    assert_eq!(u.private_commit, None);
    assert_eq!(u.fds, None);
}

#[cfg(any(target_os = "linux", target_os = "android"))]
#[test]
fn memory_usage_reads_linux_proc_status_without_cpu() {
    let allocs_before = alloc::thread_allocations();
    let u = memory_usage();
    assert_eq!(alloc::thread_allocations(), allocs_before);
    assert_proc_status_memory(u);
    assert_eq!(u.cpu_time, None);
}

#[cfg(any(target_os = "linux", target_os = "android"))]
#[test]
fn usage_reads_linux_proc_status_counters() {
    let u = usage();
    assert_proc_status_memory(u);
    #[cfg(target_os = "linux")]
    assert_cpu_time_advances(u.cpu_time.unwrap());
    #[cfg(target_os = "android")]
    if let Some(cpu_before) = u.cpu_time {
        assert_cpu_time_advances(cpu_before);
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
#[test]
#[allow(unsafe_code)]
fn linux_failed_getrusage_never_reads_output() {
    let failed = usage::linux::read_cpu_time_with(|ptr| {
        // SAFETY: `read_cpu_time_with` passes a valid writable `libc::rusage` buffer.
        unsafe {
            (*ptr).ru_utime.tv_sec = 5;
            (*ptr).ru_stime.tv_sec = 7;
        }
        -1
    });
    assert_eq!(failed, None);

    let ok = usage::linux::read_cpu_time_with(|ptr| {
        // SAFETY: `read_cpu_time_with` passes a valid writable `libc::rusage` buffer.
        unsafe {
            (*ptr).ru_utime.tv_sec = 1;
            (*ptr).ru_utime.tv_usec = 600_000;
            (*ptr).ru_stime.tv_sec = 2;
            (*ptr).ru_stime.tv_usec = 500_000;
        }
        0
    });
    assert_eq!(ok, Some(Duration::new(4, 100_000_000)));
}

#[cfg(not(any(target_os = "macos", windows, target_os = "linux", target_os = "android")))]
#[test]
fn usage_is_unknown_on_unsupported_platforms() {
    assert_eq!(usage(), Usage::default());
    assert_eq!(memory_usage(), Usage::default());
}

#[test]
fn linux_proc_status_parser_handles_edge_cases() {
    use std::io::Cursor;

    // Normal, reordered, non-UTF-8 Name, Threads/FDSize ignored, oversized unrelated line skipped.
    let mut input = Vec::new();
    input.extend_from_slice(b"Name:\tbad\xff\xfeutf8\n");
    input.extend_from_slice(b"FDSize:\t256\n");
    input.extend_from_slice(b"Threads:\t12\n");
    input.extend_from_slice(b"RssAnon:\t   0 kB\n");
    input.extend_from_slice(b"Oversized:");
    input.resize(input.len() + 600, b'x');
    input.push(b'\n');
    input.extend_from_slice(b"VmHWM:\t 2048 kB\n");
    input.extend_from_slice(b"VmRSS:\t 1024 kB\r\n");

    let u = usage::linux::parse_proc_status_reader(Cursor::new(input));
    assert_eq!(u.resident, Some(1024 * 1024));
    assert_eq!(u.resident_peak, Some(2048 * 1024));
    assert_eq!(u.anonymous_resident, Some(0));
    assert_eq!(u.footprint, None);
    assert_eq!(u.footprint_peak, None);
    assert_eq!(u.private_commit, None);
    assert_eq!(u.fds, None);
    assert_eq!(u.cpu_time, None);

    // Wrong units, overflow, and independent failures leave other fields intact.
    let mixed = b"VmRSS:\t100 MB\nVmHWM:\t18014398509481984 kB\nRssAnon:\t64 kB\n";
    let u = usage::linux::parse_proc_status_reader(Cursor::new(mixed));
    assert_eq!(u.resident, None);
    assert_eq!(u.resident_peak, None);
    assert_eq!(u.anonymous_resident, Some(64 * 1024));

    // Missing whitespace before unit or trailing tokens are rejected.
    let bad_units = b"VmRSS:\t100kB\nVmHWM:\t100 kB extra\nRssAnon:\t\n";
    let u = usage::linux::parse_proc_status_reader(Cursor::new(bad_units));
    assert_eq!(u, Usage::default());

    // Unterminated final line is rejected while earlier complete lines succeed.
    let truncated = b"VmHWM:\t512 kB\nVmRSS:\t128 kB";
    let u = usage::linux::parse_proc_status_reader(Cursor::new(truncated));
    assert_eq!(u.resident_peak, Some(512 * 1024));
    assert_eq!(u.resident, None);

    // I/O read failure returns all-None.
    struct FailingReader;
    impl std::io::Read for FailingReader {
        fn read(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
            Err(std::io::Error::other("read failed"))
        }
    }
    assert_eq!(usage::linux::parse_proc_status_reader(FailingReader), Usage::default());
}

#[test]
fn linux_and_android_proc_status_fallback_and_failure_isolation() {
    use std::io::{Cursor, Error, ErrorKind, Read};

    // Android /proc/self/status with extra kernel fields and optional RssAnon omitted.
    let android_status = concat!(
        "Name:\tcom.example.rune\n",
        "CoreDumping:\t0\n",
        "THP_enabled:\t0\n",
        "untag_mask:\t0xffffffffffffffff\n",
        "VmHWM:\t  184320 kB\n",
        "VmRSS:\t  143360 kB\n",
        "RssFile:\t   61440 kB\n",
    );
    let u = usage::linux::parse_proc_status_reader(Cursor::new(android_status.as_bytes()));
    assert_eq!(u.resident, Some(143_360 * 1024));
    assert_eq!(u.resident_peak, Some(184_320 * 1024));
    assert_eq!(u.anonymous_resident, None);

    // EINTR during read is retried cleanly without losing bytes.
    struct InterruptedOnce<'a> {
        interrupted: bool,
        inner: Cursor<&'a [u8]>,
    }
    impl Read for InterruptedOnce<'_> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if !self.interrupted {
                self.interrupted = true;
                return Err(Error::from(ErrorKind::Interrupted));
            }
            self.inner.read(buf)
        }
    }
    let retried = usage::linux::parse_proc_status_reader(InterruptedOnce {
        interrupted: false,
        inner: Cursor::new(b"VmRSS:\t4096 kB\nRssAnon:\t1024 kB\n".as_slice()),
    });
    assert_eq!(retried.resident, Some(4096 * 1024));
    assert_eq!(retried.anonymous_resident, Some(1024 * 1024));

    // SELinux EACCES on open or read degrades to Usage::default() without panicking.
    let denied_open = usage::linux::memory_usage_with(|| -> std::io::Result<Cursor<&[u8]>> {
        Err(Error::from(ErrorKind::PermissionDenied))
    });
    assert_eq!(denied_open, Usage::default());

    struct DeniedReader;
    impl Read for DeniedReader {
        fn read(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
            Err(Error::from(ErrorKind::PermissionDenied))
        }
    }
    assert_eq!(usage::linux::parse_proc_status_reader(DeniedReader), Usage::default());

    // Failure isolation: EACCES on /proc/self/status preserves cpu_time; failed getrusage preserves memory.
    let cpu_only = usage::linux::usage_with(
        || -> std::io::Result<Cursor<&[u8]>> { Err(Error::from(ErrorKind::PermissionDenied)) },
        || Some(Duration::from_secs(2)),
    );
    assert_eq!(cpu_only.resident, None);
    assert_eq!(cpu_only.resident_peak, None);
    assert_eq!(cpu_only.anonymous_resident, None);
    assert_eq!(cpu_only.cpu_time, Some(Duration::from_secs(2)));

    let mem_only = usage::linux::usage_with(
        || Ok(Cursor::new(b"VmRSS:\t2048 kB\nVmHWM:\t4096 kB\nRssAnon:\t1024 kB\n")),
        || None,
    );
    assert_eq!(mem_only.resident, Some(2048 * 1024));
    assert_eq!(mem_only.resident_peak, Some(4096 * 1024));
    assert_eq!(mem_only.anonymous_resident, Some(1024 * 1024));
    assert_eq!(mem_only.cpu_time, None);
}

#[test]
#[allow(unsafe_code)]
fn thread_traffic_and_live_bytes_do_not_allocate_or_reset() {
    use std::alloc::{GlobalAlloc, Layout};
    let allocator = alloc::Counting::system();
    // Ensure Counting has served at least one request.
    drop(std::hint::black_box(vec![1u8; 32]));

    let a = alloc::thread_traffic().unwrap();
    let b = alloc::thread_traffic().unwrap();
    let live = alloc::live_bytes().unwrap();
    let c = alloc::thread_traffic().unwrap();
    assert_eq!(a, b);
    assert_eq!(b, c);
    assert!(live >= 0);

    // SAFETY: valid layouts, checked allocations, each freed once with its layout.
    unsafe {
        let layout = Layout::from_size_align(64, 8).unwrap();
        let p = allocator.alloc(layout);
        assert!(!p.is_null());
        let p = allocator.realloc(p, layout, 192);
        assert!(!p.is_null());
        allocator.dealloc(p, Layout::from_size_align(192, 8).unwrap());
    }
    let d = alloc::thread_traffic().unwrap();
    let delta = d.delta_since(c);
    assert_eq!(delta.requests, 2);
    assert_eq!(delta.alloc_bytes(), 256);
    assert_eq!(delta.dealloc_bytes, 256);
    assert_eq!(delta.net_bytes(), 0);
}

#[test]
fn gauges_const_is_256_and_thread_traffic_separates_retained_from_temporary_allocs() {
    assert_eq!(GAUGES, 256);
    // Ensure Counting has served at least one request.
    drop(std::hint::black_box(vec![1u8; 32]));

    // Temporary Vec allocated and dropped in the same scope: positive gross & dealloc, 0 net.
    let t0 = alloc::thread_traffic().unwrap();
    let d0 = alloc::thread_dealloc_bytes().unwrap();
    {
        let tmp: Vec<u8> = Vec::with_capacity(4_096);
        std::hint::black_box(&tmp);
    }
    let t1 = alloc::thread_traffic().unwrap();
    let d1 = alloc::thread_dealloc_bytes().unwrap();
    let tmp_delta = t1.delta_since(t0);
    assert_eq!(tmp_delta.alloc_bytes(), 4_096);
    assert_eq!(tmp_delta.dealloc_bytes, 4_096);
    assert_eq!(d1.wrapping_sub(d0), 4_096);
    assert_eq!(tmp_delta.net_bytes(), 0);

    // Retained Vec kept alive across measurement boundary: +8 KiB net.
    let kept: Vec<u8> = Vec::with_capacity(8_192);
    std::hint::black_box(&kept);
    let t2 = alloc::thread_traffic().unwrap();
    let kept_delta = t2.delta_since(t1);
    assert_eq!(kept_delta.alloc_bytes(), 8_192);
    assert_eq!(kept_delta.dealloc_bytes, 0);
    assert_eq!(kept_delta.net_bytes(), 8_192);

    // Dropping the retained Vec records -8 KiB net and brings cumulative net back to 0.
    drop(kept);
    let t3 = alloc::thread_traffic().unwrap();
    let free_delta = t3.delta_since(t2);
    assert_eq!(free_delta.alloc_bytes(), 0);
    assert_eq!(free_delta.dealloc_bytes, 8_192);
    assert_eq!(free_delta.net_bytes(), -8_192);
    assert_eq!(t3.delta_since(t1).net_bytes(), 0);
}

fn at(footprint: u64, cpu_s: f64) -> Snapshot {
    Snapshot {
        footprint,
        footprint_peak: footprint,
        cpu_s,
        threads: vec![Thread { id: 1, name: "main".into(), cpu_s: 1.0 }],
        ..Default::default()
    }
}

fn lines(events: &[Event]) -> String {
    events.iter().map(|e| e.line.as_str()).collect::<Vec<_>>().join("\n")
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn thread_cpu_s() -> f64 {
    let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: fills `t`.
    unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut t) };
    t.tv_sec as f64 + t.tv_nsec as f64 / 1e9
}

#[cfg(target_os = "macos")]
#[test]
fn reads_this_process() {
    let s = snapshot().unwrap();
    assert!(s.footprint > 0 && peak_keeps_up(s.footprint, s.footprint_peak), "{s:?}");
    assert!(!s.threads.is_empty());
    assert_eq!(s.pid, std::process::id() as i32);
    // stdin, stdout and stderr at least.
    assert!(s.fds >= 3, "{s:?}");
    let opened: Vec<_> = (0..8).map(|_| std::fs::File::open("Cargo.toml").unwrap()).collect();
    assert!(snapshot().unwrap().fds >= s.fds + 4, "{s:?}");
    drop(opened);
    // A thread that burns CPU and exits still counts.
    let before = snapshot().unwrap();
    const BURNER: &str = "procwatch-exited-cpu";
    let id = std::thread::Builder::new()
        .name(BURNER.into())
        .spawn(|| {
            // Spin on the thread's own CPU clock: on a loaded machine 300 ms of wall time
            // can be well under 200 ms of CPU.
            let t = now();
            let mut x = 0u64;
            while thread_cpu_s() < 0.3 && t.elapsed() < Duration::from_secs(10) {
                x = std::hint::black_box(x.wrapping_add(1));
            }
            let me = snapshot().unwrap();
            me.threads.iter().find(|t| t.name == BURNER).map(|t| t.id).unwrap_or_else(|| panic!("{me:?}"))
        })
        .unwrap()
        .join()
        .unwrap();
    // `join` returns once the thread is done in user space; the kernel drops it from
    // the task's thread list, and folds its CPU time into the exited total, a moment
    // later. Until then its time still counts as a live thread's.
    let t = now();
    let after = loop {
        let s = snapshot().unwrap();
        if !s.threads.iter().any(|t| t.id == id) || t.elapsed() > Duration::from_secs(5) {
            break s;
        }
        std::thread::sleep(Duration::from_millis(1));
    };
    assert!(after.exited_cpu_s() - before.exited_cpu_s() > 0.2, "{before:?} {after:?}");
}

#[test]
fn json_parses_and_subtracts_heap_and_gauges() {
    let s = Snapshot {
        pid: 7,
        footprint: 1000,
        threads: vec![Thread { id: 1, name: "a\"b\\c\n".into(), cpu_s: 0.5 }],
        heap: Some(alloc::Heap { live: 300, tags: vec![("untagged", 300)], ..Default::default() }),
        gauges: vec![("video.frames", 200), ("gpu.textures", 100)],
        ..Default::default()
    };
    assert_eq!(s.unaccounted(), Some(400));
    let v = rune_json::parse_owned(&s.to_json()).unwrap();
    assert_eq!(v.get("pid").and_then(rune_json::Value::as_i64), Some(7));
    assert_eq!(
        v.get("threads")
            .and_then(|t| t.index(0))
            .and_then(|t| t.get("name"))
            .and_then(rune_json::Value::as_str),
        Some("abc")
    );
    assert_eq!(
        v.get("heap")
            .and_then(|h| h.get("tags"))
            .and_then(|t| t.get("untagged"))
            .and_then(rune_json::Value::as_i64),
        Some(300)
    );
    assert_eq!(
        v.get("gauges")
            .and_then(|g| g.get("video.frames"))
            .and_then(rune_json::Value::as_i64),
        Some(200)
    );
    assert_eq!(v.get("unaccounted").and_then(rune_json::Value::as_i64), Some(400));
    // Without the counting allocator there's no honest unaccounted figure.
    let bare = Snapshot { heap: None, ..s };
    assert_eq!(bare.unaccounted(), None);
    let v = rune_json::parse_owned(&bare.to_json()).unwrap();
    assert!(v.get("unaccounted").is_none() && v.get("heap").is_none());
}

#[test]
fn unaccounted_subtracts_only_external_gauges_not_heap_gauges() {
    static EXT: Gauge = Gauge::new("test.unaccounted.external");
    static HEAP: Gauge = Gauge::heap("test.unaccounted.heap_cache");
    assert_eq!(EXT.kind(), GaugeKind::External);
    assert_eq!(HEAP.kind(), GaugeKind::Heap);
    if !gauges_enabled() {
        return;
    }
    let _ext = EXT.track(200);
    let _heap = HEAP.track(150);
    // Both appear in gauges(); only External appears in external_gauges().
    let all = gauges();
    assert!(all.contains(&("test.unaccounted.external", 200)));
    assert!(all.contains(&("test.unaccounted.heap_cache", 150)));
    let ext_only = external_gauges();
    assert!(ext_only.contains(&("test.unaccounted.external", 200)));
    assert!(!ext_only.iter().any(|(n, _)| *n == "test.unaccounted.heap_cache"));

    let s = Snapshot {
        footprint: 1000,
        heap: Some(alloc::Heap { live: 300, ..Default::default() }),
        gauges: vec![("test.unaccounted.external", 200), ("test.unaccounted.heap_cache", 150)],
        ..Default::default()
    };
    // 1000 - 300 (heap.live) - 200 (external) = 500; heap_cache (150) is NOT double-subtracted.
    assert_eq!(s.unaccounted(), Some(500));
}

#[test]
fn warnings_name_where_the_memory_is() {
    let mut w = Watcher::new(Config { report: None, ..Config::release("t") });
    let s = Snapshot {
        footprint: 2 << 30,
        heap: Some(alloc::Heap { live: 100 << 20, ..Default::default() }),
        gauges: vec![("video.frames", 300 << 20)],
        ..at(2 << 30, 0.0)
    };
    let events = w.observe(now(), &s);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].kind, Kind::Footprint);
    assert!(events[0].line.contains("heap 100 MB live") && events[0].line.ends_with("; video.frames 300 MB; unaccounted 1.6 GB"), "{}", events[0].line);
}

#[test]
fn warns_on_size_growth_and_cpu_once_per_window() {
    let mut w = Watcher::new(Config { report: None, ..Config::release("t") });
    let t0 = now();
    let mut events = Vec::new();
    for i in 0..=12u64 {
        // 100 MB every 10 s, and a full core.
        events.extend(w.observe(t0 + Duration::from_secs(i * 10), &at((50 + 100 * i) << 20, i as f64 * 10.0)));
    }
    let joined = lines(&events);
    assert!(joined.contains("footprint grew"), "{joined}");
    assert!(joined.contains("% CPU over 60s: exited threads 100%"), "{joined}");
    assert!(joined.contains("warning: footprint 1.0 GB") || joined.contains("warning: footprint 1.1 GB"), "{joined}");
    assert_eq!(events.iter().filter(|e| e.kind == Kind::Growth).count(), 2, "{joined}");
    assert!(events.iter().all(Event::is_warning));
    // Flat and idle: nothing.
    let mut w = Watcher::new(Config { report: None, ..Config::release("t") });
    for i in 0..=12u64 {
        assert!(w.observe(t0 + Duration::from_secs(i * 10), &at(50 << 20, 1.0)).is_empty());
    }
}

#[test]
fn a_gate_passes_once_per_window() {
    let (mut g, t0, window) = (Gate::default(), now(), Duration::from_secs(60));
    assert!(g.pass(t0, window), "the first goes out at once");
    assert!(!g.pass(t0 + Duration::from_secs(59), window));
    assert!(g.pass(t0 + Duration::from_secs(60), window));
    assert!(!g.pass(t0 + Duration::from_secs(61), window), "a window from the last one that went out");
}

#[test]
fn reports_once_per_period() {
    let mut w = Watcher::new(Config { report: Some(Duration::from_secs(30)), ..Config::release("t") });
    let t0 = now();
    let reported: Vec<u64> = (0..=9u64)
        .filter(|i| w.observe(t0 + Duration::from_secs(i * 10), &at(50 << 20, 1.0)).iter().any(|e| e.kind == Kind::Report))
        .collect();
    assert_eq!(reported, [0, 3, 6, 9]);
}

#[test]
fn late_samples_still_fill_the_window() {
    // Sleeps that run 10 ms long leave no sample exactly 60 s back.
    let mut w = Watcher::new(Config { report: None, ..Config::release("t") });
    let t0 = now();
    let mut events = Vec::new();
    for i in 0..=12u32 {
        let t = Duration::from_millis(10_010) * i;
        events.extend(w.observe(t0 + t, &at(50 << 20, t.as_secs_f64())));
    }
    assert_eq!(events.iter().filter(|e| e.kind == Kind::Cpu).count(), 2, "{}", lines(&events));
}

#[test]
fn an_exited_thread_counts_only_its_last_stretch() {
    let thread = |id, name: &str, cpu_s| Thread { id, name: name.into(), cpu_s };
    let old = Snapshot { cpu_s: 101.0, threads: vec![thread(1, "main", 1.0), thread(2, "worker", 100.0)], ..Default::default() };
    // The worker ran 6 more seconds and exited; main ran 54.
    let new = Snapshot { cpu_s: 161.0, threads: vec![thread(1, "main", 55.0)], ..Default::default() };
    assert_eq!(busiest(&old, &new, 60.0), "main 90%, exited threads 10%");
}

#[test]
fn sharded_counters_reconcile_across_threads_tags_and_wraparound() {
    use std::sync::mpsc;

    // 1. Cross-thread producer/consumer: allocate on tagged producer, free on untagged consumer.
    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    let producer = std::thread::spawn(move || {
        alloc::tag_thread("pw-shard-prod");
        let v = std::hint::black_box(vec![7u8; 512 << 10]);
        tx.send(v).unwrap();
    });
    let received = rx.recv().unwrap();
    producer.join().unwrap();
    let h_mid = alloc::heap().unwrap();
    assert!(h_mid.peak >= h_mid.live, "peak {} < live {}", h_mid.peak, h_mid.live);
    assert!(h_mid.largest >= (512 << 10));
    let prod_mid = h_mid.tags.iter().find(|(n, _)| *n == "pw-shard-prod").map_or(0, |&(_, v)| v);
    assert!(prod_mid >= (512 << 10), "expected producer tag net >= 512 KiB, got {prod_mid}");
    drop(received);

    // 2. Spawn >64 threads to exercise shard-index wraparound and exact per-thread traffic.
    let allocs0 = alloc::heap().unwrap().allocations;
    let handles: Vec<_> = (0..72)
        .map(|_| {
            std::thread::spawn(|| {
                let before = alloc::thread_traffic().unwrap();
                for _ in 0..32 {
                    let mut v = Vec::<u8>::with_capacity(64);
                    v.reserve(192);
                    v.shrink_to(32);
                    std::hint::black_box(&v);
                }
                alloc::thread_traffic().unwrap().delta_since(before)
            })
        })
        .collect();
    for h in handles {
        let d = h.join().unwrap();
        assert_eq!(d.net_bytes(), 0);
        assert!(d.requests >= 64);
    }
    let allocs1 = alloc::heap().unwrap().allocations;
    assert!(allocs1.wrapping_sub(allocs0) >= 72 * 64);
}
