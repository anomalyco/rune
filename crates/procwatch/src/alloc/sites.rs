//! Live heap by allocation site, sampled (the `alloc-sites` feature, for measuring builds).
//!
//! [`Counting`](super::Counting) hands every request here. One in every [`INTERVAL`] bytes a
//! thread asks for is sampled (a request of [`INTERVAL`] or more always is): its call stack is
//! captured and the block is remembered until it's freed, so a site's live bytes are its live
//! samples times their weight. Everything sits in fixed tables made on the first sample; nothing
//! here allocates through the global allocator.
//!
//! With `PROCWATCH_ALLOC_SITES=<folder>` in the environment, a thread waits on the event
//! `Local\procwatch-alloc-sites-<pid>`; each time it's set, the live sites are written to
//! `<folder>\alloc-sites-<pid>-<n>.txt` beside the modules loaded, for a symbolizer to name
//! (`harness\perf\memory` in the workspace that measures OpenCode). Windows only; elsewhere the
//! feature records nothing.

#![allow(unsafe_code)]
// The sampler is wired to the allocator on Windows only; elsewhere only its tests drive it.
#![cfg_attr(not(windows), allow(dead_code))]

use std::cell::{Cell, UnsafeCell};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::{Acquire, Relaxed, Release}};

/// One sample per this many bytes asked for.
pub const INTERVAL: usize = 32 << 10;

#[cfg(not(windows))]
pub(super) fn allocated(_ptr: *mut u8, _size: usize) {}

#[cfg(not(windows))]
pub(super) fn freed(_ptr: *mut u8) {}

const FRAMES: usize = 28;
const SITES: usize = 1 << 13;
const LIVE: usize = 1 << 16;
const FILTER_BITS: usize = 1 << 22;
/// Fibonacci hashing's multiplier at this pointer width.
const GOLDEN: usize = if usize::BITS == 64 { 0x9E37_79B9_7F4A_7C15_u64 as usize } else { 0x9E37_79B9 };

#[derive(Clone, Copy)]
struct Site {
    hash: u64,
    frames: [usize; FRAMES],
    depth: u8,
    live_bytes: i64,
    live_blocks: i64,
    sampled_bytes: u64,
}

#[derive(Clone, Copy)]
struct Live {
    /// 0 empty, 1 removed, else the block's address.
    ptr: usize,
    site: u32,
    weight: usize,
}

struct Tables {
    sites: *mut Site,
    live: *mut Live,
    used_sites: usize,
}

/// The calls sampling makes into the system. `zeroed` and `release` run under the sampler's lock
/// and must not allocate; `capture` and `start_dumper` run after it, with the thread marked
/// [`Inside`], so whatever they allocate passes through unsampled.
trait Host {
    fn capture(&self, frames: &mut [usize; FRAMES]) -> usize;
    /// A fresh zeroed read-write region of `size` bytes, or null.
    fn zeroed(&self, size: usize) -> *mut u8;
    /// Gives back a region `zeroed` made.
    fn release(&self, region: *mut u8, size: usize);
    fn start_dumper(&self);
}

/// The sampled blocks and their sites behind a spinlock (`GlobalAlloc` cannot use
/// `std::sync::Mutex`, which may allocate or re-enter the allocator).
struct Sampler {
    lock: AtomicBool,
    ready: AtomicBool,
    tables: UnsafeCell<Tables>,
    /// A bit per address hash: set while some sampled block may hash there, so most frees skip the lock.
    filter: [AtomicU64; FILTER_BITS / 64],
    dropped: AtomicU64,
}

// SAFETY: every access to `tables` is synchronized under `lock`.
unsafe impl Sync for Sampler {}

#[cfg(windows)]
static SAMPLER: Sampler = Sampler::new();

