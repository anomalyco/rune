#![allow(unsafe_code)]

use std::cell::Cell;
use std::ptr::NonNull;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use rune_objc::foundation::{NSNotification, NSNotificationCenter, NSThread};
use rune_objc::{
    AnyObject, BOOL, ConcreteBlock, NO, NSString, RcBlock, Sel, YES, class, from_objc_bool,
    msg_send, sel,
};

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

#[doc(hidden)] pub fn current() -> SystemAccent {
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
    if !NSThread::is_main_thread() {
        return SystemAccent::DEFAULT;
    }
    ensure_watched();
    let accent = read();
    store(accent);
    accent
}

fn read() -> SystemAccent {
    // SAFETY: main thread (callers check); `sRGBColorSpace` is an immutable AppKit singleton.
    let space: *mut AnyObject = unsafe { msg_send![class!(NSColorSpace), sRGBColorSpace] };
    let [light_accent, light_focus, light_selection] = resolve_all("NSAppearanceNameAqua", space);
    let [dark_accent, dark_focus, dark_selection] = resolve_all("NSAppearanceNameDarkAqua", space);
    let (Some(light), Some(dark)) = (light_accent, dark_accent) else {
        return SystemAccent::DEFAULT;
    };
    let accent = SystemAccent::new(light, dark);
    let accent = match [light_focus, dark_focus] {
        [Some(light), Some(dark)] => accent.with_focus(light, dark),
        _ => accent,
    };
    match [light_selection, dark_selection] {
        [Some(light), Some(dark)] => accent.with_selection(light, dark),
        _ => accent,
    }
}

/// Resolves one `NSColor` class selector in the active drawing appearance into linear sRGB.
///
/// # Safety
/// Must be called on the AppKit main thread with a valid `NSColorSpace` pointer (or null).
unsafe fn resolve_selector(selector: Sel, space: *mut AnyObject) -> Option<Color> {
    // SAFETY: caller guarantees the AppKit main thread; `selector` is a zero-arg `NSColor` class
    // getter returning an autoreleased `NSColor *` or nil.
    let color: *mut AnyObject = unsafe { msg_send![class!(NSColor), performSelector: selector] };
    if color.is_null() || space.is_null() {
        return None;
    }
    // SAFETY: `color` is a non-null `NSColor` and `space` is a non-null `NSColorSpace` pointer
    // guaranteed valid by the caller.
    let srgb: *mut AnyObject = unsafe { msg_send![color, colorUsingColorSpace: space] };
    if srgb.is_null() {
        return None;
    }
    // SAFETY: `srgb` is a non-null `NSColor` in the requested RGB color space, so all four RGBA
    // `CGFloat` (`f64`) component getters are valid.
    let [r, g, b, a]: [f64; 4] = unsafe {
        [
            msg_send![srgb, redComponent],
            msg_send![srgb, greenComponent],
            msg_send![srgb, blueComponent],
            msg_send![srgb, alphaComponent],
        ]
    };
    let d = |v: f64| crate::color::srgb_decode(v.clamp(0.0, 1.0) as f32);
    Some(Color {
        r: d(r),
        g: d(g),
        b: d(b),
        a: a.clamp(0.0, 1.0) as f32,
    })
}

/// Resolves `controlAccentColor`, `keyboardFocusIndicatorColor`, and
/// `selectedTextBackgroundColor` inside one `performAsCurrentDrawingAppearance:` call per
/// appearance, using a stack block and zero heap allocations.
fn resolve_all(appearance: &str, space: *mut AnyObject) -> [Option<Color>; 3] {
    let out = Cell::new([None; 3]);
    let read = || {
        // SAFETY: main thread; `space` is the live `NSColorSpace.sRGBColorSpace` singleton.
        unsafe {
            out.set([
                resolve_selector(sel!(controlAccentColor), space),
                resolve_selector(sel!(keyboardFocusIndicatorColor), space),
                resolve_selector(sel!(selectedTextBackgroundColor), space),
            ]);
        }
    };
    // SAFETY: main thread (callers check); `appearanceNamed:` returns nil for unknown names,
    // and `performAsCurrentDrawingAppearance:` invokes the stack block synchronously before
    // returning so `out` stays live for the duration of the call.
    unsafe {
        let name = NSString::from_str(appearance);
        let appearance: *mut AnyObject =
            msg_send![class!(NSAppearance), appearanceNamed: name.as_objc_ptr()];
        let draws: BOOL = if appearance.is_null() {
            NO
        } else {
            msg_send![appearance, respondsToSelector: sel!(performAsCurrentDrawingAppearance:)]
        };
        if from_objc_bool(draws) {
            let block = ConcreteBlock::new(read);
            let (): () =
                msg_send![appearance, performAsCurrentDrawingAppearance: block.as_ptr()];
        } else {
            read();
        }
    }
    out.get()
}

fn ensure_watched() {
    thread_local! {
        static WATCHING: Cell<bool> = const { Cell::new(false) };
    }
    if !NSThread::is_main_thread() || WATCHING.replace(true) {
        return;
    }
    let block = RcBlock::new(|_: NonNull<NSNotification>| {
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
                    let (): () = msg_send![view, setNeedsDisplay: YES];
                }
            }
        }
    });
    let center = NSNotificationCenter::default_center();
    let name = NSString::from_str("NSSystemColorsDidChangeNotification");
    // SAFETY: main thread; `block` captures no state, and the observer lives for the process,
    // so its retained token is intentionally leaked.
    let token = unsafe { center.add_observer_for_name(Some(&name), None, None, &block) };
    std::mem::forget(token);
}

#[doc(hidden)] pub fn watch() {
    if !NSThread::is_main_thread() {
        return;
    }
    ensure_watched();
    if GENERATION.load(Ordering::Acquire) == 0 {
        store(read());
    }
}
