//! Cross-thread UI-thread stack sampling for the opt-in stall watchdog (`App::on_stall`).
//!
//! # Safety invariants
//!
//! While the target thread is suspended, the sampler **never** allocates, acquires a userspace
//! lock, calls `dladdr`, enumerates loaded modules, or calls `RtlLookupFunctionEntry` /
//! `RtlVirtualUnwind`. The target thread may be stopped inside `malloc`, `dyld`, or the Windows
//! loader lock.
//!
//! - **macOS (`aarch64`, `x86_64`):** suspends the target Mach thread, re-checks `still()`, reads
//!   its register state, walks frame pointers within its recorded stack bounds using
//!   `vm_read_overwrite` (a direct kernel trap that fails cleanly on unmapped/guard pages instead
//!   of faulting), and resumes the thread via an RAII guard before resolving module metadata.
//! - **Windows (`x86_64`):** pre-allocates a 16-byte-aligned scratch buffer, suspends the target
//!   thread, re-checks `still()`, reads `CONTEXT`, copies `[rsp, stack_high)` with
//!   `ReadProcessMemory` (a direct `NtReadVirtualMemory` syscall), and resumes the thread via an
//!   RAII guard. Only after the thread is running again does it rebase stack pointers into the
//!   copy, unwind with `RtlLookupFunctionEntry` + `RtlVirtualUnwind`, and resolve module metadata.
//! - **Other targets:** clean no-op stub returning an empty frame list.

#![allow(unsafe_code)]

use crate::app::CrashFrame;

#[cfg(any(
    all(target_os = "macos", any(target_arch = "aarch64", target_arch = "x86_64")),
    all(target_os = "windows", target_arch = "x86_64"),
))]
const MAX_FRAMES: usize = 64;

#[cfg(any(
    all(target_os = "macos", any(target_arch = "aarch64", target_arch = "x86_64")),
    all(target_os = "windows", target_arch = "x86_64"),
))]
#[inline]
fn push_pc(pcs: &mut [usize; MAX_FRAMES], len: &mut usize, pc: usize) {
    if pc != 0 && *len < MAX_FRAMES && (*len == 0 || pcs[*len - 1] != pc) {
        pcs[*len] = pc;
        *len += 1;
    }
}

#[cfg(all(target_os = "macos", any(target_arch = "aarch64", target_arch = "x86_64")))]
mod imp {
    use std::ffi::c_void;
    use std::mem::size_of;

    use super::{CrashFrame, MAX_FRAMES, push_pc};

    type Port = u32;

    #[cfg(target_arch = "aarch64")]
    #[repr(C)]
    #[derive(Default)]
    struct ThreadState {
        x: [u64; 29],
        fp: u64,
        lr: u64,
        sp: u64,
        pc: u64,
        cpsr: u32,
        pad: u32,
    }

    #[cfg(target_arch = "aarch64")]
    const THREAD_STATE_FLAVOR: i32 = 6; // ARM_THREAD_STATE64

    #[cfg(target_arch = "x86_64")]
    #[repr(C)]
    #[derive(Default)]
    struct ThreadState {
        head: [u64; 6], // rax, rbx, rcx, rdx, rdi, rsi
        rbp: u64,
        mid: [u64; 9], // rsp, r8..r15
        rip: u64,
        tail: [u64; 4], // rflags, cs, fs, gs
    }

    #[cfg(target_arch = "x86_64")]
    const THREAD_STATE_FLAVOR: i32 = 4; // x86_THREAD_STATE64

    const THREAD_STATE_COUNT: u32 = (size_of::<ThreadState>() / 4) as u32;

    // Pointer authentication signs return addresses in arm64e system frameworks; user-space
    // virtual addresses fit in 47 bits.
    #[cfg(target_arch = "aarch64")]
    const ADDRESS_MASK: usize = (1 << 47) - 1;
    #[cfg(target_arch = "x86_64")]
    const ADDRESS_MASK: usize = usize::MAX;

    #[inline]
    const fn strip_pc(addr: usize) -> usize {
        addr & ADDRESS_MASK
    }

