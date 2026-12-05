//! Windows process memory counters via `K32GetProcessMemoryInfo`.

#![allow(unsafe_code)]

use std::ffi::c_void;
use std::mem::{MaybeUninit, size_of};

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

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentProcess() -> *mut c_void;
    fn K32GetProcessMemoryInfo(
        process: *mut c_void,
        ppsmem_counters: *mut ProcessMemoryCountersEx,
        cb: u32,
    ) -> i32;
}

pub(crate) fn usage() -> Usage {
    read_with(|ptr, cb| {
        // SAFETY: `GetCurrentProcess` returns a pseudo-handle that must not be closed.
        // `ptr` points to a valid `ProcessMemoryCountersEx` buffer of `cb` bytes.
        unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), ptr, cb) }
    })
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