/// Other reports written beside the sites (a GPU allocator's, from the framework that owns it).
///
/// Kept where a dump can read it (Windows) and in tests, which drive the runner on every platform;
/// elsewhere `contribute` keeps nothing, so a report that captures a `wgpu::Device` is not held for
/// the life of a process that never writes a dump. `Send` alone, never `Sync`: a section is only
/// ever run by the dumper's one thread, and a report may hold a value that isn't shared.
#[cfg(any(windows, test))]
type Section = (&'static str, Box<dyn Fn() -> String + Send>);
#[cfg(any(windows, test))]
static SECTIONS: std::sync::Mutex<Vec<Section>> = std::sync::Mutex::new(Vec::new());

#[cfg(any(windows, test))]
fn lock_sections() -> std::sync::MutexGuard<'static, Vec<Section>> {
    SECTIONS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Puts `report` in the table: what `contribute` does where a dump reads it, and how tests add one
/// where nothing dumps.
#[cfg(any(windows, test))]
fn push_section(name: &'static str, report: impl Fn() -> String + Send + 'static) {
    lock_sections().push((name, Box::new(report)));
}

/// Adds `report`'s text to every dump, under `section <name>`: memory this allocator never sees
/// (GPU heaps), named by whoever made it.
#[cfg(windows)]
pub fn contribute(name: &'static str, report: impl Fn() -> String + Send + 'static) {
    push_section(name, report);
}

/// Adds `report`'s text to every dump, under `section <name>`: memory this allocator never sees
/// (GPU heaps), named by whoever made it. Dumps are Windows-only, so this keeps nothing.
#[cfg(not(windows))]
pub fn contribute(_name: &'static str, _report: impl Fn() -> String + Send + 'static) {}

thread_local! {
    static UNTIL: Cell<isize> = const { Cell::new(INTERVAL as isize) };
    static INSIDE: Cell<bool> = const { Cell::new(false) };
}

/// This thread marked as inside the sampler until dropped, unwinding included: what it allocates
/// or frees meanwhile (a stack capture, the dumper's start, a dump) is neither sampled nor waits on
/// a lock the thread may already hold.
struct Inside(());

impl Inside {
    /// `None` when this thread is already inside (the outer mark stays) or its locals are gone.
    fn enter() -> Option<Self> {
        // Not `then_some`: a guard made eagerly and dropped would clear the outer mark.
        let entered = INSIDE.try_with(|i| !i.replace(true)).unwrap_or(false);
        if entered { Some(Inside(())) } else { None }
    }
}

impl Drop for Inside {
    fn drop(&mut self) {
        INSIDE.try_with(|i| i.set(false)).ok();
    }
}

fn inside() -> bool {
    INSIDE.try_with(Cell::get).unwrap_or(true)
}

/// The weight to sample a request of `size` bytes with, when this thread is due a sample.
fn due(size: usize) -> Option<usize> {
    if size >= INTERVAL {
        return Some(size);
    }
    let due = UNTIL
        .try_with(|u| {
            let left = u.get() - size as isize;
            if left > 0 {
                u.set(left);
                false
            } else {
                u.set(left + INTERVAL as isize);
                true
            }
        })
        .ok()?;
    due.then_some(INTERVAL)
}

fn filter_bit(ptr: usize) -> (usize, u64) {
    let h = (ptr >> 4).wrapping_mul(GOLDEN) >> (usize::BITS - FILTER_BITS.trailing_zeros());
    (h / 64, 1 << (h % 64))
}

fn live_slot(ptr: usize) -> usize {
    (ptr >> 4).wrapping_mul(GOLDEN) & (LIVE - 1)
}

fn site_hash(frames: &[usize]) -> u64 {
    frames.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &f| (h ^ f as u64).wrapping_mul(0x100_0000_01b3)) | 1
}

/// The block at `ptr` of `size` bytes was just made.
#[cfg(windows)]
pub(super) fn allocated(ptr: *mut u8, size: usize) {
    SAMPLER.allocated(&os::Win, ptr as usize, size);
}

/// The block at `ptr` is going.
#[cfg(windows)]
pub(super) fn freed(ptr: *mut u8) {
    SAMPLER.freed(ptr as usize);
}

impl Sampler {
    const fn new() -> Self {
        Sampler {
            lock: AtomicBool::new(false),
            ready: AtomicBool::new(false),
            tables: UnsafeCell::new(Tables { sites: std::ptr::null_mut(), live: std::ptr::null_mut(), used_sites: 0 }),
            filter: [const { AtomicU64::new(0) }; FILTER_BITS / 64],
            dropped: AtomicU64::new(0),
        }
    }

    fn lock(&self) {
        while self.lock.compare_exchange_weak(false, true, Acquire, Relaxed).is_err() {
            std::hint::spin_loop();
        }
    }

    fn unlock(&self) {
        self.lock.store(false, Release);
    }

    fn allocated(&self, host: &impl Host, ptr: usize, size: usize) {
        let Some(weight) = due(size) else { return };
        let Some(_inside) = Inside::enter() else { return };
        let mut frames = [0usize; FRAMES];
        let depth = host.capture(&mut frames).min(FRAMES);
        self.lock();
        // SAFETY: under the lock.
        let made = unsafe { self.record(host, ptr, weight, &frames[..depth]) };
        self.unlock();
        // After unlocking: a thread's start allocates, and the lock isn't reentrant.
        if made {
            host.start_dumper();
        }
    }