    unsafe extern "C" {
        static mach_task_self_: Port;
        fn mach_thread_self() -> Port;
        fn mach_port_deallocate(task: Port, name: Port) -> i32;
        fn thread_suspend(thread: Port) -> i32;
        fn thread_resume(thread: Port) -> i32;
        fn thread_get_state(thread: Port, flavor: i32, state: *mut u32, count: *mut u32) -> i32;
        fn vm_read_overwrite(
            target_task: Port,
            address: usize,
            size: usize,
            data: usize,
            outsize: *mut usize,
        ) -> i32;
        fn pthread_get_stackaddr_np(thread: libc::pthread_t) -> *mut c_void;
        fn pthread_get_stacksize_np(thread: libc::pthread_t) -> usize;
    }

    struct ResumeGuard(Port);

    impl Drop for ResumeGuard {
        fn drop(&mut self) {
            // SAFETY: Balances the successful `thread_suspend` that created this guard.
            unsafe {
                thread_resume(self.0);
            }
        }
    }

    /// Owned Mach thread send right and stack bounds for the watched UI thread.
    pub(crate) struct SampleTarget {
        task: Port,
        port: Port,
        pthread: usize,
        low: usize,
        high: usize,
    }

    impl Drop for SampleTarget {
        fn drop(&mut self) {
            // SAFETY: Releases the send right acquired by `mach_thread_self` in `current`.
            unsafe {
                mach_port_deallocate(self.task, self.port);
            }
        }
    }

    impl SampleTarget {
        /// Captures the calling thread as the sampling target.
        pub(crate) fn current() -> Option<Self> {
            // SAFETY: Plain queries of the calling thread and the process-lifetime
            // `mach_task_self_` port initialized by libSystem before `main`.
            unsafe {
                let me = libc::pthread_self();
                let high = pthread_get_stackaddr_np(me) as usize;
                let size = pthread_get_stacksize_np(me);
                if size == 0 || high <= size {
                    return None;
                }
                let port = mach_thread_self();
                if port == 0 {
                    return None;
                }
                Some(Self {
                    task: mach_task_self_,
                    port,
                    pthread: me as usize,
                    low: high - size,
                    high,
                })
            }
        }

        /// Samples the target thread's stack if `still()` holds while it is suspended, resumes it,
        /// and resolves the captured addresses into [`CrashFrame`]s.
        ///
        /// `still` runs while the target thread is suspended and must not allocate or take locks.
        pub(crate) fn sample_frames(&self, still: impl Fn() -> bool) -> Vec<CrashFrame> {
            let Some((pcs, len)) = self.sample_raw(&still) else {
                return Vec::new();
            };
            // Target thread is guaranteed resumed here; module enumeration is safe.
            crate::app::crash::resolve_frames(&pcs[..len])
        }

        fn sample_raw(&self, still: &impl Fn() -> bool) -> Option<([usize; MAX_FRAMES], usize)> {
            // SAFETY: `pthread_self` is a lock-free query of the calling thread.
            if unsafe { libc::pthread_self() } as usize == self.pthread {
                return None;
            }
            if !still() {
                return None;
            }
            // SAFETY: `self.port` is an owned send right for a thread in this process that is not
            // the caller. `ResumeGuard` resumes it on every exit path below.
            if unsafe { thread_suspend(self.port) } != 0 {
                return None;
            }
            let _resume = ResumeGuard(self.port);
            if !still() {
                return None;
            }
            let mut pcs = [0usize; MAX_FRAMES];
            let len = self.walk_suspended(&mut pcs)?;
            Some((pcs, len))
        }

        fn read_frame_pair(&self, fp: usize) -> Option<(usize, usize)> {
            const PAIR_BYTES: usize = size_of::<[usize; 2]>();
            if fp < self.low
                || !fp.is_multiple_of(8)
                || fp.checked_add(PAIR_BYTES).is_none_or(|end| end > self.high)
            {
                return None;
            }
            let mut pair = [0usize; 2];
            let mut out_size = 0usize;
            // SAFETY: `vm_read_overwrite` is a direct Mach kernel trap (no userspace allocation or
            // locks) copying `PAIR_BYTES` into our stack-local `pair`, returning an error instead
            // of faulting if `fp` touches an unmapped or guard page.
            let kr = unsafe {
                vm_read_overwrite(
                    self.task,
                    fp,
                    PAIR_BYTES,
                    pair.as_mut_ptr() as usize,
                    &mut out_size,
                )
            };
            if kr != 0 || out_size != PAIR_BYTES {
                return None;
            }
            Some((pair[0], pair[1]))
        }

