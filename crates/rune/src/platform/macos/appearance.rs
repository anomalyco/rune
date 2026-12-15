//! macOS appearance helpers: per-app/per-window `NSAppearance`, system dark-mode cache, and
//! `AppleInterfaceThemeChangedNotification` observer.
//!
//! `RuneWindowDelegate` handles `NSNull` in `effectiveAppearance` KVO dictionaries natively, so
//! no Objective-C method swizzle is needed.

#![allow(unsafe_code)]

use crate::window::{MacSystemDarkCache, resolve_macos_system_dark};
use objc2::{
    ClassType, MainThreadMarker, Message, msg_send,
    rc::Retained,
    runtime::{AnyClass, AnyObject, ClassBuilder, Sel},
    sel,
};
use objc2_app_kit::{NSAppearance, NSAppearanceCustomization, NSApplication, NSWindow};
use objc2_foundation::{NSArray, NSObject, NSObjectProtocol, NSUserDefaults, ns_string};
use std::{
    cell::Cell,
    ffi::c_void,
    sync::{Arc, Mutex, OnceLock, Weak},
};

/// Returns the existing `NSApplication` singleton on the main thread, or `None` if AppKit's
/// global `NSApp` has not been initialized yet.
pub(crate) fn existing_shared_app(mtm: MainThreadMarker) -> Option<Retained<NSApplication>> {
    if !winit::platform::macos::has_shared_application(mtm) {
        return None;
    }
    Some(NSApplication::sharedApplication(mtm))
}

/// Applies `scheme` to `NSApplication.sharedApplication.appearance` on the main thread:
/// `nil` for `System`, `NSAppearanceNameAqua` for `Light`, and `NSAppearanceNameDarkAqua`
/// for `Dark`. Native menus, open/save panels, traffic lights, system materials, and
/// windows without a per-window override follow it.
pub(crate) fn set_app_appearance(scheme: crate::ColorScheme) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let Some(app) = existing_shared_app(mtm) else {
        return;
    };
    // Snapshot the live OS appearance before an app-wide override masks `NSApp.effectiveAppearance`,
    // so under Appearance -> Auto `Cx::system_dark()` preserves the true OS state instead of
    // falling back to a stale `AppleInterfaceStyle` entry.
    if scheme != crate::ColorScheme::System
        && let Some(dark) = live_app_effective_dark(&app)
        && SYSTEM_DARK.refresh(dark).1
    {
        redraw_theme_windows();
    }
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

/// Resolves whether an AppKit `NSAppearance` matches dark mode (`NSAppearanceNameDarkAqua`) or
/// light mode (`NSAppearanceNameAqua`) via `bestMatchFromAppearancesWithNames:`.
fn appearance_is_dark(appearance: &NSAppearance) -> Option<bool> {
    objc2::rc::autoreleasepool(|_| {
        let aqua = ns_string!("NSAppearanceNameAqua");
        let dark = ns_string!("NSAppearanceNameDarkAqua");
        let names = NSArray::from_slice(&[aqua, dark]);
        let best = appearance.bestMatchFromAppearancesWithNames(&names)?;
        if best.isEqualToString(dark) {
            Some(true)
        } else if best.isEqualToString(aqua) {
            Some(false)
        } else {
            None
        }
    })
}

/// Returns whether `NSApplication.effectiveAppearance` is dark when no app-wide
/// `NSApplication.appearance` override is active (`NSApp.appearance == nil`).
///
/// Per-window `NSWindow.appearance` overrides do not affect `NSApp.effectiveAppearance`, so this
/// reflects the live OS appearance even under System Settings -> Appearance -> Auto where
/// `NSUserDefaults`'s `AppleInterfaceStyle` can stay stale.
fn live_app_effective_dark(app: &NSApplication) -> Option<bool> {
    objc2::rc::autoreleasepool(|_| {
        if !app.respondsToSelector(sel!(effectiveAppearance)) || app.appearance().is_some() {
            return None;
        }
        appearance_is_dark(&app.effectiveAppearance())
    })
}

fn live_app_effective_dark_on_main() -> Option<bool> {
    let mtm = MainThreadMarker::new()?;
    let app = existing_shared_app(mtm)?;
    live_app_effective_dark(&app)
}

/// Reads the macOS OS dark-mode preference from `live_app_dark` (when `NSApp.appearance == nil`)
/// and `defaults` (`AppleInterfaceStyle` / `AppleInterfaceStyleSwitchesAutomatically`), preserving
/// `cached_dark` when Auto mode is active and an app-wide override masks `NSApp.effectiveAppearance`.
fn read_system_dark_with(
    defaults: &NSUserDefaults,
    live_app_dark: Option<bool>,
    cached_dark: Option<bool>,
) -> bool {
    if let Some(dark) = live_app_dark {
        return dark;
    }
    objc2::rc::autoreleasepool(|_| {
        let switches_automatically =
            defaults.boolForKey(ns_string!("AppleInterfaceStyleSwitchesAutomatically"));
        let style = defaults.stringForKey(ns_string!("AppleInterfaceStyle"));
        resolve_macos_system_dark(
            None,
            style.map(|s| s.to_string()).as_deref(),
            switches_automatically,
            cached_dark,
        )
    })
}