    fn freed(&self, ptr: usize) {
        let (word, bit) = filter_bit(ptr);
        if self.filter[word].load(Relaxed) & bit == 0 || inside() {
            return;
        }
        self.lock();
        // SAFETY: under the lock.
        unsafe { self.forget(ptr) };
        self.unlock();
    }

    /// Remembers a sample, making the tables on the first. True when this call made them, so the
    /// caller starts the dumper once it has unlocked.
    ///
    /// # Safety
    /// The caller holds the lock.
    unsafe fn record(&self, host: &impl Host, ptr: usize, weight: usize, frames: &[usize]) -> bool {
        // SAFETY: the caller holds the lock; `tables` is only reached under it.
        let t = unsafe { &mut *self.tables.get() };
        let made = t.sites.is_null();
        if made {
            let sites_size = SITES * size_of::<Site>();
            let sites = host.zeroed(sites_size);
            if sites.is_null() {
                return false;
            }
            let live = host.zeroed(LIVE * size_of::<Live>());
            if live.is_null() {
                host.release(sites, sites_size);
                return false;
            }
            (t.sites, t.live) = (sites.cast(), live.cast());
            self.ready.store(true, Release);
        }
        self.insert(t, ptr, weight, frames);
        made
    }

    fn insert(&self, t: &mut Tables, ptr: usize, weight: usize, frames: &[usize]) {
        let hash = site_hash(frames);
        let mut i = hash as usize & (SITES - 1);
        let site = loop {
            // SAFETY: `i < SITES`, inside the table `record` made.
            let s = unsafe { &mut *t.sites.add(i) };
            if s.hash == hash {
                break i;
            }
            if s.hash == 0 {
                if t.used_sites * 4 > SITES * 3 {
                    self.dropped.fetch_add(1, Relaxed);
                    return;
                }
                t.used_sites += 1;
                s.hash = hash;
                s.depth = frames.len() as u8;
                s.frames[..frames.len()].copy_from_slice(frames);
                break i;
            }
            i = (i + 1) & (SITES - 1);
        };
        let mut j = live_slot(ptr);
        for _ in 0..LIVE {
            // SAFETY: `j < LIVE`.
            let l = unsafe { &mut *t.live.add(j) };
            if l.ptr <= 1 {
                *l = Live { ptr, site: site as u32, weight };
                // SAFETY: `site < SITES`.
                let s = unsafe { &mut *t.sites.add(site) };
                s.live_bytes += weight as i64;
                s.live_blocks += 1;
                s.sampled_bytes += weight as u64;
                let (word, bit) = filter_bit(ptr);
                self.filter[word].fetch_or(bit, Relaxed);
                return;
            }
            j = (j + 1) & (LIVE - 1);
        }
        self.dropped.fetch_add(1, Relaxed);
    }

    /// # Safety
    /// The caller holds the lock.
    unsafe fn forget(&self, ptr: usize) {
        // SAFETY: the caller holds the lock.
        let t = unsafe { &mut *self.tables.get() };
        if t.live.is_null() {
            return;
        }
        let mut j = live_slot(ptr);
        for _ in 0..LIVE {
            // SAFETY: `j < LIVE`.
            let l = unsafe { &mut *t.live.add(j) };
            if l.ptr == 0 {
                return;
            }
            if l.ptr == ptr {
                // SAFETY: a recorded site index.
                let s = unsafe { &mut *t.sites.add(l.site as usize) };
                s.live_bytes -= l.weight as i64;
                s.live_blocks -= 1;
                l.ptr = 1;
                return;
            }
            j = (j + 1) & (LIVE - 1);
        }
    }
}

/// The live sites as text: a `module <base> <size> <path>` line per loaded module, then a
/// `site <live bytes> <live samples> <sampled bytes ever> <frame>...` line per site with live bytes.
#[cfg(windows)]
fn report() -> String {
    use std::fmt::Write;
    let mut out = String::new();
    writeln!(out, "interval {INTERVAL}").ok();
    writeln!(out, "dropped {}", SAMPLER.dropped.load(Relaxed)).ok();
    writeln!(out, "heap {} {}", super::LIVE.load(Relaxed), super::PEAK.load(Relaxed)).ok();
    for (base, size, path) in os::modules() {
        writeln!(out, "module {base:x} {size:x} {path}").ok();
    }
    if !SAMPLER.ready.load(Acquire) {
        return out;
    }
    SAMPLER.lock();
    // SAFETY: under the lock; `ready` says the tables exist.
    let t = unsafe { &*SAMPLER.tables.get() };
    let mut lines = Vec::new();
    for i in 0..SITES {
        // SAFETY: `i < SITES`.
        let s = unsafe { *t.sites.add(i) };
        if s.hash != 0 && s.live_bytes != 0 {
            lines.push(s);
        }
    }
    SAMPLER.unlock();
    for s in lines {
        write!(out, "site {} {} {}", s.live_bytes, s.live_blocks, s.sampled_bytes).ok();
        for f in &s.frames[..s.depth as usize] {
            write!(out, " {f:x}").ok();
        }
        out.push('\n');
    }
    out.push_str("section nt-heaps\n");
    for (heap, regions, busy, blocks, big) in os::nt_heaps() {
        writeln!(out, "ntheap {heap:x} busy {busy} blocks {blocks}").ok();
        for (base, committed, uncommitted) in regions {
            writeln!(out, "region {base:x} {committed} {uncommitted}").ok();
        }
        for (at, size) in big {
            writeln!(out, "big {at:x} {size}").ok();
        }
    }
    run_sections(&mut out);
    out
}

