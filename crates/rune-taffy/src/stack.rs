//! Native OS stack segment continuation for deep recursive container layout.
//!
//! Keeps deep recursive layout and view flattening on the exact same OS thread (preserving
//! `thread_local!` state and `!Send` UI borrows) without pulling in `stacker` / `psm` /
//! `ar_archive_writer` / `object`:
//!
//! - **Windows**: queries `GetCurrentThreadStackLimits` (cached in TLS) and continues on a
//!   demand-committed `1 MiB` Win32 fiber (`CreateFiberEx` with `FIBER_FLAG_FLOAT_SWITCH`),
//!   reserving a `16 KiB` `SetThreadStackGuarantee` and catching panics before switching back.
//! - **macOS & Linux (`aarch64`, `x86_64`)**: queries pthread stack bounds (cached in TLS and
//!   updated via an RAII guard across nested segments), maps a `1 MiB` anonymous RW segment
//!   bracketed by `PROT_NONE` guard pages (pooling one segment per thread in TLS with `munmap`
//!   on thread exit), and switches stacks through a minimal C-ABI `naked_asm!` trampoline with
//!   frame-pointer DWARF CFI so unwinding never crosses the trampoline boundary and backtraces
//!   walk cleanly across segments.
//! - **Other targets** (`wasm32`, `ios`, `android`, non-`aarch64`/`x86_64` Unix): runs `f`
//!   directly with zero `unsafe` code.

#![cfg_attr(
    any(
        windows,
        all(
            any(target_os = "macos", target_os = "linux"),
            any(target_arch = "aarch64", target_arch = "x86_64")
        )
    ),
    allow(unsafe_code)
)]

use std::sync::atomic::{AtomicU64, Ordering};

/// Minimum remaining stack bytes before continuing container layout on a new stack segment.
///
/// Sized with ~3× headroom above the largest measured leaf call chain under
/// `LayoutStoreView::compute_child_layout_inner` on x86_64 (~5.3 KiB Taffy container frame +
/// ~9 KiB Parley shaping/line-breaking + 16 KiB `skrifa` outline scratch + OS/unwind slack ≈
/// 44 KiB; `8 KiB` of the margin also absorbs the `16 KiB` fiber stack guarantee on Windows),
/// while leaving ~720 KiB on a 1 MiB thread stack so ordinary trees up to ~50 nested list levels
/// (~150 flex nodes) allocate zero segments.
#[cfg_attr(
    not(any(
        windows,
        all(
            any(target_os = "macos", target_os = "linux"),
            any(target_arch = "aarch64", target_arch = "x86_64")
        )
    )),
    allow(dead_code)
)]
pub(crate) const STACK_RED_ZONE: usize = 128 * 1024;

/// Size of each continuation stack segment allocated when remaining stack drops below
/// [`STACK_RED_ZONE`].
///
/// On macOS and Linux, each segment maps `1 MiB` demand-paged with `PROT_NONE` guard pages at
/// both ends. On Windows, `CreateFiberEx` reserves `1 MiB` demand-committed with
/// `FIBER_FLAG_FLOAT_SWITCH`.
#[cfg_attr(
    not(any(
        windows,
        all(
            any(target_os = "macos", target_os = "linux"),
            any(target_arch = "aarch64", target_arch = "x86_64")
        )
    )),
    allow(dead_code)
)]
pub(crate) const STACK_SEGMENT_SIZE: usize = 1024 * 1024;

static STACK_GROW_COUNT: AtomicU64 = AtomicU64::new(0);

/// Total number of stack segment continuations allocated by `rune-taffy` in this process,
/// exposed for launch/frame diagnostics and depth probes.
#[inline]
pub fn stack_grow_count() -> u64 {
    STACK_GROW_COUNT.load(Ordering::Relaxed)
}

