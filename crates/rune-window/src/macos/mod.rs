//! Native macOS AppKit windowing backend (`rune-objc`).

#![allow(unsafe_code)]

pub(crate) mod a11y;
pub(crate) mod activation;
pub(crate) mod app;
pub(crate) mod appearance_observer;
pub(crate) mod cursor;
pub(crate) mod drag;
pub(crate) mod event_loop;
pub(crate) mod fullscreen;
pub(crate) mod gestures;
pub(crate) mod hooks;
pub(crate) mod ime;
pub(crate) mod initial_frame;
pub(crate) mod keyboard;
pub(crate) mod menu;
pub(crate) mod monitor;
pub(crate) mod objc;
pub(crate) mod occlusion;
pub(crate) mod quit_key;
pub(crate) mod send_event;
pub(crate) mod view;
pub(crate) mod view_ime;
pub(crate) mod window;
pub(crate) mod window_delegate;
pub(crate) mod work_interval;

#[cfg(test)]
mod activation_tests;
#[cfg(test)]
mod cursor_tests;
#[cfg(test)]
mod event_loop_tests;
#[cfg(test)]
mod fullscreen_tests;
#[cfg(test)]
mod ime_tests;
#[cfg(test)]
mod tests;

use std::any::Any;
use std::ffi::c_void;
use std::marker::PhantomData;
use std::mem::ManuallyDrop;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};

use rune_objc::foundation::NSThread;

use crate::event::DeviceId;
use crate::event_loop::{EventLoop, EventLoopError};
use crate::platform::macos::MacOSEventLoopConfig;

/// Fixed input device identifier emitted by the macOS AppKit backend.
pub(crate) const DEVICE_ID: DeviceId = DeviceId(0);

/// Crate-internal zero-sized, `!Send + !Sync` witness proving the current thread is the macOS
/// AppKit main thread, backed by `NSThread::is_main_thread()`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct MainThreadMarker(PhantomData<*const ()>);

impl MainThreadMarker {
    #[inline]
    pub(crate) fn new() -> Option<Self> {
        NSThread::is_main_thread().then_some(Self(PhantomData))
    }

    /// Creates a witness without re-checking `NSThread::is_main_thread()`.
    ///
    /// # Safety
    ///
    /// Caller must currently execute on the macOS AppKit main thread.
    #[inline]
    pub(crate) unsafe fn new_unchecked() -> Self {
        debug_assert!(NSThread::is_main_thread(), "must execute on the macOS main thread");
        Self(PhantomData)
    }
}

