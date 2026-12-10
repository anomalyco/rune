//! winit 0.30 (and master) observes `effectiveAppearance` on each window and treats both KVO
//! values as `NSAppearance`. AppKit reports `NSNull` while a window's frame view is rebuilt
//! (ReplayKit, which ScreenCaptureKit starts, calls `setStyleMask:` on every app window), so
//! winit messages `NSNull` inside a callback that cannot unwind and the process aborts.
//! Wrap winit's observer once per process: nil transitions are held back, and the last real
//! appearance stands in for a nil old value, so real changes still reach winit's `ThemeChanged`.

#![allow(unsafe_code)]

use crate::window::{MacSystemDarkCache, parse_macos_interface_style};
use objc2::{
    MainThreadMarker, Message, msg_send,
    rc::Retained,
    runtime::{AnyClass, AnyObject, Sel},
    sel,
};
use objc2_app_kit::{NSAppearance, NSAppearanceCustomization, NSApplication, NSWindow};
use objc2_foundation::{NSUserDefaults, ns_string};
use std::{
    cell::Cell,
    ffi::c_void,
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicUsize, Ordering},
    },
};

type Observe = unsafe extern "C" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject, *mut AnyObject, *mut c_void);

unsafe extern "C" {
    fn class_getInstanceMethod(class: *const AnyClass, selector: Sel) -> *const c_void;
    fn method_getImplementation(method: *const c_void) -> *const c_void;
    fn method_setImplementation(method: *const c_void, imp: *const c_void) -> *const c_void;
    fn objc_getAssociatedObject(object: *const AnyObject, key: *const c_void) -> *mut AnyObject;
    fn objc_setAssociatedObject(object: *const AnyObject, key: *const c_void, value: *const AnyObject, policy: usize);
}
#[link(name = "Foundation", kind = "framework")]
unsafe extern "C" {
    static NSKeyValueChangeOldKey: *mut AnyObject;
    static NSKeyValueChangeNewKey: *mut AnyObject;
}

const RETAIN_NONATOMIC: usize = 1;
static ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static LAST_APPEARANCE: u8 = 0;

/// Main thread, after winit has created a window (its delegate class registers lazily).
#[doc(hidden)]
pub fn install() {
    if ORIGINAL.load(Ordering::Relaxed) != 0 { return; }
    let (Some(delegate), Some(object)) = (AnyClass::get(c"WinitWindowDelegate"), AnyClass::get(c"NSObject")) else { return };
    let selector = sel!(observeValueForKeyPath:ofObject:change:context:);
    // SAFETY: called on the main thread after winit registers `WinitWindowDelegate`; `delegate` and `object`
    // are valid classes, `ORIGINAL` is stored before swapping the IMP, and `observe` matches the KVO selector ABI.
    unsafe {
        let method = class_getInstanceMethod(delegate, selector);
        // Only winit's own override; never NSObject's inherited implementation.
        if method.is_null() || method == class_getInstanceMethod(object, selector) { return; }
        ORIGINAL.store(method_getImplementation(method) as usize, Ordering::Relaxed);
        method_setImplementation(method, observe as *const c_void);
    }
}

unsafe fn appearance(value: *mut AnyObject) -> bool {
    let Some(class) = AnyClass::get(c"NSAppearance") else { return false };
    // SAFETY: `value` is checked non-null and caller guarantees it is a valid ObjC object; `class` is `NSAppearance`.
    !value.is_null() && unsafe { msg_send![value, isKindOfClass: class] }
}

unsafe fn remember(window: *mut AnyObject, value: *mut AnyObject) {
    // SAFETY: caller guarantees `window` and `value` are valid ObjC objects; `&LAST_APPEARANCE` is a unique static key.
    unsafe { objc_setAssociatedObject(window, (&LAST_APPEARANCE as *const u8).cast(), value, RETAIN_NONATOMIC) }
}