/// Runs `f` on the current stack when at least `STACK_RED_ZONE` bytes remain, or continues on
/// a new segment on Windows and desktop macOS/Linux (`aarch64` / `x86_64`).
///
/// Every other target (`wasm32`, `android`, `ios`, `tvos`, `watchos`, `visionos`, etc.) runs `f`
/// directly with zero stack-continuation overhead.
#[inline(always)]
pub fn maybe_grow<R>(f: impl FnOnce() -> R) -> R {
    #[cfg(any(
        windows,
        all(
            any(target_os = "macos", target_os = "linux"),
            any(target_arch = "aarch64", target_arch = "x86_64")
        )
    ))]
    {
        if imp::remaining_stack().is_none_or(|rem| rem >= STACK_RED_ZONE) {
            f()
        } else {
            grow_segment(f)
        }
    }
    #[cfg(not(any(
        windows,
        all(
            any(target_os = "macos", target_os = "linux"),
            any(target_arch = "aarch64", target_arch = "x86_64")
        )
    )))]
    {
        f()
    }
}

/// [`maybe_grow`]'s slow path, outlined so segment setup stays out of every recursive container
/// frame that never needs a new segment.
#[cfg(any(
    windows,
    all(
        any(target_os = "macos", target_os = "linux"),
        any(target_arch = "aarch64", target_arch = "x86_64")
    )
))]
#[cold]
#[inline(never)]
fn grow_segment<F: FnOnce() -> R, R>(f: F) -> R {
    imp::grow(f)
}

#[cfg(windows)]
mod imp {
    use std::cell::Cell;
    use std::ffi::c_void;
    use std::ptr;
    use std::sync::atomic::Ordering;

    use super::{STACK_GROW_COUNT, STACK_SEGMENT_SIZE};

    const FIBER_FLAG_FLOAT_SWITCH: u32 = 0x1;

