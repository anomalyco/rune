//! Async-signal-safe POSIX signal crash capture for macOS and Linux, plus chained
//! `NSSetUncaughtExceptionHandler` capture on macOS.
//!
//! Crash-time safety invariants:
//! - No heap allocation, mutexes, `dladdr`, `dl_iterate_phdr`, `_dyld_*`, or `backtrace()` calls
//!   inside the signal handler.
//! - Loaded modules and build IDs are snapshotted at install time (and refreshed once on first GPU
//!   device creation) into an immutable `ModuleSnapshot` published via `AtomicPtr` and never freed.
//!   Libraries loaded later are resolved via a bounded lock-free atomic table updated by public
//!   dyld add/remove callbacks on macOS, and via raw `/proc/self/maps` reads plus self-pipe ELF
//!   inspection on Linux.
//! - Frame-pointer chains are read through a pre-opened non-blocking self-pipe (`write` + `read`,
//!   both POSIX async-signal-safe) so an unmapped or corrupted frame pointer returns `EFAULT`
//!   instead of triggering a nested `SIGSEGV`.
//! - The report and captured PC list are stored in static buffers (not on the `sigaltstack`) and
//!   written with `open` / `write` / `close` to a pre-resolved per-launch path, then the prior
//!   handler is restored and chained.
//! - Handlers are installed with `SA_NODEFER | SA_RESETHAND` (and prior handlers are invoked with
//!   the same guard) so a nested fault inside a handler—such as a stack overflow on a non-Rust
//!   thread without a `sigaltstack`—terminates immediately instead of leaving the synchronous
//!   signal blocked and spinning at 100% CPU on macOS.

#![allow(unsafe_code)]

use std::cell::UnsafeCell;
use std::ffi::c_void;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicPtr, Ordering};
#[cfg(target_os = "macos")]
use std::sync::atomic::AtomicUsize;

use super::format::{
    MAX_FRAMES, ModuleEntry, ModuleSnapshot, REPORT_BUF_LEN, RawCrash, write_report_with,
};
#[cfg(target_os = "linux")]
use super::format::LateModuleCache;
use super::modules_unix::snapshot_modules;
#[cfg(target_os = "macos")]
use super::modules_unix::{find_dynamic_module, register_image_callbacks};
#[cfg(target_os = "linux")]
use super::modules_unix::lookup_proc_maps;
use super::{CrashKind, current_backend, current_frame_stage};

const SIGNALS: [libc::c_int; 6] = [
    libc::SIGSEGV,
    libc::SIGBUS,
    libc::SIGILL,
    libc::SIGFPE,
    libc::SIGABRT,
    libc::SIGTRAP,
];

const MAX_PATH_LEN: usize = 4096;
const ALT_STACK_MIN: usize = 64 * 1024;
const MAX_FRAME_STEP: usize = 16 * 1024 * 1024;
#[cfg(target_os = "macos")]
const MAX_EXC_NAME: usize = 128;
#[cfg(target_os = "macos")]
const MAX_EXC_REASON: usize = 512;

struct SyncCell<T>(UnsafeCell<T>);

// SAFETY: Every `SyncCell` below is either written strictly once before `HANDLERS_INSTALLED`
// becomes visible, or accessed exclusively by the single winner of `WRITING` / `SIGNAL_HANDLED`
// (or published via `OBJC_NAME_LEN` / `OBJC_REASON_LEN` release/acquire atomics).
unsafe impl<T> Sync for SyncCell<T> {}

static HANDLERS_INSTALLED: AtomicBool = AtomicBool::new(false);
static SIGNAL_HANDLED: AtomicBool = AtomicBool::new(false);
static WRITING: AtomicBool = AtomicBool::new(false);
static MODULES: AtomicPtr<ModuleSnapshot> = AtomicPtr::new(ptr::null_mut());
static PROBE_READ_FD: AtomicI32 = AtomicI32::new(-1);
static PROBE_WRITE_FD: AtomicI32 = AtomicI32::new(-1);

static REPORT_PATH: SyncCell<[u8; MAX_PATH_LEN]> = SyncCell(UnsafeCell::new([0u8; MAX_PATH_LEN]));
static REPORT_BUF: SyncCell<[u8; REPORT_BUF_LEN]> =
    SyncCell(UnsafeCell::new([0u8; REPORT_BUF_LEN]));