unsafe extern "C" fn observe(this: *mut AnyObject, cmd: Sel, key_path: *mut AnyObject, window: *mut AnyObject, change: *mut AnyObject, context: *mut c_void) {
    // SAFETY: set before this implementation was installed.
    let original: Observe = unsafe { std::mem::transmute(ORIGINAL.load(Ordering::Relaxed)) };
    let key: &AnyObject = ns_string!("effectiveAppearance");
    let watched = !key_path.is_null() && !window.is_null() && !change.is_null()
        // SAFETY: `key_path` is non-null and passed as an `NSString` by KVO; `key` is a valid `NSString`.
        && unsafe { msg_send![key_path, isEqualToString: key] };
    // SAFETY: `original` is winit's original KVO IMP with the same ABI and arguments passed by AppKit.
    if !watched { return unsafe { original(this, cmd, key_path, window, change, context) } }
    // SAFETY: KVO guarantees non-null `window` and `change` (`NSDictionary`) are live ObjC objects,
    // `NSKeyValueChange*Key` are valid Foundation keys, and `patched` from `mutableCopy` is released after forwarding.
    unsafe {
        let old: *mut AnyObject = msg_send![change, objectForKey: NSKeyValueChangeOldKey];
        let new: *mut AnyObject = msg_send![change, objectForKey: NSKeyValueChangeNewKey];
        match (appearance(old), appearance(new)) {
            (true, true) => { remember(window, new); original(this, cmd, key_path, window, change, context) }
            (old_known, false) => if old_known { remember(window, old) },
            (false, true) => {
                let last = objc_getAssociatedObject(window, (&LAST_APPEARANCE as *const u8).cast());
                let patched: *mut AnyObject = msg_send![change, mutableCopy];
                let _: () = msg_send![patched, setObject: if last.is_null() { new } else { last }, forKey: NSKeyValueChangeOldKey];
                remember(window, new);
                original(this, cmd, key_path, window, patched, context);
                let _: () = msg_send![patched, release];
            }
        }
    }
}

/// Applies `scheme` to `NSApplication.sharedApplication.appearance` on the main thread:
/// `nil` for `System`, `NSAppearanceNameAqua` for `Light`, and `NSAppearanceNameDarkAqua`
/// for `Dark`. Native menus, open/save panels, traffic lights, system materials, and
/// windows without a per-window override follow it.
pub(crate) fn set_app_appearance(scheme: crate::ColorScheme) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let app = NSApplication::sharedApplication(mtm);
    set_object_appearance(&*app, scheme);
}

/// Applies `scheme` to an `NSWindow` (or `NSPanel`) on the main thread.
pub(crate) fn set_window_appearance(window: &NSWindow, scheme: crate::ColorScheme) {
    if MainThreadMarker::new().is_none() {
        return;
    }
    set_object_appearance(window, scheme);
}

fn set_object_appearance(
    target: &(impl NSAppearanceCustomization + Message),
    scheme: crate::ColorScheme,
) {
    if !target.respondsToSelector(sel!(setAppearance:)) {
        return;
    }
    objc2::rc::autoreleasepool(|_| {
        let appearance = resolve_appearance(scheme);
        target.setAppearance(appearance.as_deref());
    });
}

fn resolve_appearance(scheme: crate::ColorScheme) -> Option<Retained<NSAppearance>> {
    resolve_appearance_named(scheme.macos_appearance_name())
}

fn resolve_appearance_named(name: Option<&str>) -> Option<Retained<NSAppearance>> {
    let name = match name? {
        "NSAppearanceNameAqua" => ns_string!("NSAppearanceNameAqua"),
        "NSAppearanceNameDarkAqua" => ns_string!("NSAppearanceNameDarkAqua"),
        _ => return None,
    };
    AnyClass::get(c"NSAppearance")?;
    NSAppearance::appearanceNamed(name)
}

static SYSTEM_DARK: MacSystemDarkCache = MacSystemDarkCache::new();
static THEME_WINDOWS: Mutex<Vec<Weak<winit::window::Window>>> = Mutex::new(Vec::new());