    type LpfiberStartRoutine = unsafe extern "system" fn(param: *mut c_void);

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentThreadStackLimits(low_limit: *mut usize, high_limit: *mut usize);
        fn SetThreadStackGuarantee(stack_size_in_bytes: *mut u32) -> i32;
        fn IsThreadAFiber() -> i32;
        fn ConvertThreadToFiberEx(param: *mut c_void, flags: u32) -> *mut c_void;
        fn ConvertFiberToThread() -> i32;
        fn CreateFiberEx(
            stack_commit_size: usize,
            stack_reserve_size: usize,
            flags: u32,
            start_address: LpfiberStartRoutine,
            param: *mut c_void,
        ) -> *mut c_void;
        fn SwitchToFiber(fiber: *mut c_void);
        fn DeleteFiber(fiber: *mut c_void);
    }

    thread_local! {
        /// Cached `(low, high)` bounds of the currently executing thread or fiber stack.
        static STACK_BOUNDS: Cell<(usize, usize)> = const { Cell::new((0, 0)) };
        /// Active Win32 fiber pointer while executing inside `grow`, avoiding a TEB read on
        /// nested segment continuations.
        static CURRENT_FIBER: Cell<*mut c_void> = const { Cell::new(ptr::null_mut()) };
    }

    #[inline(always)]
    fn current_sp() -> usize {
        let mut marker: usize = 0;
        std::hint::black_box(&raw mut marker).addr()
    }

    #[inline]
    fn query_stack_limits() -> (usize, usize) {
        let mut low = 0usize;
        let mut high = 0usize;
        // SAFETY: `low` and `high` are live writable `usize` locals matching `PULONG_PTR`.
        unsafe {
            GetCurrentThreadStackLimits(&raw mut low, &raw mut high);
        }
        (low, high)
    }

    #[inline(always)]
    pub(super) fn remaining_stack() -> Option<usize> {
        let sp = current_sp();
        let (low, high) = STACK_BOUNDS.try_with(Cell::get).unwrap_or((0, 0));
        if low != 0 && sp >= low && sp < high {
            return Some(sp - low);
        }
        remaining_stack_slow(sp)
    }

    #[cold]
    #[inline(never)]
    fn remaining_stack_slow(sp: usize) -> Option<usize> {
        let (low, high) = query_stack_limits();
        if low != 0 && sp >= low && sp < high {
            STACK_BOUNDS.try_with(|cell| cell.set((low, high))).ok();
            Some(sp - low)
        } else {
            None
        }
    }

    #[inline]
    fn reserve_fiber_stack_guarantee() {
        let mut bytes = 16 * 1024u32;
        // SAFETY: `bytes` is a live writable `u32` on the newly allocated fiber's stack.
        unsafe {
            let _ = SetThreadStackGuarantee(&raw mut bytes);
        }
    }

    /// Reads `NtCurrentTeb()->NtTib.FiberData`, matching the Windows SDK `GetCurrentFiber()`
    /// inline helper (which is not exported as a symbol from `kernel32.dll`). Used only when
    /// external host code already converted the thread to a fiber before calling `maybe_grow`.
    #[cfg(target_arch = "x86_64")]
    unsafe fn current_fiber_from_teb() -> *mut c_void {
        let fiber: *mut c_void;
        // SAFETY: On Windows x86_64, `gs:[0x20]` is `NT_TIB.FiberData`; caller verified
        // `IsThreadAFiber() != 0`.
        unsafe {
            core::arch::asm!(
                "mov {}, gs:[0x20]",
                out(reg) fiber,
                options(nostack, readonly, preserves_flags),
            );
        }
        fiber
    }

    #[cfg(target_arch = "aarch64")]
    unsafe fn current_fiber_from_teb() -> *mut c_void {
        let fiber: *mut c_void;
        // SAFETY: On Windows aarch64, `x18` holds the TEB and offset `0x20` is
        // `NT_TIB.FiberData`; caller verified `IsThreadAFiber() != 0`.
        unsafe {
            core::arch::asm!(
                "ldr {}, [x18, #0x20]",
                out(reg) fiber,
                options(nostack, readonly, preserves_flags),
            );
        }
        fiber
    }

    #[cfg(target_arch = "x86")]
    unsafe fn current_fiber_from_teb() -> *mut c_void {
        let fiber: *mut c_void;
        // SAFETY: On Windows x86, `fs:[0x10]` is `NT_TIB.FiberData`; caller verified
        // `IsThreadAFiber() != 0`.
        unsafe {
            core::arch::asm!(
                "mov {}, fs:[0x10]",
                out(reg) fiber,
                options(nostack, readonly, preserves_flags),
            );
        }
        fiber
    }

    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64", target_arch = "x86")))]
    unsafe fn current_fiber_from_teb() -> *mut c_void {
        ptr::null_mut()
    }

    struct FiberContext<F, R> {
        caller_fiber: *mut c_void,
        func: Option<F>,
        result: Option<std::thread::Result<R>>,
    }

    unsafe extern "system" fn fiber_trampoline<F, R>(param: *mut c_void)
    where
        F: FnOnce() -> R,
    {
        reserve_fiber_stack_guarantee();
        let ctx_ptr = param.cast::<FiberContext<F, R>>();
        // SAFETY: `ctx_ptr` points to a live `FiberContext<F, R>` on the suspended caller
        // fiber's stack, exclusively owned by this fiber until we switch back.
        let (caller_fiber, func) = unsafe {
            let ctx = &mut *ctx_ptr;
            (ctx.caller_fiber, ctx.func.take())
        };
        if let Some(f) = func {
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
            // SAFETY: `ctx_ptr` remains live and exclusively accessed by this fiber until
            // `SwitchToFiber(caller_fiber)` hands control back to the caller.
            unsafe {
                (*ctx_ptr).result = Some(res);
            }
        }
        // SAFETY: `caller_fiber` is the live caller fiber awaiting return from `SwitchToFiber`.
        unsafe {
            SwitchToFiber(caller_fiber);
        }
    }

    struct FiberGuard {
        prev_bounds: (usize, usize),
        prev_fiber: *mut c_void,
        child_fiber: *mut c_void,
        converted_thread: bool,
    }

    impl Drop for FiberGuard {
        fn drop(&mut self) {
            STACK_BOUNDS
                .try_with(|cell| cell.set(self.prev_bounds))
                .ok();
            CURRENT_FIBER
                .try_with(|cell| cell.set(self.prev_fiber))
                .ok();
            if !self.child_fiber.is_null() {
                // SAFETY: `self.child_fiber` was created by `CreateFiberEx` and has already
                // switched back to the caller fiber (or was never entered).
                unsafe {
                    DeleteFiber(self.child_fiber);
                }
            }
            if self.converted_thread {
                // SAFETY: This call converted the current thread via `ConvertThreadToFiberEx`
                // and every child fiber created here has already been deleted above.
                unsafe {
                    let _ = ConvertFiberToThread();
                }
            }
        }
    }

    pub(super) fn grow<F: FnOnce() -> R, R>(f: F) -> R {
        // SAFETY: `IsThreadAFiber` is a side-effect-free query on the current thread.
        let already_fiber = unsafe { IsThreadAFiber() != 0 };
        let (caller_fiber, converted_thread) = if already_fiber {
            let tracked = CURRENT_FIBER.try_with(Cell::get).unwrap_or(ptr::null_mut());
            let fiber = if !tracked.is_null() {
                tracked
            } else {
                // SAFETY: `already_fiber` is true, so `NT_TIB.FiberData` holds the active fiber.
                unsafe { current_fiber_from_teb() }
            };
            (fiber, false)
        } else {
            // SAFETY: The current thread is not yet a fiber; `FIBER_FLAG_FLOAT_SWITCH` preserves
            // floating-point and SIMD registers across fiber switches.
            let fiber = unsafe { ConvertThreadToFiberEx(ptr::null_mut(), FIBER_FLAG_FLOAT_SWITCH) };
            (fiber, !fiber.is_null())
        };

        if caller_fiber.is_null() {
            return f();
        }

        let prev_bounds = STACK_BOUNDS.try_with(Cell::get).unwrap_or((0, 0));
        let prev_fiber = CURRENT_FIBER.try_with(Cell::get).unwrap_or(ptr::null_mut());
        let mut ctx = FiberContext {
            caller_fiber,
            func: Some(f),
            result: None,
        };
        let mut guard = FiberGuard {
            prev_bounds,
            prev_fiber,
            child_fiber: ptr::null_mut(),
            converted_thread,
        };

        let ctx_ptr = (&raw mut ctx).cast::<c_void>();
        // SAFETY: `fiber_trampoline::<F, R>` matches `LPFIBER_START_ROUTINE` and receives
        // `ctx_ptr`, which stays live on this suspended stack frame until `SwitchToFiber` returns.
        let child_fiber = unsafe {
            CreateFiberEx(
                0,
                STACK_SEGMENT_SIZE,
                FIBER_FLAG_FLOAT_SWITCH,
                fiber_trampoline::<F, R>,
                ctx_ptr,
            )
        };
        if child_fiber.is_null() {
            let fallback = ctx.func.take();
            drop(guard);
            return fallback.expect("fallback closure missing before fiber switch")();
        }
        guard.child_fiber = child_fiber;

        // Clear cached bounds so the child fiber queries its own `GetCurrentThreadStackLimits`
        // lazily on its first `remaining_stack()` check, and record `child_fiber` for nesting.
        STACK_BOUNDS.try_with(|cell| cell.set((0, 0))).ok();
        CURRENT_FIBER.try_with(|cell| cell.set(child_fiber)).ok();
        STACK_GROW_COUNT.fetch_add(1, Ordering::Relaxed);

        // SAFETY: `child_fiber` is a valid, freshly created fiber whose trampoline catches all
        // panics and unconditionally switches back to `caller_fiber`.
        unsafe {
            SwitchToFiber(child_fiber);
        }

        // Restore TLS bounds/fiber, delete `child_fiber`, and convert back to a plain thread
        // before returning or resuming any unwind.
        drop(guard);

        match ctx
            .result
            .take()
            .expect("fiber trampoline returned without storing result")
        {
            Ok(value) => value,
            Err(payload) => std::panic::resume_unwind(payload),
        }
    }
}

