//! macOS memory-pressure monitor backed by GCD `DISPATCH_SOURCE_TYPE_MEMORYPRESSURE`.
//!
//! Tracks `NORMAL`, `WARN`, and `CRITICAL` kernel memory-pressure notifications into an atomic
//! flag for [`super::low_memory`] and wakes the event loop when pressure transitions into
//! `WARN` or `CRITICAL` (gated by [`super::PressureGate`]).

#![allow(unsafe_code)]

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::{
    DISPATCH_MEMORYPRESSURE_CRITICAL, DISPATCH_MEMORYPRESSURE_NORMAL,
    DISPATCH_MEMORYPRESSURE_WARN, PressureGate, WARNING_COOLDOWN, classify_macos_flags,
};

const DISPATCH_QUEUE_PRIORITY_DEFAULT: isize = 0;

#[link(name = "System", kind = "dylib")]
unsafe extern "C" {
    static _dispatch_source_type_memorypressure: u8;
    fn dispatch_get_global_queue(identifier: isize, flags: usize) -> *mut c_void;
    fn dispatch_source_create(
        source_type: *const c_void,
        handle: usize,
        mask: usize,
        queue: *mut c_void,
    ) -> *mut c_void;
    fn dispatch_set_context(object: *mut c_void, context: *mut c_void);
    fn dispatch_source_set_event_handler_f(
        source: *mut c_void,
        handler: extern "C" fn(*mut c_void),
    );
    fn dispatch_source_set_cancel_handler_f(
        source: *mut c_void,
        handler: extern "C" fn(*mut c_void),
    );
    fn dispatch_source_get_data(source: *mut c_void) -> usize;
    fn dispatch_resume(object: *mut c_void);
    fn dispatch_source_cancel(source: *mut c_void);
    fn dispatch_release(object: *mut c_void);
}

static LOW_MEMORY: AtomicBool = AtomicBool::new(false);
static CURRENT_LEVEL: AtomicU8 = AtomicU8::new(0);
static ACTIVE_GENERATION: Mutex<u64> = Mutex::new(0);

#[doc(hidden)] pub fn low_memory() -> bool {
    LOW_MEMORY.load(Ordering::Acquire)
}

#[doc(hidden)] pub fn current_level() -> super::MemoryPressure {
    match CURRENT_LEVEL.load(Ordering::Acquire) {
        2 => super::MemoryPressure::Critical,
        1 => super::MemoryPressure::Warning,
        _ => super::MemoryPressure::Normal,
    }
}

struct SourceContext {
    source: *mut c_void,
    generation: u64,
    gate: Mutex<PressureGate>,
    emit: Arc<dyn Fn() + Send + Sync>,
}

extern "C" fn on_memory_pressure(raw: *mut c_void) {
    if raw.is_null() {
        return;
    }
    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: `raw` is the live `Box<SourceContext>` installed by `MacMemoryPressureWatch::new`,
        // guaranteed valid until `on_cancel` runs after all event handlers complete.
        let ctx = unsafe { &*raw.cast::<SourceContext>() };
        if *ACTIVE_GENERATION.lock().unwrap_or_else(|e| e.into_inner()) != ctx.generation {
            return;
        }
        // SAFETY: `ctx.source` is the active dispatch source invoking this handler.
        let flags = unsafe { dispatch_source_get_data(ctx.source) };
        let Some(level) = classify_macos_flags(flags as u64) else {
            return;
        };
        let now = crate::time::now();
        let (outcome, effective_level) = {
            let mut gate = ctx.gate.lock().unwrap_or_else(|e| e.into_inner());
            let o = gate.observe(level, now);
            (o, gate.level())
        };
        let active = ACTIVE_GENERATION.lock().unwrap_or_else(|e| e.into_inner());
        if *active != ctx.generation {
            return;
        }
        LOW_MEMORY.store(outcome.low_memory, Ordering::Release);
        CURRENT_LEVEL.store(effective_level as u8, Ordering::Release);
        if outcome.fire_warning {
            (ctx.emit)();
        }
    }))
    .is_err()
    {
        eprintln!("rune: macOS memory-pressure handler panicked");
    }
}

extern "C" fn on_cancel(raw: *mut c_void) {
    if raw.is_null() {
        return;
    }
    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: libdispatch guarantees `on_cancel` runs exactly once after cancellation once no
        // event handler is executing, transferring ownership of the leaked `Box<SourceContext>` back.
        let ctx = unsafe { Box::from_raw(raw.cast::<SourceContext>()) };
        drop(ctx);
    }))
    .is_err()
    {
        eprintln!("rune: macOS memory-pressure cancel handler panicked");
    }
}

/// Active GCD `DISPATCH_SOURCE_TYPE_MEMORYPRESSURE` watcher. Cancels and releases the dispatch
/// source cleanly on `Drop`.
#[doc(hidden)] pub struct MacMemoryPressureWatch {
    source: *mut c_void,
}

impl MacMemoryPressureWatch {
    #[doc(hidden)] pub fn new(emit: Arc<dyn Fn() + Send + Sync>) -> Option<Self> {
        let mask = (DISPATCH_MEMORYPRESSURE_NORMAL
            | DISPATCH_MEMORYPRESSURE_WARN
            | DISPATCH_MEMORYPRESSURE_CRITICAL) as usize;
        // SAFETY: `dispatch_get_global_queue` returns a process-lifetime global queue;
        // `_dispatch_source_type_memorypressure` is libdispatch's static memory-pressure type.
        let source = unsafe {
            let queue = dispatch_get_global_queue(DISPATCH_QUEUE_PRIORITY_DEFAULT, 0);
            if queue.is_null() {
                return None;
            }
            dispatch_source_create(
                (&raw const _dispatch_source_type_memorypressure).cast::<c_void>(),
                0,
                mask,
                queue,
            )
        };
        if source.is_null() {
            return None;
        }
        let generation = {
            let mut active = ACTIVE_GENERATION.lock().unwrap_or_else(|e| e.into_inner());
            *active = active.wrapping_add(1);
            LOW_MEMORY.store(false, Ordering::Release);
            CURRENT_LEVEL.store(0, Ordering::Release);
            *active
        };
        let ctx = Box::into_raw(Box::new(SourceContext {
            source,
            generation,
            gate: Mutex::new(PressureGate::new(WARNING_COOLDOWN, Duration::ZERO)),
            emit,
        }));
        // SAFETY: `source` is a newly created suspended dispatch source owned by `Self`; setting
        // context, event handler, and cancel handler before `dispatch_resume` ensures `on_cancel`
        // reclaims `ctx` once `Drop` cancels and releases `source`.
        unsafe {
            dispatch_set_context(source, ctx.cast::<c_void>());
            dispatch_source_set_event_handler_f(source, on_memory_pressure);
            dispatch_source_set_cancel_handler_f(source, on_cancel);
            dispatch_resume(source);
        }
        Some(Self { source })
    }
}

impl Drop for MacMemoryPressureWatch {
    fn drop(&mut self) {
        {
            let mut active = ACTIVE_GENERATION.lock().unwrap_or_else(|e| e.into_inner());
            *active = active.wrapping_add(1);
            LOW_MEMORY.store(false, Ordering::Release);
            CURRENT_LEVEL.store(0, Ordering::Release);
        }
        // SAFETY: `self.source` was resumed in `new`; cancelling triggers `on_cancel` to free
        // `SourceContext` after any in-flight handler completes, and `dispatch_release` drops our
        // ownership reference.
        unsafe {
            dispatch_source_cancel(self.source);
            dispatch_release(self.source);
        }
    }
}