static PCS_BUF: SyncCell<[usize; MAX_FRAMES]> = SyncCell(UnsafeCell::new([0usize; MAX_FRAMES]));
#[cfg(target_os = "linux")]
static LATE_CACHE: SyncCell<LateModuleCache> = SyncCell(UnsafeCell::new(LateModuleCache::new()));
static PREV_ACTIONS: SyncCell<[libc::sigaction; SIGNALS.len()]> = SyncCell(UnsafeCell::new(
    // SAFETY: `libc::sigaction` is a plain C struct where all-zero bytes represent `SIG_DFL`
    // with an empty mask and zero flags.
    unsafe { core::mem::zeroed() },
));

#[cfg(target_os = "macos")]
static OBJC_NAME: SyncCell<[u8; MAX_EXC_NAME]> = SyncCell(UnsafeCell::new([0u8; MAX_EXC_NAME]));
#[cfg(target_os = "macos")]
static OBJC_REASON: SyncCell<[u8; MAX_EXC_REASON]> =
    SyncCell(UnsafeCell::new([0u8; MAX_EXC_REASON]));
#[cfg(target_os = "macos")]
static OBJC_NAME_LEN: AtomicUsize = AtomicUsize::new(0);
#[cfg(target_os = "macos")]
static OBJC_REASON_LEN: AtomicUsize = AtomicUsize::new(0);
#[cfg(target_os = "macos")]
static PREV_OBJC_HANDLER: AtomicUsize = AtomicUsize::new(0);
#[cfg(target_os = "macos")]
static SEL_NAME: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());
#[cfg(target_os = "macos")]
static SEL_REASON: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());
#[cfg(target_os = "macos")]
static SEL_UTF8: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());

#[cfg(target_os = "macos")]
static OBJC_RECORDED: AtomicBool = AtomicBool::new(false);

pub(super) fn install(report_path: &Path) -> bool {
    let path_bytes = report_path.as_os_str().as_bytes();
    if path_bytes.is_empty() || path_bytes.len() + 1 > MAX_PATH_LEN || path_bytes.contains(&0) {
        return false;
    }
    if HANDLERS_INSTALLED
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return true;
    }

    // SAFETY: `HANDLERS_INSTALLED` CAS guarantees exclusive one-time initialization before any
    // signal handler is registered.
    unsafe {
        let dst = &mut *REPORT_PATH.0.get();
        dst[..path_bytes.len()].copy_from_slice(path_bytes);
        dst[path_bytes.len()] = 0;
    }

    open_probe_pipe();
    publish_modules();
    #[cfg(target_os = "macos")]
    register_image_callbacks();
    install_alt_stack();

    for (idx, &sig) in SIGNALS.iter().enumerate() {
        // SAFETY: `new_act` is zero-initialized, `sa_sigaction` points to our `extern "C"`
        // `SA_SIGINFO` handler, and `prev_ptr` points to this signal's dedicated slot.
        unsafe {
            let mut new_act: libc::sigaction = core::mem::zeroed();
            libc::sigemptyset(&mut new_act.sa_mask);
            // `SA_NODEFER | SA_RESETHAND` ensures a nested fault inside `signal_handler` (for
            // example on a non-Rust thread with no `sigaltstack` whose stack is nearly exhausted)
            // hits `SIG_DFL` and terminates instead of retrying the faulting instruction forever
            // while the signal is masked on macOS.
            new_act.sa_flags =
                libc::SA_SIGINFO | libc::SA_ONSTACK | libc::SA_NODEFER | libc::SA_RESETHAND;
            new_act.sa_sigaction = signal_handler as *const () as usize;
            let prev_ptr = (*PREV_ACTIONS.0.get()).as_mut_ptr().add(idx);
            libc::sigaction(sig, &new_act, prev_ptr);
        }
    }

    #[cfg(target_os = "macos")]
    install_objc_handler();

    true
}

pub(super) fn refresh_modules() {
    if HANDLERS_INSTALLED.load(Ordering::Acquire) {
        publish_modules();
    }
}

fn publish_modules() {
    let snapshot = Box::new(ModuleSnapshot::from_vec(snapshot_modules()));
    // Intentionally never freed so a concurrent signal handler on any thread can safely read an
    // earlier snapshot without locks or hazard pointers (called at most twice per process).
    let _prev = MODULES.swap(Box::into_raw(snapshot), Ordering::AcqRel);
}

