//! Native macOS AppKit windowing backend (`objc2 0.6` / `objc2-app-kit 0.3`).

#![allow(unsafe_code)]

pub(crate) mod a11y;
pub(crate) mod app;
pub(crate) mod cursor;
pub(crate) mod event_loop;
pub(crate) mod fullscreen;
pub(crate) mod gestures;
pub(crate) mod hooks;
pub(crate) mod keyboard;
pub(crate) mod monitor;
pub(crate) mod view;
pub(crate) mod view_ime;
pub(crate) mod window;
pub(crate) mod window_delegate;

#[cfg(test)]
mod tests;

use std::any::Any;
use std::ffi::c_void;
use std::marker::PhantomData;
use std::mem::ManuallyDrop;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};

use objc2::MainThreadMarker;

use crate::event::DeviceId;
use crate::event_loop::{EventLoop, EventLoopError};
use crate::platform::macos::MacOSEventLoopConfig;

/// Fixed input device identifier emitted by the macOS AppKit backend.
pub(crate) const DEVICE_ID: DeviceId = DeviceId(0);

/// Builds a native macOS AppKit [`EventLoop<T>`] from `config`.
pub(crate) fn build_event_loop<T: Send + 'static>(
    config: &MacOSEventLoopConfig,
) -> Result<EventLoop<T>, EventLoopError> {
    let inner = event_loop::MacOsEventLoop::new(config)?;
    Ok(EventLoop::from_platform(Box::new(inner)))
}

/// Executes `f` synchronously on the AppKit main thread.
///
/// When already on the main thread, `f` runs inline with zero dispatch overhead. Off the main
/// thread, `f` is dispatched synchronously to libdispatch's main queue (`_dispatch_main_q`) and
/// any panic is captured and resumed on the calling thread rather than unwinding across C FFI.
pub(crate) fn run_on_main<R: Send, F: FnOnce(MainThreadMarker) -> R + Send>(f: F) -> R {
    if let Some(mtm) = MainThreadMarker::new() {
        return f(mtm);
    }

    #[repr(C)]
    struct Context<F, R> {
        func: Option<F>,
        result: Option<Result<R, Box<dyn Any + Send + 'static>>>,
    }

    extern "C" fn trampoline<F, R>(raw: *mut c_void)
    where
        F: FnOnce(MainThreadMarker) -> R + Send,
        R: Send,
    {
        // SAFETY: `raw` points to a stack-pinned `Context<F, R>` alive for the full duration of
        // `dispatch_sync_f`, and this callback executes exclusively on the main queue.
        let ctx = unsafe { &mut *raw.cast::<Context<F, R>>() };
        let res = catch_unwind(AssertUnwindSafe(|| {
            let mtm = MainThreadMarker::new().expect("dispatch main queue must be main thread");
            let func = ctx.func.take().expect("dispatch trampoline called once");
            func(mtm)
        }));
        ctx.result = Some(res);
    }

    let mut ctx = Context { func: Some(f), result: None };
    // SAFETY: `dispatch_sync_f` blocks until `trampoline` returns, so `&raw mut ctx` remains valid
    // throughout. `_dispatch_main_q` is libSystem's static main queue symbol.
    unsafe {
        ffi::dispatch_sync_f(
            &raw const ffi::_dispatch_main_q,
            (&raw mut ctx).cast::<c_void>(),
            trampoline::<F, R>,
        );
    }

    match ctx.result.expect("dispatch_sync_f must run trampoline") {
        Ok(val) => val,
        Err(payload) => resume_unwind(payload),
    }
}

/// Value bound to the macOS main thread whose `Send + Sync` access is mediated via [`run_on_main`].
pub(crate) struct MainThreadBound<T> {
    value: ManuallyDrop<T>,
    _not_send: PhantomData<*const ()>,
}

// SAFETY: Access to the inner `T` is only permitted on the main thread (verified by
// `MainThreadMarker` or `run_on_main`), and `Drop` runs on the main thread.
unsafe impl<T> Send for MainThreadBound<T> {}
// SAFETY: Shared references only touch `T` on the main thread via `MainThreadMarker` or
// `run_on_main`, preventing concurrent cross-thread access.
unsafe impl<T> Sync for MainThreadBound<T> {}

impl<T> MainThreadBound<T> {
    #[inline]
    pub(crate) fn new(value: T, _mtm: MainThreadMarker) -> Self {
        Self { value: ManuallyDrop::new(value), _not_send: PhantomData }
    }

    #[inline]
    pub(crate) fn get(&self, _mtm: MainThreadMarker) -> &T {
        &self.value
    }

    pub(crate) fn get_on_main<R: Send>(&self, f: impl FnOnce(&T) -> R + Send) -> R {
        if let Some(mtm) = MainThreadMarker::new() {
            return f(self.get(mtm));
        }
        struct SendPtr<T>(*const T);
        // SAFETY: `self` remains borrowed for the synchronous `run_on_main` call, and `ptr` is
        // dereferenced strictly on the main thread inside `run_on_main`.
        unsafe impl<T> Send for SendPtr<T> {}
        let ptr = SendPtr(&*self.value as *const T);
        run_on_main(move |_mtm| {
            let p = ptr;
            // SAFETY: `self` is alive on the caller's stack while `run_on_main` blocks, and we are
            // now executing on the main thread.
            f(unsafe { &*p.0 })
        })
    }
}