        fn walk_suspended(&self, pcs: &mut [usize; MAX_FRAMES]) -> Option<usize> {
            let mut state = ThreadState::default();
            let mut count = THREAD_STATE_COUNT;
            // SAFETY: `state` is a live buffer of `count` 32-bit words matching
            // `THREAD_STATE_FLAVOR`, and `self.port` is currently suspended.
            let kr = unsafe {
                thread_get_state(
                    self.port,
                    THREAD_STATE_FLAVOR,
                    (&raw mut state).cast::<u32>(),
                    &mut count,
                )
            };
            if kr != 0 {
                return None;
            }

            #[cfg(target_arch = "aarch64")]
            let (pc, mut fp, lr) = (state.pc as usize, state.fp as usize, state.lr as usize);
            #[cfg(target_arch = "x86_64")]
            let (pc, mut fp, lr) = (state.rip as usize, state.rbp as usize, 0usize);

            let mut len = 0usize;
            push_pc(pcs, &mut len, strip_pc(pc));

            let first = self.read_frame_pair(fp);
            // A leaf function (such as a syscall stub) on aarch64 may not save a frame record and
            // returns through `lr`.
            let lr = strip_pc(lr);
            if lr != 0 && first.is_none_or(|(_, ret)| strip_pc(ret) != lr) {
                push_pc(pcs, &mut len, lr);
            }

            let mut cur = first;
            while let Some((next_fp, ret)) = cur {
                let ret = strip_pc(ret);
                if ret == 0 || len >= MAX_FRAMES {
                    break;
                }
                push_pc(pcs, &mut len, ret);
                if next_fp <= fp {
                    break;
                }
                fp = next_fp;
                cur = self.read_frame_pair(fp);
            }
            Some(len)
        }
    }

    #[cfg(test)]
    pub(crate) fn frame_matches_fn(frame: &CrashFrame, target_fn: usize) -> bool {
        use std::ffi::CStr;
        if frame.module.is_empty() || target_fn == 0 {
            return false;
        }
        // SAFETY: `Dl_info` holds plain pointers for which all-zeroes is valid.
        let mut target_info: libc::Dl_info = unsafe { std::mem::zeroed() };
        // SAFETY: Queries loaded image metadata on a normal test thread.
        if unsafe { libc::dladdr(target_fn as *const c_void, &mut target_info) } == 0
            || target_info.dli_fbase.is_null()
            || target_info.dli_saddr.is_null()
            || target_info.dli_fname.is_null()
        {
            return false;
        }
        // SAFETY: `dli_fname` is a NUL-terminated path owned by dyld.
        let fname = unsafe { CStr::from_ptr(target_info.dli_fname) }.to_string_lossy();
        let base_name = fname.rsplit('/').next().unwrap_or("");
        if base_name != frame.module {
            return false;
        }
        let Some(addr) = (target_info.dli_fbase as usize).checked_add(frame.offset as usize) else {
            return false;
        };
        // SAFETY: `Dl_info` holds plain pointers for which all-zeroes is valid.
        let mut frame_info: libc::Dl_info = unsafe { std::mem::zeroed() };
        // SAFETY: Queries loaded image metadata for the resolved frame address.
        if unsafe { libc::dladdr(addr as *const c_void, &mut frame_info) } == 0 {
            return false;
        }
        frame_info.dli_saddr == target_info.dli_saddr
    }
}

#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
mod imp {
    use std::ffi::c_void;
    use std::mem::{offset_of, size_of};
    use std::ptr;

    use rune_win32::Win32::Foundation::{CloseHandle, DuplicateHandle, HANDLE};

    use super::{CrashFrame, MAX_FRAMES, push_pc};

    const THREAD_SUSPEND_RESUME: u32 = 0x0002;
    const THREAD_GET_CONTEXT: u32 = 0x0008;
    const THREAD_QUERY_LIMITED_INFORMATION: u32 = 0x0800;
    const CONTEXT_AMD64: u32 = 0x0010_0000;
    const CONTEXT_FULL: u32 = CONTEXT_AMD64 | 0x0001 | 0x0002 | 0x0008;
    const UNW_FLAG_NHANDLER: u32 = 0;
    const INITIAL_STACK_COPY: usize = 256 * 1024;
    const MAX_STACK_COPY: usize = 4 * 1024 * 1024;