#[cfg(target_os = "macos")]
pub(super) fn snapshot_contains_base(base: usize) -> bool {
    let ptr = MODULES.load(Ordering::Acquire);
    if ptr.is_null() {
        return false;
    }
    // SAFETY: `MODULES` only ever stores leaked, immutable `ModuleSnapshot` pointers.
    unsafe { (*ptr).contains_base(base) }
}

fn open_probe_pipe() {
    let mut fds = [-1i32; 2];
    // SAFETY: `fds` is a valid 2-element `c_int` array; `fcntl` configures close-on-exec and
    // non-blocking mode on the newly created descriptors.
    unsafe {
        if libc::pipe(fds.as_mut_ptr()) != 0 {
            return;
        }
        for fd in fds {
            libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
            libc::fcntl(fd, libc::F_SETFL, libc::O_NONBLOCK);
        }
    }
    PROBE_READ_FD.store(fds[0], Ordering::Release);
    PROBE_WRITE_FD.store(fds[1], Ordering::Release);
}

fn install_alt_stack() {
    let desired = libc::SIGSTKSZ.max(ALT_STACK_MIN);
    // SAFETY: Queries the calling thread's current alternate signal stack; if none is active (or
    // it is smaller than `desired`), maps an anonymous region and installs it for this thread.
    unsafe {
        let mut current: libc::stack_t = core::mem::zeroed();
        if libc::sigaltstack(ptr::null(), &mut current) == 0
            && (current.ss_flags & libc::SS_DISABLE) == 0
            && current.ss_size >= desired
        {
            return;
        }
        let mem = libc::mmap(
            ptr::null_mut(),
            desired,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANON,
            -1,
            0,
        );
        if mem == libc::MAP_FAILED {
            return;
        }
        let mut next: libc::stack_t = core::mem::zeroed();
        next.ss_sp = mem;
        next.ss_size = desired;
        next.ss_flags = 0;
        if libc::sigaltstack(&next, ptr::null_mut()) != 0 {
            libc::munmap(mem, desired);
        }
    }
}

fn signal_index(sig: libc::c_int) -> Option<usize> {
    let mut i = 0;
    while i < SIGNALS.len() {
        if SIGNALS[i] == sig {
            return Some(i);
        }
        i += 1;
    }
    None
}

unsafe extern "C" fn signal_handler(
    sig: libc::c_int,
    info: *mut libc::siginfo_t,
    ucontext: *mut c_void,
) {
    if SIGNAL_HANDLED
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_ok()
    {
        let fault_address = if info.is_null() {
            None
        } else {
            // SAFETY: `info` is supplied by the kernel for `SA_SIGINFO` handlers.
            let addr = unsafe { (*info).si_addr() } as usize as u64;
            (addr != 0).then_some(addr)
        };
        // SAFETY: `SIGNAL_HANDLED` CAS grants exclusive, non-reentrant access to `PCS_BUF` and
        // keeps the 512-byte frame array off a potentially exhausted thread stack.
        let pcs = unsafe { &mut *PCS_BUF.0.get() };
        let pc_count = capture_frames(ucontext, pcs);
        write_report_file(CrashKind::Signal(sig), fault_address, &pcs[..pc_count]);
    }

    // SAFETY: Restores the signal's prior `sigaction` recorded during `install` and chains to it.
    unsafe { chain_previous(sig, info, ucontext) };
}