impl<T> Drop for MainThreadBound<T> {
    fn drop(&mut self) {
        if MainThreadMarker::new().is_some() {
            // SAFETY: On the main thread; `self.value` is dropped once here.
            unsafe { ManuallyDrop::drop(&mut self.value) };
        } else {
            struct DropPtr<T>(*mut ManuallyDrop<T>);
            // SAFETY: Transferred to the main thread synchronously for drop while `self` is pinned
            // on the caller's stack.
            unsafe impl<T> Send for DropPtr<T> {}
            let ptr = DropPtr(&raw mut self.value);
            run_on_main(move |_mtm| {
                let p = ptr;
                // SAFETY: Executing on the main thread while caller blocks in `Drop::drop`.
                unsafe { ManuallyDrop::drop(&mut *p.0) };
            });
        }
    }
}

/// Minimal macOS C FFI declarations not yet exposed in `objc2-*` crates.
pub(crate) mod ffi {
    use std::ffi::c_void;
    use std::ptr::NonNull;

    use objc2::ffi::NSInteger;
    use objc2::runtime::AnyObject;
    use objc2_core_foundation::{CFString, CFUUID};
    use objc2_core_graphics::CGDirectDisplayID;

    unsafe extern "C" {
        pub static _dispatch_main_q: c_void;
        pub fn dispatch_sync_f(
            queue: *const c_void,
            context: *mut c_void,
            work: extern "C" fn(*mut c_void),
        );
    }

    #[link(name = "ApplicationServices", kind = "framework")]
    unsafe extern "C" {
        pub fn CGDisplayCreateUUIDFromDisplayID(
            display: CGDirectDisplayID,
        ) -> Option<NonNull<CFUUID>>;
        pub fn CGDisplayGetDisplayIDFromUUID(uuid: &CFUUID) -> CGDirectDisplayID;
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        pub fn CGSMainConnectionID() -> *mut AnyObject;
        pub fn CGSSetWindowBackgroundBlurRadius(
            connection_id: *mut AnyObject,
            window_id: NSInteger,
            radius: i64,
        ) -> i32;
    }

    pub const K_CV_TIME_IS_INDEFINITE: i32 = 1 << 0;
    pub const K_CV_RETURN_SUCCESS: i32 = 0;

    #[repr(C)]
    #[derive(Debug, Clone, Copy)]
    pub struct CVTime {
        pub time_value: i64,
        pub time_scale: i32,
        pub flags: i32,
    }

    pub type CVDisplayLinkRef = *mut c_void;

    #[link(name = "CoreVideo", kind = "framework")]
    unsafe extern "C" {
        pub fn CVDisplayLinkCreateWithCGDisplay(
            display_id: CGDirectDisplayID,
            display_link_out: *mut CVDisplayLinkRef,
        ) -> i32;
        pub fn CVDisplayLinkGetNominalOutputVideoRefreshPeriod(
            display_link: CVDisplayLinkRef,
        ) -> CVTime;
        pub fn CVDisplayLinkRelease(display_link: CVDisplayLinkRef);
    }

    #[repr(transparent)]
    pub struct TISInputSource(c_void);
    pub type TISInputSourceRef = *mut TISInputSource;

    #[repr(transparent)]
    pub struct UCKeyboardLayout(c_void);

    pub type OptionBits = u32;
    pub type UniCharCount = std::os::raw::c_ulong;
    pub type UniChar = std::os::raw::c_ushort;
    pub type OSStatus = i32;

    pub const K_UC_KEY_ACTION_DISPLAY: u16 = 3;
    pub const K_UC_KEY_TRANSLATE_NO_DEAD_KEYS_MASK: OptionBits = 1;

    #[link(name = "Carbon", kind = "framework")]
    unsafe extern "C" {
        pub static kTISPropertyUnicodeKeyLayoutData: Option<&'static CFString>;
        pub fn TISGetInputSourceProperty(
            input_source: TISInputSourceRef,
            property_key: Option<&CFString>,
        ) -> *mut c_void;
        pub fn TISCopyCurrentKeyboardLayoutInputSource() -> TISInputSourceRef;
        pub fn LMGetKbdType() -> u8;
        pub fn UCKeyTranslate(
            key_layout_ptr: *const UCKeyboardLayout,
            virtual_key_code: u16,
            key_action: u16,
            modifier_key_state: u32,
            keyboard_type: u32,
            key_translate_options: OptionBits,
            dead_key_state: *mut u32,
            max_string_length: UniCharCount,
            actual_string_length: *mut UniCharCount,
            unicode_string: *mut UniChar,
        ) -> OSStatus;
    }
}