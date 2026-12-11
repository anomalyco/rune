//! The Win32 side of the sampler: stack capture, its tables' memory, the dumper thread, and the
//! process's modules and NT heaps.

#![allow(unsafe_code)]

use std::ffi::c_void;
use std::sync::atomic::Ordering::{Acquire, Relaxed};

use super::{INTERVAL, SAMPLER, collect_live_sites, run_sections};

#[link(name = "kernel32")]
unsafe extern "system" {
    fn RtlCaptureStackBackTrace(skip: u32, count: u32, frames: *mut *mut c_void, hash: *mut u32) -> u16;
    fn VirtualAlloc(addr: *mut c_void, size: usize, kind: u32, protect: u32) -> *mut c_void;
    fn VirtualFree(addr: *mut c_void, size: usize, kind: u32) -> i32;
    fn CreateThread(attrs: *mut c_void, stack: usize, start: unsafe extern "system" fn(*mut c_void) -> u32, param: *mut c_void, flags: u32, id: *mut u32) -> *mut c_void;
    fn CloseHandle(h: *mut c_void) -> i32;
    fn CreateEventW(attrs: *mut c_void, manual: i32, initial: i32, name: *const u16) -> *mut c_void;
    fn WaitForSingleObject(h: *mut c_void, ms: u32) -> u32;
    fn GetCurrentProcess() -> *mut c_void;
    fn GetCurrentProcessId() -> u32;
    fn K32EnumProcessModules(p: *mut c_void, mods: *mut *mut c_void, cb: u32, needed: *mut u32) -> i32;
    fn K32GetModuleInformation(p: *mut c_void, m: *mut c_void, info: *mut [usize; 3], cb: u32) -> i32;
    fn K32GetModuleFileNameExW(p: *mut c_void, m: *mut c_void, name: *mut u16, n: u32) -> u32;
    fn GetProcessHeaps(n: u32, heaps: *mut *mut c_void) -> u32;
    fn HeapLock(h: *mut c_void) -> i32;
    fn HeapUnlock(h: *mut c_void) -> i32;
    fn HeapWalk(h: *mut c_void, entry: *mut HeapEntry) -> i32;
}

/// `PROCESS_HEAP_ENTRY`, its union read as the region variant (the larger at either width).
#[repr(C)]
struct HeapEntry {
    data: *mut c_void,
    size: u32,
    overhead: u8,
    region_index: u8,
    flags: u16,
    committed: u32,
    uncommitted: u32,
    first_block: *mut c_void,
    last_block: *mut c_void,
}

const _: () = assert!(size_of::<HeapEntry>() == if usize::BITS == 64 { 40 } else { 28 });
/// `MODULEINFO`: base, image size (the low half of the middle word), entry point.
const _: () = assert!(size_of::<[usize; 3]>() == if usize::BITS == 64 { 24 } else { 12 });

pub(super) struct Win;

impl super::Host for Win {
    fn capture(&self, frames: &mut [usize; super::FRAMES]) -> usize {
        // From the caller of this frame; the symbolizer drops procwatch's and the allocator's own.
        // SAFETY: `frames` has room for `FRAMES` pointers.
        unsafe { RtlCaptureStackBackTrace(1, super::FRAMES as u32, frames.as_mut_ptr().cast(), std::ptr::null_mut()) as usize }
    }

    fn zeroed(&self, size: usize) -> *mut u8 {
        // SAFETY: a fresh committed, zeroed read-write region, or null.
        unsafe { VirtualAlloc(std::ptr::null_mut(), size, 0x3000, 0x04).cast() }
    }

    fn release(&self, region: *mut u8, _size: usize) {
        // SAFETY: a region `zeroed` reserved, released whole (MEM_RELEASE takes size 0).
        unsafe { VirtualFree(region.cast(), 0, 0x8000) };
    }

    fn start_dumper(&self) {
        // A raw thread: `std::thread` would allocate inside the allocator's own call.
        // SAFETY: `dumper` takes no parameter and runs for the life of the process; nothing
        // waits on it, so its handle is closed at once.
        unsafe {
            let thread = CreateThread(std::ptr::null_mut(), 0, dumper, std::ptr::null_mut(), 0, std::ptr::null_mut());
            if !thread.is_null() {
                CloseHandle(thread);
            }
        }
    }
}