fn write_report_file(kind: CrashKind, fault_address: Option<u64>, pcs: &[usize]) {
    if WRITING
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }

    let modules_ptr = MODULES.load(Ordering::Acquire);
    let modules = if modules_ptr.is_null() {
        None
    } else {
        // SAFETY: `MODULES` only ever stores leaked, immutable `ModuleSnapshot` pointers.
        Some(unsafe { &*modules_ptr })
    };

    #[cfg(target_os = "macos")]
    let (exc_name, exc_reason) = {
        let nlen = OBJC_NAME_LEN.load(Ordering::Acquire).min(MAX_EXC_NAME);
        let rlen = OBJC_REASON_LEN.load(Ordering::Acquire).min(MAX_EXC_REASON);
        // SAFETY: `OBJC_NAME` / `OBJC_REASON` are written before publishing their lengths with
        // `Ordering::Release`.
        unsafe {
            let name = &*OBJC_NAME.0.get();
            let reason = &*OBJC_REASON.0.get();
            (&name[..nlen], &reason[..rlen])
        }
    };
    #[cfg(not(target_os = "macos"))]
    let (exc_name, exc_reason): (&[u8], &[u8]) = (&[], &[]);

    let raw = RawCrash {
        kind,
        fault_address,
        backend: current_backend(),
        frame_stage: current_frame_stage(),
        exc_name,
        exc_reason,
        pcs,
        modules,
    };

    // SAFETY: `WRITING` CAS ensures exclusive access to `REPORT_BUF`; `REPORT_PATH` is a
    // NUL-terminated path initialized before handlers were installed; `open`/`write`/`close` are
    // POSIX async-signal-safe.
    unsafe {
        let buf = &mut *REPORT_BUF.0.get();
        #[cfg(target_os = "macos")]
        let len = write_report_with(buf, &raw, |pc| -> Option<ModuleEntry> {
            // Prefer the live dyld table so a newly loaded image reusing an unloaded address wins.
            find_dynamic_module(pc).or_else(|| raw.modules.and_then(|m| m.find(pc)).copied())
        });
        #[cfg(target_os = "linux")]
        let len = {
            let cache = &mut *LATE_CACHE.0.get();
            cache.clear();
            write_report_with(buf, &raw, |pc| -> Option<ModuleEntry> {
                if let Some(entry) = raw.modules.and_then(|m| m.find(pc)).copied() {
                    return Some(entry);
                }
                if let Some(entry) = cache.find(pc) {
                    return Some(entry);
                }
                let entry = lookup_proc_maps(pc, probe_read)?;
                cache.insert(entry);
                Some(entry)
            })
        };
        let path_ptr = (*REPORT_PATH.0.get()).as_ptr().cast::<libc::c_char>();
        let fd = libc::open(
            path_ptr,
            libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC | libc::O_CLOEXEC,
            0o600 as libc::c_uint,
        );
        if fd >= 0 {
            let mut written = 0usize;
            while written < len {
                let n = libc::write(
                    fd,
                    buf.as_ptr().add(written).cast::<c_void>(),
                    len - written,
                );
                if n > 0 {
                    written += n as usize;
                } else if n < 0 && last_errno() == libc::EINTR {
                    continue;
                } else {
                    break;
                }
            }
            libc::close(fd);
        }
    }

    WRITING.store(false, Ordering::Release);
}

#[inline]
fn last_errno() -> libc::c_int {
    #[cfg(target_os = "macos")]
    // SAFETY: `__error` returns the calling thread's `errno` pointer on Darwin.
    unsafe {
        *libc::__error()
    }
    #[cfg(target_os = "linux")]
    // SAFETY: `__errno_location` returns the calling thread's `errno` pointer on Linux.
    unsafe {
        *libc::__errno_location()
    }
}

