//! Windows process memory and CPU time counters via `K32GetProcessMemoryInfo` and `GetProcessTimes`.

#![allow(unsafe_code)]

use std::ffi::c_void;
use std::mem::{MaybeUninit, size_of};
use std::time::Duration;

use super::Usage;

/// Win32 `PROCESS_MEMORY_COUNTERS_EX` (`psapi.h`).
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct ProcessMemoryCountersEx {
    pub cb: u32,
    pub page_fault_count: u32,
    pub peak_working_set_size: usize,
    pub working_set_size: usize,
    pub quota_peak_paged_pool_usage: usize,
    pub quota_paged_pool_usage: usize,
    pub quota_peak_non_paged_pool_usage: usize,
    pub quota_non_paged_pool_usage: usize,
    pub pagefile_usage: usize,
    pub peak_pagefile_usage: usize,
    pub private_usage: usize,
}

#[cfg(target_pointer_width = "32")]
const _: () = assert!(size_of::<ProcessMemoryCountersEx>() == 44);
#[cfg(target_pointer_width = "64")]
const _: () = assert!(size_of::<ProcessMemoryCountersEx>() == 80);

/// Win32 `FILETIME` (`minwindef.h`): 100-nanosecond intervals split into low and high 32-bit halves.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct FileTime {
    pub dw_low_date_time: u32,
    pub dw_high_date_time: u32,
}

const _: () = assert!(size_of::<FileTime>() == 8);

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentProcess() -> *mut c_void;
    fn K32GetProcessMemoryInfo(
        process: *mut c_void,
        ppsmem_counters: *mut ProcessMemoryCountersEx,
        cb: u32,
    ) -> i32;
    fn GetProcessTimes(
        process: *mut c_void,
        creation_time: *mut FileTime,
        exit_time: *mut FileTime,
        kernel_time: *mut FileTime,
        user_time: *mut FileTime,
    ) -> i32;
}

pub(crate) fn usage() -> Usage {
    read_usage_with(
        |ptr, cb| {
            // SAFETY: `GetCurrentProcess` returns a pseudo-handle that must not be closed.
            // `ptr` points to a valid `ProcessMemoryCountersEx` buffer of `cb` bytes.
            unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), ptr, cb) }
        },
        |creation, exit, kernel, user| {
            // SAFETY: `GetCurrentProcess` returns a pseudo-handle that must not be closed.
            // All four output pointers refer to valid writable `FileTime` buffers.
            unsafe { GetProcessTimes(GetCurrentProcess(), creation, exit, kernel, user) }
        },
    )
}

pub(crate) fn read_usage_with(
    mem_call: impl FnOnce(*mut ProcessMemoryCountersEx, u32) -> i32,
    time_call: impl FnOnce(*mut FileTime, *mut FileTime, *mut FileTime, *mut FileTime) -> i32,
) -> Usage {
    let mut out = read_with(mem_call);
    out.cpu_time = read_cpu_time_with(time_call);
    out
}

pub(crate) fn read_with(
    call: impl FnOnce(*mut ProcessMemoryCountersEx, u32) -> i32,
) -> Usage {
    let cb = size_of::<ProcessMemoryCountersEx>() as u32;
    let mut raw = MaybeUninit::<ProcessMemoryCountersEx>::zeroed();
    // SAFETY: `cb` is at offset 0 of `ProcessMemoryCountersEx` and initialized before the FFI call.
    unsafe {
        (*raw.as_mut_ptr()).cb = cb;
    }
    if call(raw.as_mut_ptr(), cb) == 0 {
        return Usage::default();
    }
    // SAFETY: the buffer was zero-initialized before the call and `call` reported success.
    let counters = unsafe { raw.assume_init() };
    Usage {
        resident: Some(counters.working_set_size as u64),
        resident_peak: Some(counters.peak_working_set_size as u64),
        private_commit: (counters.cb >= cb).then_some(counters.private_usage as u64),
        ..Usage::default()
    }
}

pub(crate) fn read_cpu_time_with(
    call: impl FnOnce(*mut FileTime, *mut FileTime, *mut FileTime, *mut FileTime) -> i32,
) -> Option<Duration> {
    let mut creation = MaybeUninit::<FileTime>::zeroed();
    let mut exit = MaybeUninit::<FileTime>::zeroed();
    let mut kernel = MaybeUninit::<FileTime>::zeroed();
    let mut user = MaybeUninit::<FileTime>::zeroed();
    if call(
        creation.as_mut_ptr(),
        exit.as_mut_ptr(),
        kernel.as_mut_ptr(),
        user.as_mut_ptr(),
    ) == 0
    {
        return None;
    }
    // SAFETY: `kernel` and `user` were zero-initialized before the call and `call` reported success.
    let (kernel, user) = unsafe { (kernel.assume_init(), user.assume_init()) };
    duration_from_filetimes(kernel, user)
}

pub(crate) fn duration_from_filetimes(kernel: FileTime, user: FileTime) -> Option<Duration> {
    const TICKS_PER_SEC: u128 = 10_000_000;
    let kernel_ticks =
        (u64::from(kernel.dw_high_date_time) << 32) | u64::from(kernel.dw_low_date_time);
    let user_ticks = (u64::from(user.dw_high_date_time) << 32) | u64::from(user.dw_low_date_time);
    let total_ticks = u128::from(kernel_ticks) + u128::from(user_ticks);
    let secs = u64::try_from(total_ticks / TICKS_PER_SEC).ok()?;
    let subsec_nanos = ((total_ticks % TICKS_PER_SEC) * 100) as u32;
    Some(Duration::new(secs, subsec_nanos))
}