fn sample_system_dark() -> bool {
    if let Some(dark) = live_app_effective_dark_on_main() {
        return dark;
    }
    read_system_dark_with(
        &NSUserDefaults::standardUserDefaults(),
        None,
        SYSTEM_DARK.get(),
    )
}

/// Returns the cached macOS OS dark-mode preference, sampling live `NSApp.effectiveAppearance`
/// (with `NSUserDefaults` fallback) on first read.
/// Under Appearance -> Auto with an app-wide `ColorScheme` override, holds the last cached OS dark state until the override is removed.
pub(crate) fn system_dark() -> bool {
    SYSTEM_DARK.get_or_init(sample_system_dark)
}

/// Re-samples the macOS OS dark-mode preference from live `NSApp.effectiveAppearance` (when no
/// app-wide `NSApplication.appearance` override is active) or `NSUserDefaults`, updates the
/// cache, and returns the current OS dark-mode preference.
pub(crate) fn reread_system_dark() -> bool {
    let dark = sample_system_dark();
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
    let dark = sample_system_dark();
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

fn app_appearance_observer() -> Option<*mut AnyObject> {
    static OBSERVER: OnceLock<usize> = OnceLock::new();
    let made = *OBSERVER.get_or_init(|| {
        const NAME: &std::ffi::CStr = c"RuneSystemAppearanceObserver";
        let class = AnyClass::get(NAME).or_else(|| {
            let mut builder = ClassBuilder::new(NAME, NSObject::class())?;
            // SAFETY: `on_app_effective_appearance_changed` matches
            // `observeValueForKeyPath:ofObject:change:context:` (three objects and a pointer, void).
            unsafe {
                builder.add_method(
                    sel!(observeValueForKeyPath:ofObject:change:context:),
                    on_app_effective_appearance_changed as extern "C" fn(_, _, _, _, _, _),
                );
            }
            Some(builder.register())
        });
        let Some(class) = class else { return 0 };
        // SAFETY: `+new` on an `NSObject` subclass returns a retained instance kept for the process.
        let made: *mut AnyObject = unsafe { msg_send![class, new] };
        made as usize
    });
    (made != 0).then_some(made as *mut AnyObject)
}

static EFFECTIVE_APPEARANCE_KVO_CTX: u8 = 0;

fn effective_appearance_kvo_context() -> *mut c_void {
    (&raw const EFFECTIVE_APPEARANCE_KVO_CTX).cast_mut().cast()
}

extern "C" fn on_app_effective_appearance_changed(
    _: &AnyObject,
    _: Sel,
    _key: *mut AnyObject,
    _object: *mut AnyObject,
    _change: *mut AnyObject,
    context: *mut c_void,
) {
    if context != effective_appearance_kvo_context() {
        return;
    }
    if std::panic::catch_unwind(|| {
        if MainThreadMarker::new().is_some() {
            refresh_system_dark_and_redraw();
        } else {
            crate::platform::main_queue::on_main(refresh_system_dark_and_redraw);
        }
    })
    .is_err()
    {
        eprintln!("rune: macOS effectiveAppearance KVO callback panicked");
    }
}

fn watch_app_effective_appearance(mtm: MainThreadMarker) {
    thread_local! {
        static WATCHING_APP_APPEARANCE: Cell<bool> = const { Cell::new(false) };
    }
    if WATCHING_APP_APPEARANCE.get() {
        return;
    }
    let Some(app) = existing_shared_app(mtm) else {
        return;
    };
    if !app.respondsToSelector(sel!(effectiveAppearance)) {
        WATCHING_APP_APPEARANCE.set(true);
        return;
    }
    let Some(observer) = app_appearance_observer() else {
        return;
    };
    WATCHING_APP_APPEARANCE.set(true);
    let context = effective_appearance_kvo_context();
    // SAFETY: main thread; `NSApplication` is KVO-compliant for `effectiveAppearance`, `context`
    // is a unique process-lifetime static address, and `observer` is a process-lifetime singleton
    // (`OnceLock`) so it is never removed or freed.
    unsafe {
        let _: () = msg_send![
            &*app,
            addObserver: observer,
            forKeyPath: ns_string!("effectiveAppearance"),
            options: 0usize,
            context: context
        ];
    }
}

/// Observes both `NSApplication.effectiveAppearance` (KVO, catching Appearance -> Auto flips even
/// when `AppleInterfaceStyle` stays stale) and `AppleInterfaceThemeChangedNotification` via
/// `NSDistributedNotificationCenter.defaultCenter` once per process on the main thread.
fn watch_system_dark() {
    thread_local! {
        static WATCHING: Cell<bool> = const { Cell::new(false) };
    }
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    watch_app_effective_appearance(mtm);
    if WATCHING.replace(true) {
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
    // Sample after installing observers so an OS theme flip racing startup is never missed.
    refresh_system_dark_and_redraw();
}

/// Registers `window` to redraw whenever macOS changes its OS appearance (via
/// `NSApp.effectiveAppearance` KVO or `AppleInterfaceThemeChangedNotification`).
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
#[path = "appearance_tests.rs"]
mod tests;