#[cfg(all(
    any(target_os = "macos", target_os = "linux"),
    any(target_arch = "aarch64", target_arch = "x86_64")
))]
mod imp {
    use std::cell::Cell;
    use std::ptr;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::{STACK_GROW_COUNT, STACK_SEGMENT_SIZE};

    thread_local! {
        /// Active stack bounds `(low, high)` for the current stack: either the OS thread's
        /// native stack (cached lazily on first call) or the currently executing `mmap`
        /// continuation segment installed by `SegmentGuard`.
        static ACTIVE_BOUNDS: Cell<(usize, usize)> = const { Cell::new((0, 0)) };
        /// One-slot per-thread segment pool so repeated sequential growths avoid `mmap`/`munmap`
        /// syscalls while releasing the mapping automatically on thread exit.
        static POOLED_SEGMENT: Cell<Option<StackSegment>> = const { Cell::new(None) };
    }

    struct StackSegment {
        base: *mut libc::c_void,
        total: usize,
        seg_low: usize,
        seg_high: usize,
    }

    impl StackSegment {
        fn allocate() -> Option<Self> {
            let page = page_size();
            let usable = STACK_SEGMENT_SIZE.next_multiple_of(page);
            let total = usable.checked_add(page.checked_mul(2)?)?;

            // SAFETY: Requests a fresh anonymous private RW mapping of `total` bytes; result is
            // checked against `MAP_FAILED` immediately.
            let base = unsafe {
                libc::mmap(
                    ptr::null_mut(),
                    total,
                    libc::PROT_READ | libc::PROT_WRITE,
                    libc::MAP_PRIVATE | libc::MAP_ANON,
                    -1,
                    0,
                )
            };
            if base == libc::MAP_FAILED {
                return None;
            }

            // SAFETY: `base` is page-aligned and starts the lower guard page of `[base, base + total)`.
            let low_guard_ok = unsafe { libc::mprotect(base, page, libc::PROT_NONE) == 0 };
            // SAFETY: `base + page + usable` is page-aligned and starts the upper guard page of
            // `[base, base + total)`.
            let high_guard_ok = unsafe {
                let top_guard = base.cast::<u8>().add(page + usable).cast::<libc::c_void>();
                libc::mprotect(top_guard, page, libc::PROT_NONE) == 0
            };
            if !low_guard_ok || !high_guard_ok {
                // SAFETY: Unmaps the entire `mmap` region of exact length `total`.
                unsafe {
                    let _ = libc::munmap(base, total);
                }
                return None;
            }

            let seg_low = base.addr() + page;
            let seg_high = seg_low + usable;
            Some(Self {
                base,
                total,
                seg_low,
                seg_high,
            })
        }
    }