/// Reads the macOS OS dark-mode preference from `defaults` (`AppleInterfaceStyle`),
/// independent of any per-window (`NSWindow.appearance`) or app-wide (`NSApplication.appearance`)
/// `ColorScheme` override.
fn read_system_dark_from(defaults: &NSUserDefaults) -> bool {
    objc2::rc::autoreleasepool(|_| {
        let style = defaults.stringForKey(ns_string!("AppleInterfaceStyle"));
        parse_macos_interface_style(style.map(|s| s.to_string()).as_deref())
    })
}

/// Returns the cached macOS OS dark-mode preference, sampling `NSUserDefaults` on first read.
pub(crate) fn system_dark() -> bool {
    SYSTEM_DARK.get_or_init(|| read_system_dark_from(&NSUserDefaults::standardUserDefaults()))
}

/// Re-samples `AppleInterfaceStyle` from `NSUserDefaults`, updates the cache, and returns the
/// current OS dark-mode preference.
pub(crate) fn reread_system_dark() -> bool {
    let dark = read_system_dark_from(&NSUserDefaults::standardUserDefaults());
    SYSTEM_DARK.refresh(dark).0
}

fn redraw_theme_windows() {
    let live: Vec<_> = {
        let mut windows = THEME_WINDOWS.lock().unwrap_or_else(|e| e.into_inner());
        windows.retain(|w| w.strong_count() > 0);
        windows.iter().filter_map(Weak::upgrade).collect()
    };
    for window in live {
        window.request_redraw();
    }
}

fn refresh_system_dark_and_redraw() {
    let dark = read_system_dark_from(&NSUserDefaults::standardUserDefaults());
    if SYSTEM_DARK.refresh(dark).1 {
        redraw_theme_windows();
    }
}

struct ThemeObserver {
    center: Retained<AnyObject>,
    token: Retained<AnyObject>,
}

impl ThemeObserver {
    fn register(
        center: Retained<AnyObject>,
        queue: *const AnyObject,
        handler: impl Fn() + 'static,
    ) -> Option<Self> {
        let block = block2::RcBlock::new(move |_: *mut AnyObject| {
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(&handler)).is_err() {
                eprintln!("rune: macOS appearance notification callback panicked");
            }
        });
        let name = ns_string!("AppleInterfaceThemeChangedNotification");
        // SAFETY: `center` is a live `NSNotificationCenter` or `NSDistributedNotificationCenter`,
        // `queue` is either null or a live `NSOperationQueue`, `name` is a static `NSString`, and
        // `addObserverForName:object:queue:usingBlock:` copies `block` and returns a retained token.
        let token: Option<Retained<AnyObject>> = unsafe {
            msg_send![
                &*center,
                addObserverForName: name,
                object: std::ptr::null::<AnyObject>(),
                queue: queue,
                usingBlock: &*block
            ]
        };
        token.map(|token| Self { center, token })
    }
}

impl Drop for ThemeObserver {
    fn drop(&mut self) {
        // SAFETY: `self.token` was returned by `self.center`'s
        // `addObserverForName:object:queue:usingBlock:`.
        unsafe {
            let _: () = msg_send![&*self.center, removeObserver: &*self.token];
        }
    }
}

/// Observes `AppleInterfaceThemeChangedNotification` via
/// `NSDistributedNotificationCenter.defaultCenter` once per process on the main thread,
/// dispatching onto `NSOperationQueue.mainQueue` so `Window::request_redraw` always runs on the
/// main thread.
fn watch_system_dark() {
    thread_local! {
        static WATCHING: Cell<bool> = const { Cell::new(false) };
    }
    if MainThreadMarker::new().is_none() || WATCHING.replace(true) {
        return;
    }
    let distributed_center: Option<Retained<AnyObject>> =
        AnyClass::get(c"NSDistributedNotificationCenter").and_then(|cls| {
            // SAFETY: main thread checked above; `defaultCenter` is a Foundation singleton.
            unsafe { msg_send![cls, defaultCenter] }
        });
    if let Some(center) = distributed_center {
        let main_queue: Option<Retained<AnyObject>> =
            AnyClass::get(c"NSOperationQueue").and_then(|cls| {
                // SAFETY: `mainQueue` is a Foundation singleton `NSOperationQueue`.
                unsafe { msg_send![cls, mainQueue] }
            });
        let queue_ptr = main_queue
            .as_deref()
            .map_or(std::ptr::null(), std::ptr::from_ref);
        if let Some(observer) =
            ThemeObserver::register(center, queue_ptr, refresh_system_dark_and_redraw)
        {
            std::mem::forget(observer);
        }
    }
    // Sample after installing the observer so an OS theme flip racing startup is never missed.
    refresh_system_dark_and_redraw();
}