/// Builds a native macOS AppKit [`EventLoop<T>`] from `config`.
pub(crate) fn build_event_loop<T: Send + 'static>(
    config: &MacOSEventLoopConfig,
) -> Result<EventLoop<T>, EventLoopError> {
    let inner = event_loop::MacOsEventLoop::new(config)?;
    Ok(EventLoop::from_inner(inner))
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

/// Minimal macOS C FFI declarations not exposed directly by `rune-objc`.
#[allow(clashing_extern_declarations)]
pub(crate) mod ffi {
    use std::cell::UnsafeCell;
    use std::ffi::{c_double, c_void};
    use std::marker::{PhantomData, PhantomPinned};

    use rune_objc::cf::{
        Boolean, CFAllocatorRef, CFHashCode, CFIndex, CFOptionFlags, CFRunLoopMode, CFRunLoopRef,
        CFStringRef,
    };
    use rune_objc::core_graphics::CGDirectDisplayID;
    #[cfg(feature = "apple-private-apis")]
    use rune_objc::{AnyObject, NSInteger};
    use rune_objc::{Class, Imp, Method, RefType, Sel};

    type Opaque = UnsafeCell<PhantomData<(*const UnsafeCell<()>, PhantomPinned)>>;

    #[repr(C)]
    pub struct CFUUID {
        _priv: [u8; 0],
        _opaque: Opaque,
    }
    // SAFETY: `CFUUID` is a `#[repr(C)]` align-1 zero-sized opaque CoreFoundation wrapper.
    unsafe impl RefType for CFUUID {}

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct CFUUIDBytes {
        pub byte0: u8,
        pub byte1: u8,
        pub byte2: u8,
        pub byte3: u8,
        pub byte4: u8,
        pub byte5: u8,
        pub byte6: u8,
        pub byte7: u8,
        pub byte8: u8,
        pub byte9: u8,
        pub byte10: u8,
        pub byte11: u8,
        pub byte12: u8,
        pub byte13: u8,
        pub byte14: u8,
        pub byte15: u8,
    }

    #[repr(C)]
    pub struct CFRunLoopObserver {
        _priv: [u8; 0],
        _opaque: Opaque,
    }
    // SAFETY: `CFRunLoopObserver` is an align-1 zero-sized opaque CoreFoundation wrapper.
    unsafe impl RefType for CFRunLoopObserver {}

    #[repr(C)]
    pub struct CFRunLoopSource {
        _priv: [u8; 0],
        _opaque: Opaque,
    }
    // SAFETY: `CFRunLoopSource` is an align-1 zero-sized opaque CoreFoundation wrapper.
    unsafe impl RefType for CFRunLoopSource {}

    #[repr(C)]
    pub struct CFRunLoopTimer {
        _priv: [u8; 0],
        _opaque: Opaque,
    }
    // SAFETY: `CFRunLoopTimer` is an align-1 zero-sized opaque CoreFoundation wrapper.
    unsafe impl RefType for CFRunLoopTimer {}

    pub const K_CF_RUN_LOOP_BEFORE_WAITING: CFOptionFlags = 1 << 5;
    pub const K_CF_RUN_LOOP_AFTER_WAITING: CFOptionFlags = 1 << 6;
    pub const K_CF_RUN_LOOP_EXIT: CFOptionFlags = 1 << 7;

    pub type CFRunLoopObserverCallBack =
        Option<unsafe extern "C-unwind" fn(*const CFRunLoopObserver, CFOptionFlags, *mut c_void)>;
    pub type CFRunLoopTimerCallBack =
        Option<unsafe extern "C-unwind" fn(*const CFRunLoopTimer, *mut c_void)>;

    #[repr(C)]
    #[allow(non_snake_case)]
    pub struct CFRunLoopObserverContext {
        pub version: CFIndex,
        pub info: *mut c_void,
        pub retain: Option<unsafe extern "C-unwind" fn(*const c_void) -> *const c_void>,
        pub release: Option<unsafe extern "C-unwind" fn(*const c_void)>,
        pub copyDescription: Option<unsafe extern "C-unwind" fn(*const c_void) -> CFStringRef>,
    }

    #[repr(C)]
    #[allow(non_snake_case)]
    pub struct CFRunLoopSourceContext {
        pub version: CFIndex,
        pub info: *mut c_void,
        pub retain: Option<unsafe extern "C-unwind" fn(*const c_void) -> *const c_void>,
        pub release: Option<unsafe extern "C-unwind" fn(*const c_void)>,
        pub copyDescription: Option<unsafe extern "C-unwind" fn(*const c_void) -> CFStringRef>,
        pub equal: Option<unsafe extern "C-unwind" fn(*const c_void, *const c_void) -> Boolean>,
        pub hash: Option<unsafe extern "C-unwind" fn(*const c_void) -> CFHashCode>,
        pub schedule: Option<unsafe extern "C-unwind" fn(*mut c_void, CFRunLoopRef, CFRunLoopMode)>,
        pub cancel: Option<unsafe extern "C-unwind" fn(*mut c_void, CFRunLoopRef, CFRunLoopMode)>,
        pub perform: Option<unsafe extern "C-unwind" fn(*mut c_void)>,
    }

    #[link(name = "System", kind = "dylib")]
    unsafe extern "C" {
        pub static _dispatch_main_q: u8;
        pub fn dispatch_sync_f(
            queue: *const u8,
            context: *mut c_void,
            work: extern "C" fn(*mut c_void),
        );
        pub fn dispatch_async_f(
            queue: *const u8,
            context: *mut c_void,
            work: extern "C" fn(*mut c_void),
        );
        #[cfg(test)]
        pub fn free(ptr: *mut c_void);
    }

    #[link(name = "objc", kind = "dylib")]
    unsafe extern "C" {
        pub fn class_getInstanceMethod(cls: *const Class, sel: Sel) -> *mut Method;
        pub fn method_setImplementation(method: *mut Method, imp: Imp) -> Imp;
        #[cfg(test)]
        pub fn class_copyMethodList(cls: *const Class, out_count: *mut u32) -> *mut *mut Method;
        #[cfg(test)]
        pub fn method_getName(method: *const Method) -> Sel;
        #[cfg(test)]
        pub fn method_getTypeEncoding(method: *const Method) -> *const std::ffi::c_char;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C-unwind" {
        pub fn CFAbsoluteTimeGetCurrent() -> c_double;
        pub fn CFUUIDGetUUIDBytes(uuid: *const CFUUID) -> CFUUIDBytes;
        pub fn CFRunLoopPerformBlock(rl: CFRunLoopRef, mode: *const c_void, block: *const c_void);
        pub fn CFRunLoopObserverCreate(
            allocator: CFAllocatorRef,
            activities: CFOptionFlags,
            repeats: Boolean,
            order: CFIndex,
            callout: CFRunLoopObserverCallBack,
            context: *mut CFRunLoopObserverContext,
        ) -> *const CFRunLoopObserver;
        pub fn CFRunLoopAddObserver(
            rl: CFRunLoopRef,
            observer: *const CFRunLoopObserver,
            mode: CFRunLoopMode,
        );
        pub fn CFRunLoopRemoveObserver(
            rl: CFRunLoopRef,
            observer: *const CFRunLoopObserver,
            mode: CFRunLoopMode,
        );
        pub fn CFRunLoopObserverInvalidate(observer: *const CFRunLoopObserver);
        pub fn CFRunLoopSourceCreate(
            allocator: CFAllocatorRef,
            order: CFIndex,
            context: *mut CFRunLoopSourceContext,
        ) -> *const CFRunLoopSource;
        pub fn CFRunLoopAddSource(
            rl: CFRunLoopRef,
            source: *const CFRunLoopSource,
            mode: CFRunLoopMode,
        );
        pub fn CFRunLoopSourceSignal(source: *const CFRunLoopSource);
        pub fn CFRunLoopSourceInvalidate(source: *const CFRunLoopSource);
        pub fn CFRunLoopTimerCreate(
            allocator: CFAllocatorRef,
            fire_date: c_double,
            interval: c_double,
            flags: CFOptionFlags,
            order: CFIndex,
            callout: CFRunLoopTimerCallBack,
            context: *mut c_void,
        ) -> *const CFRunLoopTimer;
        pub fn CFRunLoopAddTimer(
            rl: CFRunLoopRef,
            timer: *const CFRunLoopTimer,
            mode: CFRunLoopMode,
        );
        pub fn CFRunLoopTimerSetNextFireDate(timer: *const CFRunLoopTimer, fire_date: c_double);
        pub fn CFRunLoopTimerInvalidate(timer: *const CFRunLoopTimer);
    }

    #[link(name = "ApplicationServices", kind = "framework")]
    unsafe extern "C" {
        pub fn CGDisplayCreateUUIDFromDisplayID(display: CGDirectDisplayID) -> *const CFUUID;
        pub fn CGDisplayGetDisplayIDFromUUID(uuid: *const CFUUID) -> CGDirectDisplayID;
    }

    #[cfg(feature = "apple-private-apis")]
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
        pub static kTISPropertyUnicodeKeyLayoutData: CFStringRef;
        pub fn TISGetInputSourceProperty(
            input_source: TISInputSourceRef,
            property_key: CFStringRef,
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