unsafe fn chain_previous(
    sig: libc::c_int,
    info: *mut libc::siginfo_t,
    ucontext: *mut c_void,
) {
    let Some(idx) = signal_index(sig) else {
        return;
    };
    // SAFETY: `PREV_ACTIONS[idx]` was populated synchronously during `install` and is read-only.
    let prev = unsafe { (*PREV_ACTIONS.0.get())[idx] };
    let handler = prev.sa_sigaction;
    if handler != libc::SIG_DFL && handler != libc::SIG_IGN {
        let prev_resethand = (prev.sa_flags & libc::SA_RESETHAND) != 0;
        // SAFETY: If `prev` requested `SA_RESETHAND`, leave `SIG_DFL` installed to match kernel
        // delivery semantics. Otherwise keep `sig` unmasked and one-shot while `prev` runs so a
        // nested fault inside the chained handler (e.g. on an overflowed stack without a
        // `sigaltstack`) terminates instead of blocking `sig` and spinning on macOS.
        unsafe {
            if prev_resethand {
                let mut dfl: libc::sigaction = core::mem::zeroed();
                libc::sigemptyset(&mut dfl.sa_mask);
                dfl.sa_sigaction = libc::SIG_DFL;
                libc::sigaction(sig, &dfl, ptr::null_mut());
            } else {
                let mut guarded = prev;
                libc::sigdelset(&mut guarded.sa_mask, sig);
                guarded.sa_flags |= libc::SA_NODEFER | libc::SA_RESETHAND;
                libc::sigaction(sig, &guarded, ptr::null_mut());
            }
        }

        if (prev.sa_flags & libc::SA_SIGINFO) != 0 {
            // SAFETY: `SA_SIGINFO` was set on `prev`, so `sa_sigaction` is a 3-arg signal handler.
            let f: unsafe extern "C" fn(libc::c_int, *mut libc::siginfo_t, *mut c_void) =
                unsafe { core::mem::transmute(handler) };
            // SAFETY: Forward the kernel-provided signal arguments to the prior handler.
            unsafe { f(sig, info, ucontext) };
        } else {
            // SAFETY: Without `SA_SIGINFO`, a non-default/non-ignore `sa_sigaction` is a 1-arg
            // handler.
            let f: unsafe extern "C" fn(libc::c_int) = unsafe { core::mem::transmute(handler) };
            // SAFETY: Forward `sig` to the prior handler.
            unsafe { f(sig) };
        }

        // If a non-one-shot prior handler returned without changing the disposition (such as a
        // recoverable fault handler), restore its original flags and mask. Handlers like Rust's
        // stack-overflow handler that reset `sig` to `SIG_DFL` before returning stay untouched.
        if !prev_resethand {
            // SAFETY: `sigaction` is async-signal-safe and `current` is a valid local struct.
            unsafe {
                let mut current: libc::sigaction = core::mem::zeroed();
                if libc::sigaction(sig, ptr::null(), &mut current) == 0
                    && current.sa_sigaction == handler
                {
                    libc::sigaction(sig, &prev, ptr::null_mut());
                }
            }
        }
        return;
    }

    // SAFETY: Restores the previous `SIG_DFL` or `SIG_IGN` disposition before returning or
    // re-raising.
    unsafe {
        libc::sigaction(sig, &prev, ptr::null_mut());
    }
    if handler == libc::SIG_IGN {
        return;
    }

    // Prior disposition was `SIG_DFL`: unblock `sig` and re-raise so both synchronous faults and
    // software `raise()`/`abort()` terminate with the original signal.
    // SAFETY: `sigemptyset`, `sigaddset`, `pthread_sigmask`, and `raise` are async-signal-safe.
    unsafe {
        let mut set: libc::sigset_t = core::mem::zeroed();
        libc::sigemptyset(&mut set);
        libc::sigaddset(&mut set, sig);
        libc::pthread_sigmask(libc::SIG_UNBLOCK, &set, ptr::null_mut());
        libc::raise(sig);
    }
}

#[inline]
fn strip_pc(addr: usize) -> usize {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        addr & 0x0000_ffff_ffff_ffff
    }
    #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
    {
        addr
    }
}

/// Reads `dst.len()` bytes from `addr` through the pre-opened non-blocking self-pipe so unmapped
/// addresses fail with `EFAULT` instead of raising a nested `SIGSEGV`.
///
/// Must only be called by the single thread holding `SIGNAL_HANDLED` / `WRITING`.
fn probe_read(addr: usize, dst: &mut [u8]) -> bool {
    if addr == 0 || dst.is_empty() {
        return false;
    }
    let rfd = PROBE_READ_FD.load(Ordering::Acquire);
    let wfd = PROBE_WRITE_FD.load(Ordering::Acquire);
    if rfd < 0 || wfd < 0 {
        return false;
    }
    let mut off = 0usize;
    while off < dst.len() {
        // Stay well under POSIX `PIPE_BUF` (512) so each write is atomic on an empty pipe.
        let chunk = (dst.len() - off).min(256);
        let Some(src) = addr.checked_add(off) else {
            return false;
        };
        // SAFETY: Writing `src` into a pipe asks the kernel to validate user-space readability and
        // return `EFAULT` on unmapped memory instead of faulting the process.
        let wrote = unsafe { libc::write(wfd, src as *const c_void, chunk) };
        if wrote <= 0 {
            return false;
        }
        let wrote = wrote as usize;
        // SAFETY: Read back the exact `wrote` bytes just written so the pipe stays empty.
        let read = unsafe { libc::read(rfd, dst[off..].as_mut_ptr().cast::<c_void>(), wrote) };
        if read != wrote as isize || wrote != chunk {
            return false;
        }
        off += chunk;
    }
    true
}

