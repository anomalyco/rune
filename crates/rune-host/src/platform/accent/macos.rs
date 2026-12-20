#![allow(unsafe_code)]

#[cfg(target_os = "macos")]
use std::cell::Cell;
#[cfg(target_os = "macos")]
use std::ptr::NonNull;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

#[cfg(target_os = "macos")]
use rune_objc::foundation::{NSNotification, NSNotificationCenter, NSThread};
#[cfg(target_os = "macos")]
use rune_objc::{
    AnyObject, BOOL, ConcreteBlock, NO, NSString, RcBlock, Sel, YES, class, from_objc_bool,
    msg_send, sel,
};

use super::SystemAccent;
use crate::Color;

/// Polarity bit for `NSAppearanceNameAqua` (light).
#[doc(hidden)] pub const RESOLVED_LIGHT: u8 = 1 << 0;
/// Polarity bit for `NSAppearanceNameDarkAqua` (dark).
#[doc(hidden)] pub const RESOLVED_DARK: u8 = 1 << 1;
/// Polarity mask requiring both light and dark appearances.
#[doc(hidden)] pub const RESOLVED_BOTH: u8 = RESOLVED_LIGHT | RESOLVED_DARK;

const MASK_BITS: u32 = 2;
const MASK_ALL: u64 = RESOLVED_BOTH as u64;
const GEN_STEP: u64 = 1 << MASK_BITS;
const GEN_MASK: u64 = !MASK_ALL;

/// `[controlAccentColor, keyboardFocusIndicatorColor, selectedTextBackgroundColor]` for one
/// appearance polarity.
#[doc(hidden)] pub type PolarityColors = [Option<Color>; 3];

#[inline]
#[doc(hidden)] pub const fn polarity_bit(dark: bool) -> u8 {
    if dark { RESOLVED_DARK } else { RESOLVED_LIGHT }
}

#[inline]
const fn next_stamp(prev: u64, resolved: u8) -> u64 {
    let next_gen = (prev & GEN_MASK).wrapping_add(GEN_STEP);
    let next_gen = if next_gen == 0 { GEN_STEP } else { next_gen };
    next_gen | ((resolved & RESOLVED_BOTH) as u64)
}

/// Replaces only the requested polarity slot of `base`, preserving the opposite polarity's accent,
/// focus, and selection colours. Missing focus/selection fall back to `SystemAccent::new`'s alpha
/// defaults for the updated slot; a missing accent leaves `base` unchanged.
#[doc(hidden)] pub fn merge_polarity(
    base: SystemAccent,
    dark: bool,
    colors: PolarityColors,
) -> SystemAccent {
    let [Some(accent), focus, selection] = colors else {
        return base;
    };
    let (light_a, dark_a) = if dark {
        (base.accent(false), accent)
    } else {
        (accent, base.accent(true))
    };
    let derived = SystemAccent::new(light_a, dark_a);
    let focus_c = focus.unwrap_or_else(|| derived.focus(dark));
    let selection_c = selection.unwrap_or_else(|| derived.selection(dark));
    let (light_f, dark_f) = if dark {
        (base.focus(false), focus_c)
    } else {
        (focus_c, base.focus(true))
    };
    let (light_s, dark_s) = if dark {
        (base.selection(false), selection_c)
    } else {
        (selection_c, base.selection(true))
    };
    derived
        .with_focus(light_f, dark_f)
        .with_selection(light_s, dark_s)
}

/// Chooses which polarity to re-resolve immediately on `NSSystemColorsDidChangeNotification`:
/// when only one polarity has been resolved, refreshes only that polarity so the opposite CoreUI
/// `.car` catalog stays untouched; otherwise refreshes only `active_dark()` and leaves the
/// opposite bit cleared for lazy resolution on demand.
#[inline]
#[doc(hidden)] pub fn refresh_mask(prev_resolved: u8, active_dark: impl FnOnce() -> bool) -> u8 {
    match prev_resolved & RESOLVED_BOTH {
        RESOLVED_LIGHT => RESOLVED_LIGHT,
        RESOLVED_DARK => RESOLVED_DARK,
        _ => polarity_bit(active_dark()),
    }
}

