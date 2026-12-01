//! Process memory sampling for the benchmark's paired memory and handover samples.

use std::time::Duration;

use rune::render::Gpu;
use rune::render::cpu_boot::CpuPainter;

use crate::benches::{cpu_render_runtime, gpu_render_runtime, new_gpu_renderer, new_runtime};
use crate::scenes::{HandoverTrigger, ShellState, shell_view};
use crate::{HEIGHT, WIDTH, painter_threads};

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct MemSample {
    /// Windows: `PrivateUsage`; macOS: `ri_phys_footprint`; Linux: `VmRSS`.
    pub(crate) private_mib: f64,
    /// Windows: `WorkingSetSize`; macOS: `ri_resident_size`; Linux: `VmRSS`.
    pub(crate) rss_mib: f64,
    /// Windows: `PeakWorkingSetSize`; macOS: `ri_lifetime_max_phys_footprint`; Linux: `VmHWM`.
    pub(crate) peak_mib: f64,
}

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
pub(crate) fn sample_memory() -> MemSample {
    const MIB: f64 = 1024.0 * 1024.0;
    #[repr(C)]
    #[derive(Default)]
    struct ProcessMemoryCountersEx {
        cb: u32,
        page_fault_count: u32,
        peak_working_set_size: usize,
        working_set_size: usize,
        quota_peak_paged_pool_usage: usize,
        quota_paged_pool_usage: usize,
        quota_peak_non_paged_pool_usage: usize,
        quota_non_paged_pool_usage: usize,
        pagefile_usage: usize,
        peak_pagefile_usage: usize,
        private_usage: usize,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> *mut core::ffi::c_void;
        fn K32GetProcessMemoryInfo(
            process: *mut core::ffi::c_void,
            counters: *mut ProcessMemoryCountersEx,
            cb: u32,
        ) -> i32;
    }
    let mut counters = ProcessMemoryCountersEx {
        cb: std::mem::size_of::<ProcessMemoryCountersEx>() as u32,
        ..Default::default()
    };
    // SAFETY: `GetCurrentProcess` returns the current process pseudo-handle and `counters`
    // is sized to `ProcessMemoryCountersEx`.
    let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &raw mut counters, counters.cb) };
    if ok == 0 { return MemSample::default(); }
    MemSample {
        private_mib: counters.private_usage as f64 / MIB,
        rss_mib: counters.working_set_size as f64 / MIB,
        peak_mib: counters.peak_working_set_size as f64 / MIB,
    }
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
pub(crate) fn sample_memory() -> MemSample {
    const MIB: f64 = 1024.0 * 1024.0;
    let mut info = std::mem::MaybeUninit::<libc::rusage_info_v4>::zeroed();
    // SAFETY: `info` is sized for `RUSAGE_INFO_V4` and read only when `proc_pid_rusage` returns 0.
    let ok = unsafe { libc::proc_pid_rusage(libc::getpid(), libc::RUSAGE_INFO_V4, info.as_mut_ptr().cast()) };
    if ok != 0 { return MemSample::default(); }
    // SAFETY: `proc_pid_rusage` succeeded and initialized `info`.
    let info = unsafe { info.assume_init() };
    MemSample {
        private_mib: info.ri_phys_footprint as f64 / MIB,
        rss_mib: info.ri_resident_size as f64 / MIB,
        peak_mib: info.ri_lifetime_max_phys_footprint as f64 / MIB,
    }
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
pub(crate) fn sample_memory() -> MemSample {
    let Ok(status) = std::fs::read_to_string("/proc/self/status") else { return MemSample::default(); };
    let kib = |key: &str| -> f64 {
        status.lines().find_map(|line| line.strip_prefix(key))
            .and_then(|rest| rest.split_whitespace().next())
            .and_then(|v| v.parse::<f64>().ok()).unwrap_or(0.0) / 1024.0
    };
    let rss = kib("VmRSS:");
    MemSample { private_mib: rss, rss_mib: rss, peak_mib: kib("VmHWM:") }
}

pub(crate) fn run_memory_sample(mode: &str) {
    if mode == "cpu" {
        let mut rt = new_runtime(ShellState { hovered: 0, trigger: HandoverTrigger::None }, shell_view, true);
        let mut painter = CpuPainter::new(painter_threads());
        let mut pixels = vec![0u8; (WIDTH * HEIGHT * 4) as usize];
        for i in 0..30usize {
            rt.update(|s, _| s.hovered = i % 16);
            rt.frame(1.0 / 60.0);
            let _ = cpu_render_runtime(&mut painter, &mut pixels, &mut rt);
        }
        std::thread::sleep(Duration::from_millis(50));
        let mem = sample_memory();
        std::hint::black_box(&pixels);
        println!("MEM mode=cpu|priv={:.3}|rss={:.3}|peak={:.3}", mem.private_mib, mem.rss_mib, mem.peak_mib);
    } else {
        let gpu = Gpu::headless();
        let (mut renderer, target) = new_gpu_renderer(&gpu);
        let mut rt = new_runtime(ShellState { hovered: 0, trigger: HandoverTrigger::None }, shell_view, false);
        for i in 0..30usize {
            rt.update(|s, _| s.hovered = i % 16);
            rt.frame(1.0 / 60.0);
            gpu_render_runtime(&gpu, &mut renderer, &target, &mut rt);
        }
        std::thread::sleep(Duration::from_millis(50));
        let mem = sample_memory();
        std::hint::black_box(&target);
        println!("MEM mode=gpu|priv={:.3}|rss={:.3}|peak={:.3}", mem.private_mib, mem.rss_mib, mem.peak_mib);
    }
}