fn read_frame_pair(fp: usize) -> Option<(usize, usize)> {
    const WORD: usize = core::mem::size_of::<usize>();
    if fp == 0 || fp % core::mem::align_of::<usize>() != 0 {
        return None;
    }
    let mut buf = [0u8; 2 * WORD];
    if !probe_read(fp, &mut buf) {
        return None;
    }
    let mut first = [0u8; WORD];
    let mut second = [0u8; WORD];
    first.copy_from_slice(&buf[..WORD]);
    second.copy_from_slice(&buf[WORD..]);
    Some((usize::from_ne_bytes(first), usize::from_ne_bytes(second)))
}

fn capture_frames(ucontext: *mut c_void, out: &mut [usize; MAX_FRAMES]) -> usize {
    let Some((pc, mut fp, lr)) = extract_regs(ucontext) else {
        return 0;
    };
    let mut count = 0usize;
    let pc = strip_pc(pc);
    if pc != 0 {
        out[count] = pc;
        count += 1;
    }
    let lr = strip_pc(lr);
    if lr != 0 && lr != pc && count < MAX_FRAMES {
        out[count] = lr;
        count += 1;
    }
    while count < MAX_FRAMES {
        let Some((next_fp, ret_addr)) = read_frame_pair(fp) else {
            break;
        };
        let ret = strip_pc(ret_addr);
        if ret == 0 {
            break;
        }
        if count == 0 || out[count - 1] != ret {
            out[count] = ret;
            count += 1;
        }
        if next_fp <= fp || next_fp.saturating_sub(fp) > MAX_FRAME_STEP {
            break;
        }
        fp = next_fp;
    }
    count
}

fn extract_regs(ucontext: *mut c_void) -> Option<(usize, usize, usize)> {
    if ucontext.is_null() {
        return None;
    }
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        // SAFETY: Kernel passes a valid `ucontext_t` to `SA_SIGINFO` handlers.
        let uc = unsafe { &*ucontext.cast::<libc::ucontext_t>() };
        if uc.uc_mcontext.is_null() {
            return None;
        }
        // SAFETY: `uc_mcontext` is non-null and initialized by the kernel.
        let ss = unsafe { &(*uc.uc_mcontext).__ss };
        Some((ss.__pc as usize, ss.__fp as usize, ss.__lr as usize))
    }
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    {
        // SAFETY: Kernel passes a valid `ucontext_t` to `SA_SIGINFO` handlers.
        let uc = unsafe { &*ucontext.cast::<libc::ucontext_t>() };
        if uc.uc_mcontext.is_null() {
            return None;
        }
        // SAFETY: `uc_mcontext` is non-null and initialized by the kernel.
        let ss = unsafe { &(*uc.uc_mcontext).__ss };
        Some((ss.__rip as usize, ss.__rbp as usize, 0))
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        // SAFETY: Kernel passes a valid `ucontext_t` to `SA_SIGINFO` handlers.
        let uc = unsafe { &*ucontext.cast::<libc::ucontext_t>() };
        let gregs = &uc.uc_mcontext.gregs;
        Some((
            gregs[libc::REG_RIP as usize] as usize,
            gregs[libc::REG_RBP as usize] as usize,
            0,
        ))
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        // SAFETY: Kernel passes a valid `ucontext_t` to `SA_SIGINFO` handlers.
        let uc = unsafe { &*ucontext.cast::<libc::ucontext_t>() };
        let mc = &uc.uc_mcontext;
        Some((mc.pc as usize, mc.regs[29] as usize, mc.regs[30] as usize))
    }
    #[cfg(not(any(
        all(target_os = "macos", any(target_arch = "aarch64", target_arch = "x86_64")),
        all(target_os = "linux", any(target_arch = "aarch64", target_arch = "x86_64")),
    )))]
    {
        None
    }
}

#[cfg(target_os = "macos")]
type UncaughtExceptionHandler = unsafe extern "C" fn(*mut c_void);

#[cfg(target_os = "macos")]
#[link(name = "Foundation", kind = "framework")]
unsafe extern "C" {
    fn NSGetUncaughtExceptionHandler() -> Option<UncaughtExceptionHandler>;
    fn NSSetUncaughtExceptionHandler(handler: Option<UncaughtExceptionHandler>);
}