#[derive(Clone, Copy)]
struct CachedAccent {
    accent: SystemAccent,
    stamp: u64,
}

/// Per-polarity lazy [`SystemAccent`] cache shared by the live macOS reader and deterministic unit
/// tests. High 62 bits of `state` hold a monotonic generation (0 until first publish); low 2 bits
/// hold `RESOLVED_LIGHT | RESOLVED_DARK` so steady-state frames read via one atomic load with zero
/// mutex lock.
#[doc(hidden)] pub struct LazyAccentCache {
    current: Mutex<CachedAccent>,
    state: AtomicU64,
}

impl LazyAccentCache {
    #[doc(hidden)] pub const fn new() -> Self {
        Self {
            current: Mutex::new(CachedAccent {
                accent: SystemAccent::DEFAULT,
                stamp: 0,
            }),
            state: AtomicU64::new(0),
        }
    }

    #[inline]
    #[doc(hidden)] pub fn state(&self) -> u64 {
        self.state.load(Ordering::Acquire)
    }

    #[inline]
    #[doc(hidden)] pub fn resolved_mask(&self) -> u8 {
        (self.state() & MASK_ALL) as u8
    }

    #[doc(hidden)] pub fn snapshot(&self) -> (u64, SystemAccent) {
        let guard = self.current.lock().unwrap_or_else(|e| e.into_inner());
        (guard.stamp, guard.accent)
    }

    /// Merges newly read polarities into any still-missing slots of the cache (callers read AppKit
    /// without holding the lock) and publishes the updated `(stamp, accent)` pair.
    #[doc(hidden)] pub fn merge_resolved(
        &self,
        light: Option<PolarityColors>,
        dark: Option<PolarityColors>,
    ) -> (u64, SystemAccent) {
        let mut guard = self.current.lock().unwrap_or_else(|e| e.into_inner());
        let have = (guard.stamp & MASK_ALL) as u8;
        let mut accent = guard.accent;
        let mut resolved = have;
        if have & RESOLVED_LIGHT == 0
            && let Some(colors) = light
        {
            accent = merge_polarity(accent, false, colors);
            resolved |= RESOLVED_LIGHT;
        }
        if have & RESOLVED_DARK == 0
            && let Some(colors) = dark
        {
            accent = merge_polarity(accent, true, colors);
            resolved |= RESOLVED_DARK;
        }
        if resolved == have && guard.stamp != 0 {
            return (guard.stamp, accent);
        }
        let stamp = next_stamp(guard.stamp, resolved);
        guard.accent = accent;
        guard.stamp = stamp;
        self.state.store(stamp, Ordering::Release);
        (stamp, accent)
    }

    /// Resets the base accent to [`SystemAccent::DEFAULT`], clears all previously resolved bits,
    /// and atomically publishes only the freshly read `light`/`dark` slots.
    #[doc(hidden)] pub fn replace(
        &self,
        light: Option<PolarityColors>,
        dark: Option<PolarityColors>,
    ) -> (u64, SystemAccent) {
        let mut accent = SystemAccent::DEFAULT;
        let mut resolved = 0u8;
        if let Some(colors) = light {
            accent = merge_polarity(accent, false, colors);
            resolved |= RESOLVED_LIGHT;
        }
        if let Some(colors) = dark {
            accent = merge_polarity(accent, true, colors);
            resolved |= RESOLVED_DARK;
        }
        let mut guard = self.current.lock().unwrap_or_else(|e| e.into_inner());
        let stamp = next_stamp(guard.stamp, resolved);
        guard.accent = accent;
        guard.stamp = stamp;
        self.state.store(stamp, Ordering::Release);
        (stamp, accent)
    }
}

impl Default for LazyAccentCache {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(target_os = "macos")]
static SHARED: LazyAccentCache = LazyAccentCache::new();

#[cfg(target_os = "macos")]
thread_local! {
    static CACHE: Cell<(u64, SystemAccent)> = const { Cell::new((0, SystemAccent::DEFAULT)) };
}

#[cfg(target_os = "macos")]
#[inline]
fn default_dark() -> bool {
    crate::platform::macos::appearance::system_dark()
}