    #[repr(C, align(16))]
    #[derive(Clone, Copy)]
    struct Aligned16([u8; 16]);

    #[repr(C, align(16))]
    struct Context {
        p_home: [u64; 6],
        context_flags: u32,
        mx_csr: u32,
        seg: [u16; 6],
        e_flags: u32,
        dr: [u64; 6],
        gprs: [u64; 16], // rax, rcx, rdx, rbx, rsp, rbp, rsi, rdi, r8..r15
        rip: u64,
        flt_save: [u8; 512],
        vector_register: [u128; 26],
        vector_control: u64,
        debug_tail: [u64; 5],
    }

    const _: () = assert!(size_of::<Context>() == 1232);
    const _: () = assert!(offset_of!(Context, context_flags) == 0x30);
    const _: () = assert!(offset_of!(Context, gprs) == 0x78);
    const _: () = assert!(offset_of!(Context, rip) == 0xF8);

    const GPR_RSP: usize = 4;

    impl Context {
        fn zeroed() -> Self {
            // SAFETY: `Context` is a plain `#[repr(C)]` struct of integer/byte arrays.
            unsafe { std::mem::zeroed() }
        }
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct RuntimeFunction {
        begin_address: u32,
        end_address: u32,
        unwind_data: u32,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> HANDLE;
        fn GetCurrentThread() -> HANDLE;
        fn GetCurrentThreadId() -> u32;
        fn GetCurrentThreadStackLimits(low_limit: *mut usize, high_limit: *mut usize);
        fn SuspendThread(h_thread: HANDLE) -> u32;
        fn ResumeThread(h_thread: HANDLE) -> u32;
        fn GetThreadContext(h_thread: HANDLE, lp_context: *mut Context) -> i32;
        fn ReadProcessMemory(
            h_process: HANDLE,
            lp_base_address: *const c_void,
            lp_buffer: *mut c_void,
            n_size: usize,
            lp_number_of_bytes_read: *mut usize,
        ) -> i32;
        fn RtlLookupFunctionEntry(
            control_pc: u64,
            image_base: *mut u64,
            history_table: *mut c_void,
        ) -> *const RuntimeFunction;
        fn RtlVirtualUnwind(
            handler_type: u32,
            image_base: u64,
            control_pc: u64,
            function_entry: *const RuntimeFunction,
            context_record: *mut Context,
            handler_data: *mut *mut c_void,
            establisher_frame: *mut u64,
            context_pointers: *mut c_void,
        ) -> *mut c_void;
    }

    struct ResumeGuard(HANDLE);

    impl Drop for ResumeGuard {
        fn drop(&mut self) {
            // SAFETY: Balances the successful `SuspendThread` that created this guard.
            unsafe {
                ResumeThread(self.0);
            }
        }
    }

    enum CopyOutcome {
        Abort,
        NeedLarger(usize),
        Copied { orig_rsp: usize, len: usize, misalign: usize },
    }

    /// Owned Win32 thread handle and stack bounds for the watched UI thread.
    pub(crate) struct SampleTarget {
        handle: HANDLE,
        thread_id: u32,
        low: usize,
        high: usize,
    }

    // SAFETY: `handle` is an owned Win32 kernel handle duplicated for this process; it is safe to
    // pass to `SuspendThread`/`GetThreadContext`/`ResumeThread` from the watchdog thread, and is
    // closed strictly once in `Drop`.
    unsafe impl Send for SampleTarget {}
    // SAFETY: Same as `Send`; `SampleTarget` has no interior mutability.
    unsafe impl Sync for SampleTarget {}

    impl Drop for SampleTarget {
        fn drop(&mut self) {
            // SAFETY: Closes the duplicated thread handle created in `current`.
            unsafe {
                CloseHandle(self.handle);
            }
        }
    }