#[cfg(target_os = "macos")]
fn install_objc_handler() {
    use rune_objc::runtime::sel_registerName;
    // SAFETY: Static NUL-terminated selector names; public Foundation APIs register and chain the
    // process's uncaught Objective-C exception handler.
    unsafe {
        if let Some(s) = sel_registerName(c"name".as_ptr()) {
            SEL_NAME.store(core::mem::transmute::<_, *mut c_void>(s), Ordering::Release);
        }
        if let Some(s) = sel_registerName(c"reason".as_ptr()) {
            SEL_REASON.store(core::mem::transmute::<_, *mut c_void>(s), Ordering::Release);
        }
        if let Some(s) = sel_registerName(c"UTF8String".as_ptr()) {
            SEL_UTF8.store(core::mem::transmute::<_, *mut c_void>(s), Ordering::Release);
        }
        let prev = NSGetUncaughtExceptionHandler().map_or(0, |f| f as *const () as usize);
        PREV_OBJC_HANDLER.store(prev, Ordering::Release);
        NSSetUncaughtExceptionHandler(Some(objc_exception_handler));
    }
}

#[cfg(target_os = "macos")]
unsafe fn copy_nsstring(ns_str: *mut c_void, dst: &mut [u8]) -> usize {
    if ns_str.is_null() {
        return 0;
    }
    let sel_utf8 = SEL_UTF8.load(Ordering::Acquire);
    if sel_utf8.is_null() {
        return 0;
    }
    // SAFETY: `objc_msgSend` is cast to the exact ABI of `-[NSString UTF8String]`.
    let send: unsafe extern "C" fn(*mut c_void, *mut c_void) -> *const libc::c_char =
        unsafe { core::mem::transmute(rune_objc::runtime::objc_msgSend as *const ()) };
    // SAFETY: `ns_str` is a non-null `NSString` returned from `NSException`.
    let cstr = unsafe { send(ns_str, sel_utf8) };
    if cstr.is_null() {
        return 0;
    }
    let mut len = 0usize;
    while len < dst.len() {
        // SAFETY: `UTF8String` returns a NUL-terminated UTF-8 buffer.
        let b = unsafe { *cstr.add(len) } as u8;
        if b == 0 {
            break;
        }
        dst[len] = b;
        len += 1;
    }
    len
}

#[cfg(target_os = "macos")]
unsafe extern "C" fn objc_exception_handler(exception: *mut c_void) {
    if !exception.is_null()
        && OBJC_RECORDED
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    {
        let sel_name = SEL_NAME.load(Ordering::Acquire);
        let sel_reason = SEL_REASON.load(Ordering::Acquire);
        // SAFETY: `objc_msgSend` is cast to the exact ABI of `-[NSException name/reason]`.
        let send: unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void =
            unsafe { core::mem::transmute(rune_objc::runtime::objc_msgSend as *const ()) };
        if !sel_name.is_null() {
            // SAFETY: `exception` is the uncaught `NSException` supplied by Foundation.
            let name_obj = unsafe { send(exception, sel_name) };
            // SAFETY: Copy into the static buffer before publishing its length.
            let n = unsafe { copy_nsstring(name_obj, &mut *OBJC_NAME.0.get()) };
            OBJC_NAME_LEN.store(n, Ordering::Release);
        }
        if !sel_reason.is_null() {
            // SAFETY: `exception` is the uncaught `NSException` supplied by Foundation.
            let reason_obj = unsafe { send(exception, sel_reason) };
            // SAFETY: Copy into the static buffer before publishing its length.
            let n = unsafe { copy_nsstring(reason_obj, &mut *OBJC_REASON.0.get()) };
            OBJC_REASON_LEN.store(n, Ordering::Release);
        }
        // Write now in case a chained handler exits without raising `SIGABRT`. When `SIGABRT`
        // follows normally, `signal_handler` overwrites the same per-launch file with the stack
        // trace plus these recorded `OBJC_NAME` / `OBJC_REASON` fields, yielding one report.
        write_report_file(CrashKind::ObjCException, None, &[]);
    }

    let prev = PREV_OBJC_HANDLER.load(Ordering::Acquire);
    if prev != 0 {
        // SAFETY: `prev` was returned by `NSGetUncaughtExceptionHandler` at install time.
        let f: UncaughtExceptionHandler = unsafe { core::mem::transmute(prev) };
        // SAFETY: Forward the uncaught exception to the prior handler.
        unsafe { f(exception) };
    }
}
