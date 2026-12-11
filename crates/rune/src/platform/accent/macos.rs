#![allow(unsafe_code)]

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool, Sel};
use objc2::{MainThreadMarker, class, msg_send, sel};
use objc2_foundation::NSString;

use super::SystemAccent;
use crate::Color;

static CURRENT: Mutex<Option<SystemAccent>> = Mutex::new(None);
/// Monotonic generation bumped on `NSSystemColorsDidChangeNotification` and initial read so
/// steady-state frames read the cached accent via a single atomic load with zero mutex lock.
static GENERATION: AtomicU64 = AtomicU64::new(0);

thread_local! {
    static CACHE: Cell<(u64, SystemAccent)> = const { Cell::new((0, SystemAccent::DEFAULT)) };
}

fn store(accent: SystemAccent) {
    let mut current = CURRENT.lock().unwrap_or_else(|e| e.into_inner());
    *current = Some(accent);
    let next = GENERATION.fetch_add(1, Ordering::Release).wrapping_add(1);
    drop(current);
    if next != 0 {
        CACHE.with(|c| c.set((next, accent)));
    }
}

pub(super) fn current() -> SystemAccent {
    let stamp = GENERATION.load(Ordering::Acquire);
    if stamp != 0 {
        let (cached_stamp, cached) = CACHE.with(Cell::get);
        if cached_stamp == stamp {
            return cached;
        }
    }
    let existing = {
        let current = CURRENT.lock().unwrap_or_else(|e| e.into_inner());
        current.map(|accent| (GENERATION.load(Ordering::Acquire), accent))
    };
    if let Some((settled, accent)) = existing {
        if settled != 0 {
            CACHE.with(|c| c.set((settled, accent)));
        }
        return accent;
    }
    if MainThreadMarker::new().is_none() {
        return SystemAccent::DEFAULT;
    }
    let accent = read();
    store(accent);
    accent
}

fn read() -> SystemAccent {
    let resolve = |selector: Sel| {
        ["NSAppearanceNameAqua", "NSAppearanceNameDarkAqua"].map(|name| resolve(selector, name))
    };
    let ([Some(light), Some(dark)], focus, selection) = (
        resolve(sel!(controlAccentColor)),
        resolve(sel!(keyboardFocusIndicatorColor)),
        resolve(sel!(selectedTextBackgroundColor)),
    ) else {
        return SystemAccent::DEFAULT;
    };
    let accent = SystemAccent::new(light, dark);
    let accent = match focus {
        [Some(light), Some(dark)] => accent.with_focus(light, dark),
        _ => accent,
    };
    match selection {
        [Some(light), Some(dark)] => accent.with_selection(light, dark),
        _ => accent,
    }
}

/// `NSColor`'s `selector` as `appearance` draws it, in linear sRGB.
fn resolve(selector: Sel, appearance: &str) -> Option<Color> {
    let out = Rc::new(Cell::new(None));
    let found = out.clone();
    let read = move || {
        // SAFETY: main thread; NSColor's class colours and sRGB conversion return
        // autoreleased objects or nil, and the component getters return CGFloat.
        unsafe {
            let color: *mut AnyObject = msg_send![class!(NSColor), performSelector: selector];
            if color.is_null() {
                return;
            }
            let space: *mut AnyObject = msg_send![class!(NSColorSpace), sRGBColorSpace];
            let srgb: *mut AnyObject = msg_send![color, colorUsingColorSpace: space];
            if srgb.is_null() {
                return;
            }
            let [r, g, b, a]: [f64; 4] = [
                msg_send![srgb, redComponent],
                msg_send![srgb, greenComponent],
                msg_send![srgb, blueComponent],
                msg_send![srgb, alphaComponent],
            ];
            let d = |v: f64| crate::color::srgb_decode(v.clamp(0.0, 1.0) as f32);
            found.set(Some(Color {
                r: d(r),
                g: d(g),
                b: d(b),
                a: a.clamp(0.0, 1.0) as f32,
            }));
        }
    };
    // SAFETY: main thread (callers check); `appearanceNamed:` returns nil for unknown names,
    // and the block runs synchronously before `performAsCurrentDrawingAppearance:` returns.
    unsafe {
        let name = NSString::from_str(appearance);
        let appearance: *mut AnyObject = msg_send![class!(NSAppearance), appearanceNamed: &*name];
        let draws: Bool = if appearance.is_null() {
            Bool::NO
        } else {
            msg_send![appearance, respondsToSelector: sel!(performAsCurrentDrawingAppearance:)]
        };
        if draws.as_bool() {
            let block = block2::RcBlock::new(read);
            let _: () = msg_send![appearance, performAsCurrentDrawingAppearance: &*block];
        } else {
            read();
        }
    }
    out.get()
}

pub(super) fn watch() {
    thread_local! {
        static WATCHING: Cell<bool> = const { Cell::new(false) };
    }
    if !MainThreadMarker::new().is_some() || WATCHING.replace(true) {
        return;
    }
    store(read());
    let block = block2::RcBlock::new(|_: *mut AnyObject| {
        store(read());
        // SAFETY: main thread (the observer has no queue, and AppKit posts this there);
        // `windows` is an NSArray of NSWindow, each with a content view or nil.
        unsafe {
            let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
            let windows: *mut AnyObject = msg_send![app, windows];
            let count: usize = msg_send![windows, count];
            for i in 0..count {
                let window: *mut AnyObject = msg_send![windows, objectAtIndex: i];
                let view: *mut AnyObject = msg_send![window, contentView];
                if !view.is_null() {
                    let _: () = msg_send![view, setNeedsDisplay: Bool::YES];
                }
            }
        }
    });
    // SAFETY: main thread; the observer lives for the process, so its token is leaked.
    unsafe {
        let center: Retained<AnyObject> = msg_send![class!(NSNotificationCenter), defaultCenter];
        let name = NSString::from_str("NSSystemColorsDidChangeNotification");
        let token: Option<Retained<AnyObject>> = msg_send![
            &*center,
            addObserverForName: &*name,
            object: std::ptr::null::<AnyObject>(),
            queue: std::ptr::null::<AnyObject>(),
            usingBlock: &*block
        ];
        std::mem::forget(token);
    }
}