    impl Drop for StackSegment {
        fn drop(&mut self) {
            // SAFETY: `self.base` and `self.total` came from `StackSegment::allocate`, and no
            // frame is executing on this segment when dropped.
            unsafe {
                let _ = libc::munmap(self.base, self.total);
            }
        }
    }

    fn page_size() -> usize {
        static PAGE_SIZE: AtomicUsize = AtomicUsize::new(0);
        let cached = PAGE_SIZE.load(Ordering::Relaxed);
        if cached != 0 {
            return cached;
        }
        // SAFETY: `sysconf(_SC_PAGESIZE)` is a read-only POSIX query with no preconditions.
        let raw = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        let size = usize::try_from(raw)
            .ok()
            .filter(|&n| n > 0 && n.is_power_of_two())
            .unwrap_or(4096);
        PAGE_SIZE.store(size, Ordering::Relaxed);
        size
    }

    #[inline(always)]
    fn current_sp() -> usize {
        let mut marker: usize = 0;
        std::hint::black_box(&raw mut marker).addr()
    }

    #[cfg(target_os = "macos")]
    fn os_thread_stack_bounds() -> Option<(usize, usize)> {
        // SAFETY: `pthread_self`, `pthread_get_stackaddr_np`, and `pthread_get_stacksize_np`
        // query the calling thread's stack bounds; on macOS `stackaddr` is the high address.
        let (high, size) = unsafe {
            let th = libc::pthread_self();
            (
                libc::pthread_get_stackaddr_np(th).addr(),
                libc::pthread_get_stacksize_np(th),
            )
        };
        let low = high.checked_sub(size)?;
        (low < high).then_some((low, high))
    }