    impl SampleTarget {
        /// Captures the calling thread as the sampling target.
        pub(crate) fn current() -> Option<Self> {
            let mut low = 0usize;
            let mut high = 0usize;
            // SAFETY: Queries the calling thread's stack bounds into live stack locals.
            unsafe {
                GetCurrentThreadStackLimits(&mut low, &mut high);
            }
            if high <= low {
                return None;
            }
            let mut dup: HANDLE = ptr::null_mut();
            // SAFETY: Duplicates the calling thread's pseudo-handle into a real owned handle
            // scoped to this process with only the rights required for stack sampling.
            let ok = unsafe {
                let proc_handle = GetCurrentProcess();
                DuplicateHandle(
                    proc_handle,
                    GetCurrentThread(),
                    proc_handle,
                    &mut dup,
                    THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_QUERY_LIMITED_INFORMATION,
                    0,
                    0,
                )
            };
            if ok == 0 || dup.is_null() {
                return None;
            }
            // SAFETY: Lock-free query of the calling thread's OS ID.
            let thread_id = unsafe { GetCurrentThreadId() };
            Some(Self {
                handle: dup,
                thread_id,
                low,
                high,
            })
        }

        /// Samples the target thread's stack if `still()` holds while it is suspended, resumes it,
        /// unwinds the copied stack, and resolves the captured addresses into [`CrashFrame`]s.
        ///
        /// `still` runs while the target thread is suspended and must not allocate or take locks.
        pub(crate) fn sample_frames(&self, still: impl Fn() -> bool) -> Vec<CrashFrame> {
            let Some((pcs, len)) = self.sample_raw(&still) else {
                return Vec::new();
            };
            // Target thread is guaranteed resumed here; module enumeration is safe.
            crate::app::crash::resolve_frames(&pcs[..len])
        }

        fn sample_raw(&self, still: &impl Fn() -> bool) -> Option<([usize; MAX_FRAMES], usize)> {
            // SAFETY: Lock-free query of the calling thread's OS ID.
            if unsafe { GetCurrentThreadId() } == self.thread_id {
                return None;
            }
            if !still() {
                return None;
            }

            let mut cap = INITIAL_STACK_COPY.min(self.high.saturating_sub(self.low)).max(16);
            // SAFETY: `GetCurrentProcess` returns a pseudo-handle valid for this process.
            let proc_handle = unsafe { GetCurrentProcess() };

            for attempt in 0..2 {
                // Allocate strictly while the target thread is running. Leave 16 extra bytes so the
                // copy preserves `orig_rsp % 16` alignment for XMM unwind slots.
                let blocks = cap.div_ceil(16) + 1;
                let mut buf = vec![Aligned16([0u8; 16]); blocks];
                let buf_ptr = buf.as_mut_ptr().cast::<u8>();
                let mut ctx = Context::zeroed();
                ctx.context_flags = CONTEXT_FULL;
                let mut outcome = CopyOutcome::Abort;

                {
                    // SAFETY: `self.handle` refers to another thread in this process;
                    // `ResumeGuard` resumes it on every exit path.
                    if unsafe { SuspendThread(self.handle) } == u32::MAX {
                        return None;
                    }
                    let _resume = ResumeGuard(self.handle);
                    // SAFETY: `self.handle` is suspended and `ctx` is a 16-byte-aligned x64
                    // `CONTEXT` with `CONTEXT_FULL` set.
                    if still() && unsafe { GetThreadContext(self.handle, &mut ctx) } != 0 {
                        let rsp = ctx.gprs[GPR_RSP] as usize;
                        if rsp >= self.low && rsp < self.high && rsp.is_multiple_of(8) {
                            let needed = self.high - rsp;
                            if needed > cap {
                                outcome = CopyOutcome::NeedLarger(needed);
                            } else {
                                let misalign = rsp & 15;
                                let mut read = 0usize;
                                // SAFETY: `buf` holds at least `cap + 16` bytes and
                                // `misalign < 16`, so `buf_ptr.add(misalign)..+needed` is in
                                // bounds and writable. `ReadProcessMemory` is a direct
                                // `NtReadVirtualMemory` syscall (no userspace allocation or locks)
                                // and fails cleanly on unreadable or guard pages.
                                let ok = unsafe {
                                    ReadProcessMemory(
                                        proc_handle,
                                        rsp as *const c_void,
                                        buf_ptr.add(misalign).cast::<c_void>(),
                                        needed,
                                        &mut read,
                                    )
                                };
                                if ok != 0 && read == needed {
                                    outcome = CopyOutcome::Copied { orig_rsp: rsp, len: read, misalign };
                                }
                            }
                        }
                    }
                }
                // Target thread is running again before any reallocation or `Rtl*` unwind call.
                match outcome {
                    CopyOutcome::Abort => return None,
                    CopyOutcome::NeedLarger(needed) => {
                        if attempt == 0 && needed <= MAX_STACK_COPY && still() {
                            cap = needed;
                            continue;
                        }
                        return None;
                    }
                    CopyOutcome::Copied { orig_rsp, len, misalign } => {
                        return Some(unwind_copied_stack(&mut buf, misalign, orig_rsp, len, &mut ctx));
                    }
                }
            }
            None
        }
    }