/// A heap's regions, the bytes and blocks in use, and blocks of 256 KiB or more (which the
/// heap makes with VirtualAlloc of their own), per heap of the process (the C runtime's, the
/// GPU driver's and the system DLLs' heaps).
///
/// Never allocates through the global allocator between `HeapLock` and `HeapUnlock`: the
/// default process heap is one of the handles walked, so allocating mid-walk would mutate it
/// under `HeapWalk`. `HeapUnlock` runs via `HeapLockGuard` even on unwind.
pub(super) fn nt_heaps() -> Vec<super::NtHeap> {
    let mut heaps = [std::ptr::null_mut(); 256];
    // SAFETY: `heaps` holds `heaps.len()` handle slots, matching the count passed.
    let n = unsafe { GetProcessHeaps(heaps.len() as u32, heaps.as_mut_ptr()) } as usize;
    let n = n.min(heaps.len());
    let mut stack_regions = [(0usize, 0u32, 0u32); super::NT_HEAP_STACK_REGIONS];
    let mut stack_big = [(0usize, 0usize); super::NT_HEAP_STACK_BIG];
    let mut out = Vec::with_capacity(n);
    for &h in &heaps[..n] {
        if h.is_null() {
            continue;
        }
        let summary = super::collect_nt_heap(
            h,
            h as usize,
            &mut stack_regions,
            &mut stack_big,
            |handle, regions, big| {
                let null = std::ptr::null_mut();
                let mut e = HeapEntry { data: null, size: 0, overhead: 0, region_index: 0, flags: 0, committed: 0, uncommitted: 0, first_block: null, last_block: null };
                super::walk_locked_heap(
                    handle,
                    regions,
                    big,
                    |h| {
                        // SAFETY: `h` is a non-null heap handle returned by `GetProcessHeaps`;
                        // paired with `HeapUnlock` via `HeapLockGuard` on exit or unwind.
                        unsafe { HeapLock(h) != 0 }
                    },
                    |h| {
                        // SAFETY: `HeapLockGuard` only calls this after `HeapLock(h)` succeeded.
                        unsafe { HeapUnlock(h); }
                    },
                    |h| {
                        // SAFETY: `h` is locked by `HeapLockGuard`; `e.data` starts null and is
                        // preserved across consecutive `HeapWalk` calls.
                        let ok = unsafe { HeapWalk(h, &mut e) };
                        (ok != 0).then(|| super::HeapWalkEntry {
                            data: e.data as usize,
                            size: e.size as usize,
                            flags: e.flags,
                            committed: e.committed,
                            uncommitted: e.uncommitted,
                        })
                    },
                )
            },
        );
        if let Some(summary) = summary {
            out.push(summary);
        }
    }
    out
}

pub(super) fn modules() -> Vec<(usize, usize, String)> {
    let mut mods = vec![std::ptr::null_mut(); 1024];
    let mut needed = 0u32;
    // SAFETY: the buffer's size in bytes is passed; the pseudo-handle needs no closing.
    let ok = unsafe { K32EnumProcessModules(GetCurrentProcess(), mods.as_mut_ptr(), size_of_val(mods.as_slice()) as u32, &mut needed) };
    if ok == 0 {
        return Vec::new();
    }
    mods.truncate((needed as usize / size_of::<*mut c_void>()).min(mods.len()));
    mods.into_iter()
        .map(|m| {
            let mut info = [0usize; 3];
            let mut name = [0u16; 520];
            // SAFETY: `m` is a module of this process; buffers sized as passed.
            let n = unsafe {
                K32GetModuleInformation(GetCurrentProcess(), m, &mut info, size_of_val(&info) as u32);
                K32GetModuleFileNameExW(GetCurrentProcess(), m, name.as_mut_ptr(), name.len() as u32)
            };
            (info[0], info[1] as u32 as usize, String::from_utf16_lossy(&name[..n as usize]))
        })
        .collect()
}

/// The live sites as text: a `module <base> <size> <path>` line per loaded module, then a
/// `site <live bytes> <live samples> <sampled bytes ever> <frame>...` line per site with live bytes.
fn report() -> String {
    use std::fmt::Write;
    let mut out = String::new();
    writeln!(out, "interval {INTERVAL}").ok();
    writeln!(out, "dropped {}", SAMPLER.dropped.load(Relaxed)).ok();
    writeln!(out, "heap {} {}", super::super::LIVE.load(Relaxed), super::super::PEAK.load(Relaxed)).ok();
    for (base, size, path) in modules() {
        writeln!(out, "module {base:x} {size:x} {path}").ok();
    }
    if !SAMPLER.ready.load(Acquire) { return out; }
    for s in collect_live_sites(&SAMPLER) {
        write!(out, "site {} {} {}", s.live_bytes, s.live_blocks, s.sampled_bytes).ok();
        for f in &s.frames[..s.depth as usize] { write!(out, " {f:x}").ok(); }
        out.push('\n');
    }
    out.push_str("section nt-heaps\n");
    for heap in nt_heaps() {
        writeln!(out, "ntheap {:x} busy {} blocks {}", heap.handle, heap.busy, heap.blocks).ok();
        for (base, committed, uncommitted) in heap.regions {
            writeln!(out, "region {base:x} {committed} {uncommitted}").ok();
        }
        for (at, size) in heap.big {
            writeln!(out, "big {at:x} {size}").ok();
        }
    }
    run_sections(&mut out);
    out
}

unsafe extern "system" fn dumper(_: *mut c_void) -> u32 {
    // A panic must not unwind through this Win32 thread function (`extern "system"`):
    // `run_sections` catches a section's, and anything else ends the dumper, not the process.
    std::panic::catch_unwind(|| super::unsampled(|| {
        #[allow(clippy::disallowed_methods)]
        let Some(dir) = std::env::var_os("PROCWATCH_ALLOC_SITES") else { return };
        // SAFETY: plain Win32 calls.
        let pid = unsafe { GetCurrentProcessId() };
        let name: Vec<u16> = format!("Local\\procwatch-alloc-sites-{pid}").encode_utf16().chain([0]).collect();
        // SAFETY: an auto-reset event named for this process.
        let event = unsafe { CreateEventW(std::ptr::null_mut(), 0, 0, name.as_ptr()) };
        if event.is_null() {
            return;
        }
        for n in 0u64..=u64::MAX {
            // SAFETY: a valid event handle, kept for the life of the process.
            unsafe { WaitForSingleObject(event, u32::MAX) };
            let path = std::path::Path::new(&dir).join(format!("alloc-sites-{pid}-{n}.txt"));
            std::fs::write(path, report()).ok();
        }
    }))
    .ok();
    0
}