#[cfg(target_os = "macos")]
pub(super) fn initial_dark(theme_arg: Option<&str>) -> bool {
    match theme_arg {
        Some("light") => false,
        Some("dark") => true,
        _ if NSThread::is_main_thread() => default_dark(),
        _ => false,
    }
}

#[cfg(target_os = "macos")]
fn resolve_missing(missing: u8) -> SystemAccent {
    let (light, dark) = read_polarities(missing);
    let (stamp, accent) = SHARED.merge_resolved(light, dark);
    CACHE.with(|c| c.set((stamp, accent)));
    accent
}

#[cfg(target_os = "macos")]
fn current_with_mask(required: u8) -> SystemAccent {
    let req_u8 = required & RESOLVED_BOTH;
    let req = u64::from(req_u8);
    let stamp = SHARED.state();
    if stamp != 0 && (stamp & req) == req {
        let (cached_stamp, cached) = CACHE.with(Cell::get);
        if cached_stamp == stamp {
            return cached;
        }
    }
    let (stamp, accent) = SHARED.snapshot();
    let missing = req_u8 & !((stamp & MASK_ALL) as u8);
    if missing == 0 || !NSThread::is_main_thread() {
        if stamp != 0 && missing == 0 {
            CACHE.with(|c| c.set((stamp, accent)));
        }
        return accent;
    }
    ensure_watched();
    resolve_missing(missing)
}

#[cfg(target_os = "macos")]
#[doc(hidden)] pub fn current() -> SystemAccent {
    current_with_mask(RESOLVED_BOTH)
}

#[cfg(target_os = "macos")]
#[inline]
pub(super) fn current_for(dark: bool) -> SystemAccent {
    current_with_mask(polarity_bit(dark))
}

#[cfg(target_os = "macos")]
#[inline]
pub(super) fn ensure_polarity(dark: bool) {
    let bit = polarity_bit(dark);
    if (SHARED.state() & u64::from(bit)) != 0 || !NSThread::is_main_thread() {
        return;
    }
    ensure_watched();
    let _ = resolve_missing(bit);
}

#[cfg(target_os = "macos")]
fn read_polarities(mask: u8) -> (Option<PolarityColors>, Option<PolarityColors>) {
    // SAFETY: main thread (callers check); `sRGBColorSpace` is an immutable AppKit singleton.
    let space: *mut AnyObject = unsafe { msg_send![class!(NSColorSpace), sRGBColorSpace] };
    let light = (mask & RESOLVED_LIGHT != 0).then(|| resolve_all("NSAppearanceNameAqua", space));
    let dark = (mask & RESOLVED_DARK != 0).then(|| resolve_all("NSAppearanceNameDarkAqua", space));
    (light, dark)
}

/// Resolves one `NSColor` class selector in the active drawing appearance into linear sRGB.
///
/// # Safety
/// Must be called on the AppKit main thread with a valid `NSColorSpace` pointer (or null).
#[cfg(target_os = "macos")]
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
#[cfg(target_os = "macos")]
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

#[cfg(target_os = "macos")]
fn refresh_active() {
    let active = refresh_mask(
        SHARED.resolved_mask(),
        crate::platform::macos::appearance::sample_system_dark,
    );
    let (light, dark) = read_polarities(active);
    let (stamp, accent) = SHARED.replace(light, dark);
    CACHE.with(|c| c.set((stamp, accent)));
}

#[cfg(target_os = "macos")]
fn ensure_watched() {
    thread_local! {
        static WATCHING: Cell<bool> = const { Cell::new(false) };
    }
    if !NSThread::is_main_thread() || WATCHING.replace(true) {
        return;
    }
    let block = RcBlock::new(|_: NonNull<NSNotification>| {
        refresh_active();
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

#[cfg(target_os = "macos")]
pub(super) fn watch_for(dark: bool) {
    if !NSThread::is_main_thread() {
        return;
    }
    ensure_watched();
    ensure_polarity(dark);
}

#[cfg(target_os = "macos")]
#[doc(hidden)] pub fn watch() {
    if !NSThread::is_main_thread() {
        return;
    }
    ensure_watched();
    if SHARED.resolved_mask() == 0 {
        let _ = resolve_missing(polarity_bit(default_dark()));
    }
}