    fn unwind_copied_stack(
        buf: &mut [Aligned16],
        misalign: usize,
        orig_rsp: usize,
        len: usize,
        ctx: &mut Context,
    ) -> ([usize; MAX_FRAMES], usize) {
        let total_bytes = buf.len() * 16;
        // SAFETY: `Aligned16` is `#[repr(C, align(16))]` wrapping `[u8; 16]` with no padding.
        let raw_bytes =
            unsafe { std::slice::from_raw_parts_mut(buf.as_mut_ptr().cast::<u8>(), total_bytes) };
        let copy = &mut raw_bytes[misalign..misalign + len];
        let copy_base = copy.as_ptr() as usize;
        let copy_end = copy_base + len;
        let orig_end = orig_rsp + len;

        let rebase = |val: u64| -> u64 {
            let v = val as usize;
            if v >= orig_rsp && v < orig_end {
                (copy_base + (v - orig_rsp)) as u64
            } else {
                val
            }
        };

        // Rebase saved frame pointers inside the copied stack and in GPRs (never `rip`) so
        // `UWOP_SET_FPREG` stays inside `copy` rather than reading the now-running UI stack.
        for chunk in copy.chunks_exact_mut(8) {
            let mut word = [0u8; 8];
            word.copy_from_slice(chunk);
            let val = u64::from_ne_bytes(word);
            let mapped = rebase(val);
            if mapped != val {
                chunk.copy_from_slice(&mapped.to_ne_bytes());
            }
        }
        for reg in &mut ctx.gprs {
            *reg = rebase(*reg);
        }

        let mut pcs = [0usize; MAX_FRAMES];
        let mut count = 0usize;
        while count < MAX_FRAMES {
            let rip = ctx.rip;
            if rip == 0 {
                break;
            }
            push_pc(&mut pcs, &mut count, rip as usize);

            let rsp = ctx.gprs[GPR_RSP] as usize;
            if rsp < copy_base
                || !rsp.is_multiple_of(8)
                || rsp.checked_add(8).is_none_or(|end| end > copy_end)
            {
                break;
            }

            let mut image_base = 0u64;
            // SAFETY: Target thread is resumed, so `RtlLookupFunctionEntry` may safely acquire the
            // OS function-table lock without deadlocking.
            let rf = unsafe { RtlLookupFunctionEntry(rip, &mut image_base, ptr::null_mut()) };
            if rf.is_null() {
                // Leaf function: return address sits directly at `[rsp]`.
                let off = rsp - copy_base;
                let mut word = [0u8; 8];
                word.copy_from_slice(&copy[off..off + 8]);
                let ret = u64::from_ne_bytes(word);
                if ret == 0 {
                    break;
                }
                ctx.rip = ret;
                ctx.gprs[GPR_RSP] = (rsp + 8) as u64;
                continue;
            }

            // SAFETY: `rf` is a non-null `RUNTIME_FUNCTION` returned by `RtlLookupFunctionEntry`
            // for `image_base`.
            let entry = unsafe { *rf };
            if !frame_reg_in_bounds(image_base, rip, entry, ctx, copy_base, copy_end) {
                break;
            }

            let mut handler_data: *mut c_void = ptr::null_mut();
            let mut establisher_frame = 0u64;
            // SAFETY: `UNW_FLAG_NHANDLER` simulates unwind codes without invoking handlers; `ctx`
            // is 16-byte aligned and its stack/frame pointers point into our live `copy` buffer.
            unsafe {
                RtlVirtualUnwind(
                    UNW_FLAG_NHANDLER,
                    image_base,
                    rip,
                    rf,
                    ctx,
                    &mut handler_data,
                    &mut establisher_frame,
                    ptr::null_mut(),
                );
            }
            let new_rsp = ctx.gprs[GPR_RSP] as usize;
            if ctx.rip == 0 || new_rsp < rsp || new_rsp > copy_end {
                break;
            }
            if new_rsp == rsp && ctx.rip == rip {
                break;
            }
        }
        (pcs, count)
    }

