//! macOS and iOS 12/24-hour preference reader via `NSDateFormatter.dateFormatFromTemplate("j", ...)`
//! and live `NSNotificationCenter` observers for `NSCurrentLocaleDidChangeNotification` and
//! `NSSystemClockDidChangeNotification`.

#![allow(unsafe_code)]

use std::cell::Cell;
use std::ptr::NonNull;
#[cfg(target_os = "macos")]
use std::sync::{Arc, Weak};
use std::sync::{
    Mutex,
    atomic::{AtomicU8, Ordering},
};

use rune_objc::foundation::{
    NSCurrentLocaleDidChangeNotification, NSNotification, NSNotificationCenter, NSOperationQueue,
    NSSystemClockDidChangeNotification, NSThread,
};
use rune_objc::{AnyObject, NSString, RcBlock, Retained, autoreleasepool, lookup_class, msg_send};
#[cfg(target_os = "macos")]
use winit::window::Window;

use rune_core::HourCycle;

use super::{UNSET, decode, encode};

static CACHED: AtomicU8 = AtomicU8::new(UNSET);
#[cfg(target_os = "macos")]
static WINDOWS: Mutex<Vec<Weak<Window>>> = Mutex::new(Vec::new());
#[cfg(target_os = "ios")]
static WAKERS: Mutex<Vec<crate::Waker>> = Mutex::new(Vec::new());

/// Reads Apple's live 12/24-hour preference via
/// `+[NSDateFormatter dateFormatFromTemplate:@"j" options:0 locale:[NSLocale autoupdatingCurrentLocale]]`.
///
/// Reflects both the user's region default and the explicit System Settings / Settings "24-Hour
/// Time" switch. Safe to call from any thread.
fn read_apple_hour_cycle() -> Option<HourCycle> {
    autoreleasepool(|| {
        let formatter_cls = lookup_class(c"NSDateFormatter")?;
        let locale_cls = lookup_class(c"NSLocale")?;
        // SAFETY: `+[NSLocale autoupdatingCurrentLocale]` is a thread-safe Foundation class
        // method returning a `+0` autoreleased `NSLocale`, retained inside this pool.
        let locale_raw: *mut AnyObject =
            unsafe { msg_send![locale_cls, autoupdatingCurrentLocale] };
        // SAFETY: `locale_raw` is null or a valid `NSLocale` returned by Foundation above.
        let locale = unsafe { Retained::retain_raw(locale_raw) }?;
        let template = NSString::from_str("j");
        // SAFETY: `+[NSDateFormatter dateFormatFromTemplate:options:locale:]` takes
        // `(NSString *, NSUInteger, NSLocale *)` and returns an autoreleased nullable `NSString *`,
        // copied to UTF-8 while inside this autorelease pool.
        let pattern: *const AnyObject = unsafe {
            msg_send![
                formatter_cls,
                dateFormatFromTemplate: template.as_objc_ptr(),
                options: 0usize,
                locale: locale.as_ptr()
            ]
        };
        if pattern.is_null() {
            return None;
        }
        // SAFETY: `pattern` is a non-null autoreleased `NSString *` live in this pool.
        let text = unsafe { NSString::read_ptr(pattern) };
        rune_core::hour_cycle::from_apple_format_template(&text)
    })
}

#[doc(hidden)] pub fn current() -> HourCycle {
    let cycle = read_apple_hour_cycle().unwrap_or(HourCycle::H24);
    CACHED.store(encode(cycle), Ordering::Release);
    cycle
}

#[doc(hidden)] pub fn cached() -> HourCycle {
    decode(CACHED.load(Ordering::Acquire)).unwrap_or_else(current)
}

#[doc(hidden)] pub fn is_cached() -> bool {
    CACHED.load(Ordering::Acquire) != UNSET
}

fn notify_all() {
    #[cfg(target_os = "macos")]
    {
        let live_windows: Vec<_> = {
            let mut windows = WINDOWS.lock().unwrap_or_else(|e| e.into_inner());
            windows.retain(|w| w.strong_count() > 0);
            windows.iter().filter_map(Weak::upgrade).collect()
        };
        for window in live_windows {
            window.request_redraw();
        }
    }
    #[cfg(target_os = "ios")]
    {
        let wakers: Vec<_> = WAKERS.lock().unwrap_or_else(|e| e.into_inner()).clone();
        for wake in wakers {
            wake();
        }
    }
}

fn refresh_and_notify() {
    let cycle = read_apple_hour_cycle().unwrap_or(HourCycle::H24);
    let next = encode(cycle);
    let prev = CACHED.swap(next, Ordering::AcqRel);
    if prev != UNSET && prev != next {
        notify_all();
    }
}

fn register_observer(
    center: &NSNotificationCenter,
    name: *const AnyObject,
    queue: Option<&NSOperationQueue>,
) -> Option<Retained<AnyObject>> {
    // SAFETY: `name` is an immutable Foundation `NSNotificationName` extern static (`NSString *`).
    let ns_name = unsafe { NSString::retain_ptr(name) }?;
    let block = RcBlock::new(|_: NonNull<NSNotification>| {
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(refresh_and_notify)).is_err() {
            eprintln!("rune: Apple hour-cycle notification callback panicked");
        }
    });
    // SAFETY: `center` is a live `NSNotificationCenter`, `queue` is either `None` or a live
    // `NSOperationQueue`, `ns_name` is an immutable Foundation notification name, and `block`
    // captures no state and catches panics before unwinding across Objective-C.
    Some(unsafe { center.add_observer_for_name(Some(&ns_name), None, queue, &block) })
}

fn ensure_observers() {
    thread_local! {
        static WATCHING: Cell<bool> = const { Cell::new(false) };
    }
    if !NSThread::is_main_thread() || WATCHING.replace(true) {
        return;
    }
    if lookup_class(c"NSNotificationCenter").is_some() {
        let center = NSNotificationCenter::default_center();
        let main_queue = lookup_class(c"NSOperationQueue").map(|_| NSOperationQueue::main_queue());
        // SAFETY: Foundation exports immutable, process-lifetime `NSNotificationName` globals
        // whose runtime values (such as `kCFLocaleCurrentLocaleDidChangeNotification`) can differ
        // from their symbol names.
        let names = unsafe {
            [
                NSCurrentLocaleDidChangeNotification,
                NSSystemClockDidChangeNotification,
            ]
        };
        for name in names {
            if let Some(token) = register_observer(&center, name, main_queue.as_deref()) {
                std::mem::forget(token);
            }
        }
    }
    // Sample after installing observers so a toggle racing startup is never missed.
    refresh_and_notify();
}

#[cfg(target_os = "macos")]
#[doc(hidden)] pub fn follow(window: &Arc<Window>) {
    let weak = Arc::downgrade(window);
    {
        let mut windows = WINDOWS.lock().unwrap_or_else(|e| e.into_inner());
        windows.retain(|w| w.strong_count() > 0);
        if !windows.iter().any(|w| w.ptr_eq(&weak)) {
            windows.push(weak);
        }
    }
    ensure_observers();
}

#[cfg(target_os = "ios")]
#[doc(hidden)] pub fn follow_waker(waker: crate::Waker) {
    WAKERS.lock().unwrap_or_else(|e| e.into_inner()).push(waker);
    ensure_observers();
}