/// Registers `window` to redraw whenever macOS broadcasts `AppleInterfaceThemeChangedNotification`
/// with a changed `AppleInterfaceStyle`.
pub(crate) fn follow_system_dark(window: &Arc<winit::window::Window>) {
    let weak = Arc::downgrade(window);
    {
        let mut windows = THEME_WINDOWS.lock().unwrap_or_else(|e| e.into_inner());
        windows.retain(|w| w.strong_count() > 0);
        if !windows.iter().any(|w| w.ptr_eq(&weak)) {
            windows.push(weak);
        }
    }
    watch_system_dark();
}

#[cfg(test)]
mod tests {
    use super::*;
    use objc2::AnyThread;
    use objc2_foundation::NSString;
    use std::rc::Rc;

    struct TestDefaultsSuite {
        name: Retained<NSString>,
        defaults: Retained<NSUserDefaults>,
    }

    impl TestDefaultsSuite {
        fn new(suffix: &str) -> Self {
            let name = NSString::from_str(&format!(
                "co.anomaly.rune.appearance-test.{}.{suffix}",
                std::process::id(),
            ));
            let defaults = NSUserDefaults::initWithSuiteName(NSUserDefaults::alloc(), Some(&name))
                .expect("initWithSuiteName:");
            Self { name, defaults }
        }

        fn set_interface_style(&self, value: Option<&str>) {
            let key = ns_string!("AppleInterfaceStyle");
            match value {
                Some(v) => {
                    let ns = NSString::from_str(v);
                    // SAFETY: `NSString` is a property-list value accepted by `NSUserDefaults`.
                    unsafe { self.defaults.setObject_forKey(Some(&ns), key) };
                }
                None => self.defaults.removeObjectForKey(key),
            }
        }
    }

    impl Drop for TestDefaultsSuite {
        fn drop(&mut self) {
            self.defaults.removePersistentDomainForName(&self.name);
        }
    }

    #[test]
    fn resolves_light_dark_system_and_unknown_appearances() {
        objc2::rc::autoreleasepool(|_| {
            let light =
                resolve_appearance(crate::ColorScheme::Light).expect("resolve Light appearance");
            assert_eq!(light.name().to_string(), "NSAppearanceNameAqua");

            let dark =
                resolve_appearance(crate::ColorScheme::Dark).expect("resolve Dark appearance");
            assert_eq!(dark.name().to_string(), "NSAppearanceNameDarkAqua");

            assert!(resolve_appearance(crate::ColorScheme::System).is_none());
            assert!(resolve_appearance_named(None).is_none());
            assert!(resolve_appearance_named(Some("")).is_none());
            assert!(resolve_appearance_named(Some("NSAppearanceNameVibrantDark")).is_none());
            assert!(resolve_appearance_named(Some("co.anomaly.rune.UnknownAppearance")).is_none());

            if let Some(mtm) = MainThreadMarker::new() {
                let menu = objc2_app_kit::NSMenu::new(mtm);
                set_object_appearance(&*menu, crate::ColorScheme::Light);
                assert_eq!(
                    menu.appearance().map(|a| a.name().to_string()).as_deref(),
                    Some("NSAppearanceNameAqua"),
                );
                set_object_appearance(&*menu, crate::ColorScheme::Dark);
                assert_eq!(
                    menu.appearance().map(|a| a.name().to_string()).as_deref(),
                    Some("NSAppearanceNameDarkAqua"),
                );
                set_object_appearance(&*menu, crate::ColorScheme::System);
                assert!(menu.appearance().is_none());
            } else {
                set_app_appearance(crate::ColorScheme::Dark);
                set_app_appearance(crate::ColorScheme::System);
            }
        });
    }