    fn frame_reg_in_bounds(
        image_base: u64,
        rip: u64,
        entry: RuntimeFunction,
        ctx: &Context,
        copy_base: usize,
        copy_end: usize,
    ) -> bool {
        if image_base == 0 || (entry.unwind_data & 1) != 0 {
            return true;
        }
        let Some(info_addr) = image_base.checked_add(u64::from(entry.unwind_data)) else {
            return false;
        };
        // SAFETY: `UNWIND_INFO` starts with a 4-byte header inside the mapped PE image's `.xdata`
        // referenced by `RtlLookupFunctionEntry`.
        let hdr = unsafe { ptr::read_unaligned(info_addr as *const [u8; 4]) };
        let prolog_size = u64::from(hdr[1]);
        let frame_reg = usize::from(hdr[3] & 0x0F);
        let frame_off = usize::from(hdr[3] >> 4) * 16;
        if frame_reg == 0 || frame_reg >= ctx.gprs.len() {
            return true;
        }
        let fn_start = image_base.saturating_add(u64::from(entry.begin_address));
        if rip.saturating_sub(fn_start) < prolog_size {
            return true;
        }
        let reg_val = ctx.gprs[frame_reg] as usize;
        let Some(base) = reg_val.checked_sub(frame_off) else {
            return false;
        };
        base >= copy_base && base < copy_end && reg_val <= copy_end
    }

    #[cfg(test)]
    pub(crate) fn frame_matches_fn(frame: &CrashFrame, target_fn: usize) -> bool {
        use rune_win32::Win32::Foundation::HMODULE;
        use rune_win32::Win32::System::LibraryLoader::GetModuleFileNameW;

        if frame.module.is_empty() || target_fn == 0 {
            return false;
        }
        let mut image_base = 0u64;
        // SAFETY: Queries the PE unwind table for `target_fn` on a normal test thread.
        let rf = unsafe { RtlLookupFunctionEntry(target_fn as u64, &mut image_base, ptr::null_mut()) };
        if rf.is_null() || image_base == 0 {
            return false;
        }
        // SAFETY: `rf` is non-null and owned by the mapped PE image.
        let entry = unsafe { *rf };
        let mut name_wide = [0u16; 512];
        // SAFETY: `image_base` is the `HMODULE` of the loaded PE image containing `target_fn`.
        let n = unsafe {
            GetModuleFileNameW(
                image_base as usize as HMODULE,
                name_wide.as_mut_ptr(),
                name_wide.len() as u32,
            )
        } as usize;
        let full = String::from_utf16_lossy(&name_wide[..n.min(name_wide.len())]);
        let base_name = full.rsplit(['\\', '/']).next().unwrap_or("");
        if !base_name.eq_ignore_ascii_case(&frame.module) {
            return false;
        }
        frame.offset >= u64::from(entry.begin_address)
            && frame.offset < u64::from(entry.end_address)
    }
}

#[cfg(not(any(
    all(target_os = "macos", any(target_arch = "aarch64", target_arch = "x86_64")),
    all(target_os = "windows", target_arch = "x86_64"),
)))]
mod imp {
    use super::CrashFrame;

    pub(crate) struct SampleTarget;

    impl SampleTarget {
        pub(crate) fn current() -> Option<Self> {
            None
        }

        pub(crate) fn sample_frames(&self, _still: impl Fn() -> bool) -> Vec<CrashFrame> {
            Vec::new()
        }
    }
}

pub(crate) use imp::SampleTarget;

#[cfg(all(
    test,
    any(
        all(target_os = "macos", any(target_arch = "aarch64", target_arch = "x86_64")),
        all(target_os = "windows", target_arch = "x86_64"),
    )
))]
pub(crate) use imp::frame_matches_fn;