    #[cfg(target_os = "linux")]
    fn os_thread_stack_bounds() -> Option<(usize, usize)> {
        let mut attr = std::mem::MaybeUninit::<libc::pthread_attr_t>::uninit();
        // SAFETY: `pthread_getattr_np` initializes `attr` for the calling thread; on success we
        // extract `(addr, size)` via `pthread_attr_getstack` and always destroy `attr`.
        unsafe {
            if libc::pthread_getattr_np(libc::pthread_self(), attr.as_mut_ptr()) != 0 {
                return None;
            }
            let mut attr = attr.assume_init();
            let mut addr: *mut libc::c_void = ptr::null_mut();
            let mut size: libc::size_t = 0;
            let rc = libc::pthread_attr_getstack(&raw const attr, &raw mut addr, &raw mut size);
            let _ = libc::pthread_attr_destroy(&raw mut attr);
            if rc != 0 {
                return None;
            }
            let low = addr.addr();
            let high = low.checked_add(size)?;
            (low < high).then_some((low, high))
        }
    }

    #[inline(always)]
    pub(super) fn remaining_stack() -> Option<usize> {
        let sp = current_sp();
        let (low, high) = ACTIVE_BOUNDS.try_with(Cell::get).unwrap_or((0, 0));
        if low != 0 && sp >= low && sp < high {
            return Some(sp - low);
        }
        remaining_stack_slow(sp)
    }

    #[cold]
    #[inline(never)]
    fn remaining_stack_slow(sp: usize) -> Option<usize> {
        let (low, high) = os_thread_stack_bounds()?;
        if sp >= low && sp < high {
            ACTIVE_BOUNDS.try_with(|cell| cell.set((low, high))).ok();
            Some(sp - low)
        } else {
            None
        }
    }

    fn take_segment() -> Option<StackSegment> {
        POOLED_SEGMENT
            .try_with(Cell::take)
            .ok()
            .flatten()
            .or_else(StackSegment::allocate)
    }

    fn release_segment(seg: StackSegment) {
        let mut seg = Some(seg);
        POOLED_SEGMENT
            .try_with(|slot| {
                let existing = slot.take();
                if existing.is_none() {
                    slot.set(seg.take());
                } else {
                    slot.set(existing);
                }
            })
            .ok();
        // If TLS is tearing down or the 1-slot pool is already full (nested grow), drop `seg`
        // here so `munmap` releases it immediately.
        drop(seg);
    }

    struct SegmentGuard {
        prev_bounds: (usize, usize),
        segment: Option<StackSegment>,
    }

    impl Drop for SegmentGuard {
        fn drop(&mut self) {
            ACTIVE_BOUNDS
                .try_with(|cell| cell.set(self.prev_bounds))
                .ok();
            if let Some(seg) = self.segment.take() {
                release_segment(seg);
            }
        }
    }

    /// Switches `sp` to `new_sp` (16-byte aligned), calls `entry(ctx)` using the platform C ABI,
    /// and restores the caller's stack pointer and frame record on return.
    ///
    /// Anchors DWARF CFA to the saved frame pointer (`x29` / `rbp`) on the caller stack so
    /// `_Unwind_Backtrace` and frame-pointer profilers walk cleanly across the segment boundary
    /// without reading past `seg_high` into the upper `PROT_NONE` guard page.
    #[cfg(target_arch = "aarch64")]
    #[unsafe(naked)]
    unsafe extern "C" fn switch_and_run_naked(
        _ctx: *mut u8,                  // x0
        _new_sp: usize,                 // x1 (16-byte aligned top of RW segment)
        _entry: extern "C" fn(*mut u8), // x2
    ) {
        core::arch::naked_asm!(
            ".cfi_startproc",
            "stp x29, x30, [sp, #-16]!",
            ".cfi_def_cfa_offset 16",
            ".cfi_offset x29, -16",
            ".cfi_offset x30, -8",
            "mov x29, sp",
            ".cfi_def_cfa_register x29",
            "mov sp, x1",
            "blr x2",
            "mov sp, x29",
            ".cfi_def_cfa_register sp",
            "ldp x29, x30, [sp], #16",
            ".cfi_def_cfa_offset 0",
            ".cfi_restore x30",
            ".cfi_restore x29",
            "ret",
            ".cfi_endproc",
        );
    }