/// Writes every contributed section into `out`, under `section <name>`.
///
/// Taken out of the table first, so a section that calls `contribute` (or panics) never meets a
/// lock this thread holds, and each one runs under `catch_unwind`: neither a section's panic nor a
/// section that contributes another may unwind through the dumper's `extern "system"` thread.
/// One pass, whatever the sections add: anything contributed while they ran is put back after them
/// and runs on the next dump, so a section that contributes every time can't keep a dump going.
#[cfg(any(windows, test))]
fn run_sections(out: &mut String) {
    use std::fmt::Write;
    let taken = Taken(std::mem::take(&mut *lock_sections()));
    for (name, section) in &taken.0 {
        writeln!(out, "section {name}").ok();
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(section)) {
            Ok(text) => out.push_str(&text),
            Err(_) => out.push_str("(panicked)\n"),
        }
    }
}

/// The sections taken out of the table while a dump runs them, put back after anything contributed
/// meanwhile when it ends, unwinding included.
#[cfg(any(windows, test))]
struct Taken(Vec<Section>);

#[cfg(any(windows, test))]
impl Drop for Taken {
    fn drop(&mut self) {
        let mut queue = lock_sections();
        let added = std::mem::take(&mut *queue);
        self.0.extend(added);
        *queue = std::mem::take(&mut self.0);
    }
}

/// Runs `f` on this thread without sampling what it allocates or frees (the dump's own work).
#[cfg(windows)]
fn unsampled<T>(f: impl FnOnce() -> T) -> T {
    let _inside = Inside::enter();
    f()
}

#[cfg(windows)]
mod os {
    use std::ffi::c_void;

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
    #[allow(clippy::type_complexity)]
    pub(super) fn nt_heaps() -> Vec<(usize, Vec<(usize, u32, u32)>, u64, u64, Vec<(usize, usize)>)> {
        let mut heaps = vec![std::ptr::null_mut(); 256];
        // SAFETY: the buffer holds as many handles as passed.
        let n = unsafe { GetProcessHeaps(heaps.len() as u32, heaps.as_mut_ptr()) } as usize;
        heaps.truncate(n.min(256));
        heaps
            .into_iter()
            .map(|h| {
                let (mut regions, mut busy, mut blocks, mut big) = (Vec::new(), 0u64, 0u64, Vec::new());
                let null = std::ptr::null_mut();
                let mut e = HeapEntry { data: null, size: 0, overhead: 0, region_index: 0, flags: 0, committed: 0, uncommitted: 0, first_block: null, last_block: null };
                // SAFETY: a heap of this process, locked while it's walked; `e` starts with a null `data`.
                unsafe {
                    HeapLock(h);
                    while HeapWalk(h, &mut e) != 0 {
                        let (data, size) = (e.data as usize, e.size as usize);
                        if e.flags & 1 != 0 {
                            regions.push((data, e.committed, e.uncommitted));
                        } else if e.flags & 4 != 0 {
                            busy += size as u64;
                            blocks += 1;
                            if size >= 256 << 10 {
                                big.push((data, size));
                            }
                        }
                    }
                    HeapUnlock(h);
                }
                (h as usize, regions, busy, blocks, big)
            })
            .collect()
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

    unsafe extern "system" fn dumper(_: *mut c_void) -> u32 {
        // A panic must not unwind through this Win32 thread function (`extern "system"`):
        // `run_sections` catches a section's, and anything else ends the dumper, not the process.
        let _ = std::panic::catch_unwind(|| super::unsampled(|| {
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
                std::fs::write(path, super::report()).ok();
            }
        }));
        0
    }
}

#[cfg(test)]
#[path = "sites_tests.rs"]
mod tests;
