//! macOS and iOS 12/24-hour preference reader via `NSDateFormatter.dateFormatFromTemplate("j", ...)`
//! and live `NSNotificationCenter` observers for `NSCurrentLocaleDidChangeNotification` and
//! `NSSystemClockDidChangeNotification`.

#![allow(unsafe_code)]

use std::cell::Cell;
#[cfg(target_os = "macos")]
use std::sync::{Arc, Weak};
use std::sync::{
    Mutex,
    atomic::{AtomicU8, Ordering},
};

use block2::RcBlock;
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{AnyClass, AnyObject};
use objc2::{MainThreadMarker, msg_send};
use objc2_foundation::{
    NSCurrentLocaleDidChangeNotification, NSNotificationName, NSString,
    NSSystemClockDidChangeNotification,
};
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
    autoreleasepool(|_| {
        let formatter_cls = AnyClass::get(c"NSDateFormatter")?;
        let locale_cls = AnyClass::get(c"NSLocale")?;
        // SAFETY: `+[NSLocale autoupdatingCurrentLocale]` is a thread-safe Foundation class
        // method returning an autoreleased `NSLocale`.
        let locale: Option<Retained<AnyObject>> =
            unsafe { msg_send![locale_cls, autoupdatingCurrentLocale] };
        let locale = locale?;
        let template = NSString::from_str("j");
        // SAFETY: `+[NSDateFormatter dateFormatFromTemplate:options:locale:]` takes
        // `(NSString *, NSUInteger, NSLocale *)` and returns an autoreleased nullable `NSString *`;
        // `Option<Retained<NSString>>` retains any non-nil result safely inside this pool.
        let pattern: Option<Retained<NSString>> = unsafe {
            msg_send![
                formatter_cls,
                dateFormatFromTemplate: &*template,
                options: 0usize,
                locale: &*locale
            ]
        };
        let pattern = pattern?;
        let text = pattern.to_string();
        rune_core::hour_cycle::from_apple_format_template(&text)
    })
}

pub(super) fn current() -> HourCycle {
    let cycle = read_apple_hour_cycle().unwrap_or(HourCycle::H24);
    CACHED.store(encode(cycle), Ordering::Release);
    cycle
}

pub(super) fn cached() -> HourCycle {
    decode(CACHED.load(Ordering::Acquire)).unwrap_or_else(current)
}

pub(super) fn is_cached() -> bool {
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
    center: &AnyObject,
    name: &NSNotificationName,
    queue: *const AnyObject,
) -> Option<Retained<AnyObject>> {
    let block = RcBlock::new(|_: *mut AnyObject| {
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(refresh_and_notify)).is_err() {
            eprintln!("rune: Apple hour-cycle notification callback panicked");
        }
    });
    // SAFETY: `center` is a live `NSNotificationCenter`, `queue` is either null or a live
    // `NSOperationQueue`, `name` is an immutable Foundation `NSNotificationName`, and
    // `addObserverForName:object:queue:usingBlock:` copies `block` and returns a retained token.
    unsafe {
        msg_send![
            center,
            addObserverForName: name,
            object: std::ptr::null::<AnyObject>(),
            queue: queue,
            usingBlock: &*block
        ]
    }
}

fn ensure_observers() {
    thread_local! {
        static WATCHING: Cell<bool> = const { Cell::new(false) };
    }
    if MainThreadMarker::new().is_none() || WATCHING.replace(true) {
        return;
    }
    let center: Option<Retained<AnyObject>> = AnyClass::get(c"NSNotificationCenter").and_then(|cls| {
        // SAFETY: `+[NSNotificationCenter defaultCenter]` is a Foundation process singleton.
        unsafe { msg_send![cls, defaultCenter] }
    });
    if let Some(center) = center {
        let main_queue: Option<Retained<AnyObject>> =
            AnyClass::get(c"NSOperationQueue").and_then(|cls| {
                // SAFETY: `+[NSOperationQueue mainQueue]` is a Foundation process singleton.
                unsafe { msg_send![cls, mainQueue] }
            });
        let queue_ptr = main_queue
            .as_deref()
            .map_or(std::ptr::null(), std::ptr::from_ref);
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
            if let Some(token) = register_observer(&center, name, queue_ptr) {
                std::mem::forget(token);
            }
        }
    }
    // Sample after installing observers so a toggle racing startup is never missed.
    refresh_and_notify();
}

#[cfg(target_os = "macos")]
pub(super) fn follow(window: &Arc<Window>) {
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
pub(super) fn follow_waker(waker: crate::Waker) {
    WAKERS.lock().unwrap_or_else(|e| e.into_inner()).push(waker);
    ensure_observers();
}