    /// Switches `rsp` to `new_sp` (16-byte aligned before `call` so the callee enters with
    /// `rsp % 16 == 8` per SysV AMD64 ABI), invokes `entry(ctx)`, and restores the caller stack.
    #[cfg(target_arch = "x86_64")]
    #[unsafe(naked)]
    unsafe extern "C" fn switch_and_run_naked(
        _ctx: *mut u8,                  // rdi
        _new_sp: usize,                 // rsi (16-byte aligned top of RW segment)
        _entry: extern "C" fn(*mut u8), // rdx
    ) {
        core::arch::naked_asm!(
            ".cfi_startproc",
            "push rbp",
            ".cfi_def_cfa_offset 16",
            ".cfi_offset rbp, -16",
            "mov rbp, rsp",
            ".cfi_def_cfa_register rbp",
            "mov rsp, rsi",
            "call rdx",
            "mov rsp, rbp",
            ".cfi_def_cfa rsp, 16",
            "pop rbp",
            ".cfi_def_cfa_offset 8",
            ".cfi_restore rbp",
            "ret",
            ".cfi_endproc",
        );
    }

    // Thin non-inlined wrapper around the naked trampoline (avoids rust-lang/rust#148307).
    #[inline(never)]
    unsafe fn switch_and_run(ctx: *mut u8, new_sp: usize, entry: extern "C" fn(*mut u8)) {
        // SAFETY: Caller guarantees `new_sp` is 16-byte aligned at the top of a mapped RW
        // segment, `ctx` remains live until `entry` returns, and `entry` catches all panics.
        unsafe {
            switch_and_run_naked(ctx, new_sp, entry);
        }
    }

    struct StackContext<F, R> {
        func: Option<F>,
        result: Option<std::thread::Result<R>>,
    }

    extern "C" fn run_on_new_stack<F, R>(ctx: *mut u8)
    where
        F: FnOnce() -> R,
    {
        let ctx_ptr = ctx.cast::<StackContext<F, R>>();
        // SAFETY: `ctx_ptr` points to a live `StackContext<F, R>` on the suspended caller stack;
        // no other code accesses it until `run_on_new_stack` returns.
        let func = unsafe { (*ctx_ptr).func.take() };
        if let Some(f) = func {
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
            // SAFETY: `ctx_ptr` remains exclusively accessible to this frame until return.
            unsafe {
                (*ctx_ptr).result = Some(res);
            }
        }
    }

    pub(super) fn grow<F: FnOnce() -> R, R>(f: F) -> R {
        let Some(segment) = take_segment() else {
            return f();
        };
        let new_sp = segment.seg_high & !15usize;
        let seg_bounds = (segment.seg_low, segment.seg_high);
        let prev_bounds = ACTIVE_BOUNDS.try_with(Cell::get).unwrap_or((0, 0));

        let mut ctx = StackContext {
            func: Some(f),
            result: None,
        };
        let guard = SegmentGuard {
            prev_bounds,
            segment: Some(segment),
        };
        ACTIVE_BOUNDS.try_with(|cell| cell.set(seg_bounds)).ok();
        STACK_GROW_COUNT.fetch_add(1, Ordering::Relaxed);

        // SAFETY: `new_sp` is the 16-byte-aligned top of `guard.segment`'s RW region, `ctx` lives
        // on this suspended frame until `switch_and_run` returns, and `run_on_new_stack` catches
        // all panics before returning across the `extern "C"` boundary.
        unsafe {
            switch_and_run(
                (&raw mut ctx).cast::<u8>(),
                new_sp,
                run_on_new_stack::<F, R>,
            );
        }

        // Restore caller `ACTIVE_BOUNDS` and return/unmap the segment before resuming any unwind.
        drop(guard);

        match ctx
            .result
            .take()
            .expect("stack trampoline returned without storing result")
        {
            Ok(value) => value,
            Err(payload) => std::panic::resume_unwind(payload),
        }
    }
}