    #[test]
    fn reads_apple_interface_style_independently_of_baseline() {
        let baseline = read_system_dark_from(&NSUserDefaults::standardUserDefaults());
        assert_eq!(reread_system_dark(), baseline);
        assert_eq!(system_dark(), baseline);

        let suite = TestDefaultsSuite::new("read");
        let other = TestDefaultsSuite::new("read-isolated");
        assert_eq!(read_system_dark_from(&suite.defaults), baseline);
        assert_eq!(read_system_dark_from(&other.defaults), baseline);

        suite.set_interface_style(Some("Dark"));
        assert!(read_system_dark_from(&suite.defaults));
        assert_eq!(read_system_dark_from(&other.defaults), baseline);

        suite.set_interface_style(Some("dark"));
        assert!(read_system_dark_from(&suite.defaults));

        suite.set_interface_style(Some("  Dark \n"));
        assert!(read_system_dark_from(&suite.defaults));

        suite.set_interface_style(Some("Light"));
        assert!(!read_system_dark_from(&suite.defaults));

        suite.set_interface_style(Some(""));
        assert!(!read_system_dark_from(&suite.defaults));

        suite.set_interface_style(None);
        assert_eq!(read_system_dark_from(&suite.defaults), baseline);
    }

    #[test]
    fn theme_observer_refreshes_cache_dedupes_and_removes_on_drop() {
        let center_cls =
            AnyClass::get(c"NSNotificationCenter").expect("NSNotificationCenter class");
        // SAFETY: `NSNotificationCenter`'s `+new` returns a fresh retained instance.
        let center: Retained<AnyObject> = unsafe { msg_send![center_cls, new] };
        let suite = Rc::new(TestDefaultsSuite::new("observer"));
        suite.set_interface_style(Some("Light"));

        let cache = Arc::new(MacSystemDarkCache::new());
        assert!(!cache.get_or_init(|| read_system_dark_from(&suite.defaults)));

        let redraws = Arc::new(AtomicUsize::new(0));
        let suite_cb = suite.clone();
        let cache_cb = cache.clone();
        let redraws_cb = redraws.clone();

        let observer = ThemeObserver::register(center.clone(), std::ptr::null(), move || {
            let dark = read_system_dark_from(&suite_cb.defaults);
            if cache_cb.refresh(dark).1 {
                redraws_cb.fetch_add(1, Ordering::SeqCst);
            }
        })
        .expect("register ThemeObserver");

        let post = || {
            // SAFETY: `center` is a live `NSNotificationCenter` owned by this test; null queue
            // delivers synchronously on the posting thread.
            unsafe {
                let _: () = msg_send![
                    &*center,
                    postNotificationName: ns_string!("AppleInterfaceThemeChangedNotification"),
                    object: std::ptr::null::<AnyObject>()
                ];
            }
        };

        // Light -> Dark triggers one redraw and updates the cache.
        suite.set_interface_style(Some("Dark"));
        post();
        assert!(cache.get_or_init(|| unreachable!()));
        assert_eq!(redraws.load(Ordering::SeqCst), 1);

        // Duplicate notification with unchanged Dark triggers no redraw.
        post();
        assert_eq!(redraws.load(Ordering::SeqCst), 1);

        // Dark -> Light triggers a second redraw.
        suite.set_interface_style(Some("Light"));
        post();
        assert!(!cache.get_or_init(|| unreachable!()));
        assert_eq!(redraws.load(Ordering::SeqCst), 2);

        // Dropping the observer detaches it cleanly.
        drop(observer);
        suite.set_interface_style(Some("Dark"));
        post();
        assert!(!cache.get_or_init(|| unreachable!()));
        assert_eq!(redraws.load(Ordering::SeqCst), 2);
    }
}
