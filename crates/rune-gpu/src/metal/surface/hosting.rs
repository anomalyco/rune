//! Look up the hosting window, display HDR headroom, and drawable occlusion for a Metal layer.

use std::sync::atomic::Ordering;

#[cfg(any(target_os = "macos", target_os = "ios"))]
use rune_objc::foundation::{NSObject, NSThread};
use rune_objc::quartz_core::CALayer;
#[cfg(target_os = "macos")]
use rune_objc::{AnyObject, Weak};
#[cfg(any(target_os = "macos", target_os = "ios"))]
use rune_objc::{Retained, autoreleasepool, msg_send, sel};

#[cfg(any(target_os = "macos", target_os = "ios"))]
#[derive(Clone, Copy)]
struct MainThreadMarker(());

#[cfg(any(target_os = "macos", target_os = "ios"))]
impl MainThreadMarker {
    #[inline]
    fn new() -> Option<Self> {
        NSThread::is_main_thread().then_some(Self(()))
    }
}

use super::MetalSurface;

/// Zeroing Objective-C weak references to a shallow (depth 0 or depth 1) hosting delegate and
/// `NSWindow` for a macOS `MetalSurface`. Steady-state `get_current_texture` calls validate
/// superlayer, delegate, and window identity directly without `respondsToSelector:` or ancestor
/// walks while immediately detecting reparenting, delegate swaps, view-to-window moves, and frees.
#[cfg(target_os = "macos")]
pub(super) struct CachedWindow {
    /// `None` for a detached depth-0 host directly on `MetalSurface::layer`; `Some` when `layer`
    /// has no delegate and the hosting delegate sits on `layer.superlayer()` (depth 1).
    pub(super) superlayer: Option<Weak<CALayer>>,
    delegate: Weak<AnyObject>,
    pub(super) window: Weak<NSObject>,
    pub(super) responds_occlusion: bool,
}

#[cfg(target_os = "macos")]
impl std::fmt::Debug for CachedWindow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CachedWindow")
            .field("has_superlayer", &self.superlayer.is_some())
            .field("responds_occlusion", &self.responds_occlusion)
            .finish()
    }
}

/// Default host occlusion state: consult AppKit `NSWindow.occlusionState` on the main thread
/// (or treat as non-occluded while an off-main-thread lease is active).
pub(super) const HOST_OCCLUSION_AUTO: u8 = 0;
/// Host explicitly marked the surface visible via `set_metal_surface_occluded(surface, false)`.
pub(super) const HOST_OCCLUSION_VISIBLE: u8 = 1;
/// Host explicitly marked the surface occluded via `set_metal_surface_occluded(surface, true)`.
pub(super) const HOST_OCCLUSION_OCCLUDED: u8 = 2;

/// Resolves an explicit host occlusion override or active off-main-thread lease without touching
/// AppKit, returning `None` when the caller should fall back to `-[NSWindow occlusionState]`.
#[cfg(target_os = "macos")]
#[inline]
pub(super) const fn resolve_host_occlusion(host: u8, off_main_lease: bool) -> Option<bool> {
    match host {
        HOST_OCCLUSION_VISIBLE => Some(false),
        HOST_OCCLUSION_OCCLUDED => Some(true),
        _ if off_main_lease => Some(false),
        _ => None,
    }
}

impl MetalSurface {
    /// Whether the window hosting this surface's layer is fully covered or hidden, where
    /// `nextDrawable` would wait out its timeout for a vsync that never comes. On iOS the host
    /// stops its display link while the app is in the background, so there is nothing to check.
    #[cfg(target_os = "macos")]
    pub(super) fn is_occluded(&self) -> bool {
        if let Some(occluded) = resolve_host_occlusion(
            self.host_occluded.load(Ordering::Acquire),
            self.off_main_lease.load(Ordering::Acquire),
        ) {
            return occluded;
        }
        let Some(_mtm) = occlusion_main_thread() else {
            return false;
        };
        // SAFETY: `_mtm` proves main-thread access for AppKit views and windows.
        unsafe { self.is_occluded_on_main() }
    }

    /// Cached occlusion check running inside a single autorelease pool.
    ///
    /// # Safety
    /// Caller must hold main-thread access for real AppKit views/windows (or thread-safe test doubles).
    #[cfg(target_os = "macos")]
    pub(super) unsafe fn is_occluded_on_main(&self) -> bool {
        autoreleasepool(|| {
            let snapshot = {
                let guard = self.window_cache.lock();
                guard.as_ref().map(|c| (c.superlayer.as_ref().map(Weak::load), c.delegate.load(), c.window.load(), c.responds_occlusion))
            };
            if let Some((cached_sl, Some(cached_del), Some(cached_win), responds_occ)) = snapshot {
                let cur_del = match cached_sl {
                    Some(Some(exp_sl)) if self.layer.delegate().is_none() => self
                        .layer
                        .superlayer()
                        .filter(|sl| same_obj(sl, &exp_sl))
                        .and_then(|sl| sl.delegate()),
                    Some(_) => None,
                    None => self.layer.superlayer().is_none().then(|| self.layer.delegate()).flatten(),
                };
                if let Some(cur_del) = cur_del && same_obj(&cur_del, &cached_del) {
                    // SAFETY: `cur_del` matches `cached_del` (`window` selector verified on insert); main-thread gated.
                    let cur_win_raw: *mut NSObject = unsafe { msg_send![&*cur_del, window] };
                    // SAFETY: `cur_win_raw` is null or an autoreleased `NSWindow *`.
                    let cur_win = unsafe { Retained::retain_raw(cur_win_raw) };
                    if let Some(cur_win) = cur_win && same_obj(&cur_win, &cached_win) {
                        // SAFETY: `responds_occ` verified on insert; caller holds main-thread access.
                        return responds_occ && unsafe { read_ns_window_occluded_unchecked(&cur_win) };
                    }
                }
            }

            // SAFETY: caller holds main-thread access (or uses thread-safe test doubles).
            let (resolved, next_cache) = unsafe { resolve_hosting_window_for_cache(&self.layer) };
            let prev = std::mem::replace(&mut *self.window_cache.lock(), next_cache);
            drop(prev);
            let Some((window, responds_occ)) = resolved else { return false };
            // SAFETY: `responds_occ` was just verified by `resolve_hosting_window_for_cache`.
            responds_occ && unsafe { read_ns_window_occluded_unchecked(&window) }
        })
    }

    #[cfg(not(target_os = "macos"))]
    pub(super) fn is_occluded(&self) -> bool { false }
}

/// The `NSWindow` (macOS) or `UIWindow` (iOS) hosting `layer`: the first ancestor layer whose
/// delegate answers `window` is the backing view, and its window is returned. Other delegates are
/// skipped.
///
/// Caller must ensure AppKit / UIKit main-thread access when walking a layer hosted by a real
/// `NSView` or `UIView` (production callers go through [`hosting_window_on_main`]).
#[cfg(any(target_os = "macos", target_os = "ios"))]
pub(in crate::metal) fn hosting_window(layer: &CALayer) -> Option<Retained<NSObject>> {
    // SAFETY: `layer` is a valid live `CALayer`.
    let mut current = unsafe { Retained::retain_raw(layer.as_ptr()) };
    while let Some(layer) = current {
        if let Some(delegate) = layer.delegate()
            && super::super::responds_to(&delegate, sel!(window))
        {
            // SAFETY: a layer's delegate that answers `window` is its backing NSView / UIView,
            // returning a nullable `NSWindow*` / `UIWindow*`; callers accessing real views gate
            // on `MainThreadMarker`.
            let raw: *mut NSObject = unsafe { msg_send![&*delegate, window] };
            // SAFETY: `raw` is null or an autoreleased window pointer.
            return unsafe { Retained::retain_raw(raw) };
        }
        current = layer.superlayer();
    }
    None
}

/// Returns `MainThreadMarker` on the main thread, or logs once via `warn_once` and returns `None`
/// when called off the main thread.
#[cfg(any(target_os = "macos", target_os = "ios"))]
fn require_main_thread(
    warn_once: &std::sync::Once,
    method: &str,
    effect: &str,
) -> Option<MainThreadMarker> {
    if let Some(mtm) = MainThreadMarker::new() {
        return Some(mtm);
    }
    warn_once.call_once(|| {
        rune_core::eprintln_lossy!(
            "rune: MetalSurface::{method}() was called off the main thread ({:?}); {effect}.",
            std::thread::current().id(),
        );
    });
    None
}

/// Main-thread-witnessed wrapper around [`hosting_window`] so AppKit / UIKit callers prove
/// `MainThreadMarker` before messaging a view delegate.
#[cfg(any(target_os = "macos", target_os = "ios"))]
fn hosting_window_on_main(
    layer: &CALayer,
    _mtm: MainThreadMarker,
) -> Option<Retained<NSObject>> {
    hosting_window(layer)
}

/// Reads EDR headroom selectors from a macOS `NSScreen` (or test double). Caller must ensure
/// AppKit main-thread access when passing a real `NSScreen`.
#[cfg(target_os = "macos")]
pub(in crate::metal) fn read_ns_screen_hdr_info(screen: &NSObject) -> Option<crate::types::DisplayHdrInfo> {
    use rune_objc::CGFloat;
    if !screen.responds_to_selector(sel!(maximumExtendedDynamicRangeColorComponentValue)) {
        return None;
    }
    // SAFETY: `screen` was verified to respond to `maximumExtendedDynamicRangeColorComponentValue`
    // (macOS 10.11+, returning `CGFloat`), and callers accessing real AppKit screens gate on
    // `MainThreadMarker`.
    let current: CGFloat =
        unsafe { msg_send![screen, maximumExtendedDynamicRangeColorComponentValue] };

    // `maximumPotential...` and `maximumReference...` are macOS 10.15+.
    let (potential, reference) = if super::super::os_at_least((10, 15, 0), (0, 0, 0), (0, 0, 0), (0, 0, 0)) {
        let potential = screen
            .responds_to_selector(sel!(maximumPotentialExtendedDynamicRangeColorComponentValue))
            .then(|| {
                // SAFETY: macOS 10.15+ and selector verified above; returns `CGFloat`.
                let v: CGFloat = unsafe {
                    msg_send![screen, maximumPotentialExtendedDynamicRangeColorComponentValue]
                };
                v
            });
        let reference = screen
            .responds_to_selector(sel!(maximumReferenceExtendedDynamicRangeColorComponentValue))
            .then(|| {
                // SAFETY: macOS 10.15+ and selector verified above; returns `CGFloat`.
                let v: CGFloat = unsafe {
                    msg_send![screen, maximumReferenceExtendedDynamicRangeColorComponentValue]
                };
                v
            });
        (potential, reference)
    } else {
        (None, None)
    };

    Some(crate::surface_hdr::display_hdr_info_from_headroom(
        current,
        potential,
        reference,
    ))
}

#[cfg(target_os = "macos")]
pub(super) fn display_hdr_info_for_layer(layer: &CALayer) -> Option<crate::types::DisplayHdrInfo> {
    // `NSWindow` and `NSScreen` are main-thread-only; off-thread access is UB.
    static WARN_ONCE: std::sync::Once = std::sync::Once::new();
    let mtm = require_main_thread(
        &WARN_ONCE,
        "display_hdr_info",
        "returning empty DisplayHdrInfo",
    )?;
    let screen: Retained<NSObject> = autoreleasepool(|| {
        let window = hosting_window_on_main(layer, mtm)?;
        if !window.responds_to_selector(sel!(screen)) {
            return None;
        }
        // SAFETY: main-thread gated above and `window` responds to `screen` (`-[NSWindow screen]`,
        // nullable `NSScreen*`).
        let raw: *mut NSObject = unsafe { msg_send![&*window, screen] };
        // SAFETY: `raw` is null or an autoreleased `NSScreen *`.
        unsafe { Retained::retain_raw(raw) }
    })?;
    read_ns_screen_hdr_info(&screen)
}

#[cfg(target_os = "ios")]
pub(super) fn display_hdr_info_for_layer(layer: &CALayer) -> Option<crate::types::DisplayHdrInfo> {
    use rune_objc::CGFloat;
    // `UIView`, `UIWindow`, `UIWindowScene`, and `UIScreen` are main-thread-only.
    static WARN_ONCE: std::sync::Once = std::sync::Once::new();
    let mtm = require_main_thread(
        &WARN_ONCE,
        "display_hdr_info",
        "returning empty DisplayHdrInfo",
    )?;
    // `UIScreen.currentEDRHeadroom` and `potentialEDRHeadroom` were introduced in iOS 16.0.
    if !super::super::os_at_least((0, 0, 0), (16, 0, 0), (0, 0, 0), (0, 0, 0)) {
        return None;
    }
    let screen: Retained<NSObject> = autoreleasepool(|| {
        let window = hosting_window_on_main(layer, mtm)?;
        if window.responds_to_selector(sel!(windowScene)) {
            // SAFETY: main-thread gated above; `window` responds to `windowScene`.
            let scene_raw: *mut NSObject = unsafe { msg_send![&*window, windowScene] };
            // SAFETY: `scene_raw` is null or an autoreleased `UIWindowScene *`.
            let scene = unsafe { Retained::retain_raw(scene_raw) };
            if let Some(scene) = scene
                && scene.responds_to_selector(sel!(screen))
            {
                // SAFETY: main-thread gated above; `scene` responds to `screen`.
                let ss_raw: *mut NSObject = unsafe { msg_send![&*scene, screen] };
                // SAFETY: `ss_raw` is null or an autoreleased `UIScreen *`.
                let scene_screen = unsafe { Retained::retain_raw(ss_raw) };
                if scene_screen.is_some() {
                    return scene_screen;
                }
            }
        }
        if !window.responds_to_selector(sel!(screen)) {
            return None;
        }
        // SAFETY: main-thread gated above; `window` responds to `screen`.
        let raw: *mut NSObject = unsafe { msg_send![&*window, screen] };
        // SAFETY: `raw` is null or an autoreleased `UIScreen *`.
        unsafe { Retained::retain_raw(raw) }
    })?;
    if !screen.responds_to_selector(sel!(currentEDRHeadroom)) {
        return None;
    }
    // SAFETY: main-thread gated, iOS 16.0+, and selector verified above; returns `CGFloat`.
    let current: CGFloat = unsafe { msg_send![&*screen, currentEDRHeadroom] };
    let potential = screen.responds_to_selector(sel!(potentialEDRHeadroom)).then(|| {
        // SAFETY: main-thread gated, iOS 16.0+, and selector verified above; returns `CGFloat`.
        let v: CGFloat = unsafe { msg_send![&*screen, potentialEDRHeadroom] };
        f64::from(v)
    });
    Some(crate::surface_hdr::display_hdr_info_from_headroom(
        f64::from(current),
        potential,
        None,
    ))
}

#[cfg(not(any(target_os = "macos", target_os = "ios")))]
pub(super) fn display_hdr_info_for_layer(_: &CALayer) -> Option<crate::types::DisplayHdrInfo> {
    None
}

/// `NSWindowOcclusionStateVisible` (`1 << 1`) in AppKit's `NSWindowOcclusionState` bitmask.
#[cfg(target_os = "macos")]
pub(super) const NS_WINDOW_OCCLUSION_STATE_VISIBLE: usize = 1 << 1;

/// Returns `true` when an `NSWindowOcclusionState` bitmask lacks the `Visible` bit (`1 << 1`).
#[cfg(target_os = "macos")]
pub(in crate::metal) const fn is_occlusion_state_occluded(state: usize) -> bool {
    state & NS_WINDOW_OCCLUSION_STATE_VISIBLE == 0
}

#[cfg(target_os = "macos")]
fn same_obj<T>(a: &Retained<T>, b: &Retained<T>) -> bool {
    std::ptr::eq(a.as_ptr(), b.as_ptr())
}

/// Resolves `layer`'s hosting `NSWindow` and `occlusionState` capability, returning a
/// [`CachedWindow`] only for shallow depth-0 (detached `layer`) or depth-1 (`layer.superlayer()`,
/// with no delegate on `layer`) hosts.
///
/// # Safety
/// Caller must hold main-thread access when `layer` is hosted by a real `NSView`/`NSWindow`.
#[cfg(target_os = "macos")]
unsafe fn resolve_hosting_window_for_cache(
    layer: &CALayer,
) -> (Option<(Retained<NSObject>, bool)>, Option<CachedWindow>) {
    let own_delegate = layer.delegate();
    if let Some(delegate) = &own_delegate && super::super::responds_to(delegate, sel!(window)) {
        // SAFETY: `delegate` answers `window` and caller holds main-thread access.
        let win_raw: *mut NSObject = unsafe { msg_send![&**delegate, window] };
        // SAFETY: `win_raw` is null or an autoreleased `NSWindow *`.
        let window = unsafe { Retained::retain_raw(win_raw) };
        let Some(window) = window else { return (None, None) };
        let responds_occlusion = window.responds_to_selector(sel!(occlusionState));
        let cached = layer.superlayer().is_none().then(|| CachedWindow {
            superlayer: None, delegate: Weak::from_retained(delegate), window: Weak::from_retained(&window), responds_occlusion,
        });
        return (Some((window, responds_occlusion)), cached);
    }
    let Some(superlayer) = layer.superlayer() else { return (None, None) };
    if let Some(delegate) = superlayer.delegate() && super::super::responds_to(&delegate, sel!(window)) {
        // SAFETY: `delegate` answers `window` and caller holds main-thread access.
        let win_raw: *mut NSObject = unsafe { msg_send![&*delegate, window] };
        // SAFETY: `win_raw` is null or an autoreleased `NSWindow *`.
        let window = unsafe { Retained::retain_raw(win_raw) };
        let Some(window) = window else { return (None, None) };
        let responds_occlusion = window.responds_to_selector(sel!(occlusionState));
        let cached = own_delegate.is_none().then(|| CachedWindow {
            superlayer: Some(Weak::from_retained(&superlayer)), delegate: Weak::from_retained(&delegate),
            window: Weak::from_retained(&window), responds_occlusion,
        });
        return (Some((window, responds_occlusion)), cached);
    }
    let Some(parent) = superlayer.superlayer() else { return (None, None) };
    let Some(window) = hosting_window(&parent) else { return (None, None) };
    let responds_occlusion = window.responds_to_selector(sel!(occlusionState));
    (Some((window, responds_occlusion)), None)
}

/// Reads `-[NSWindow occlusionState]` from a macOS `NSWindow` (or test double) already known
/// to answer `occlusionState`.
///
/// # Safety
///
/// Caller must have verified `window.respondsToSelector(sel!(occlusionState))` and must hold
/// `MainThreadMarker` when `window` is a real AppKit `NSWindow`.
#[cfg(target_os = "macos")]
unsafe fn read_ns_window_occluded_unchecked(window: &NSObject) -> bool {
    // SAFETY: caller verified `window` responds to `occlusionState` (an `NSWindow` property
    // returning `NSWindowOcclusionState`, `NSUInteger` / `usize`) and holds main-thread access.
    let state: usize = unsafe { msg_send![window, occlusionState] };
    is_occlusion_state_occluded(state)
}

/// Reads `-[NSWindow occlusionState]` from a macOS `NSWindow` (or test double). Returns `false`
/// (non-occluded) when the object does not answer `occlusionState`.
///
/// Caller must ensure AppKit main-thread access when passing a real `NSWindow`.
#[cfg(all(test, target_os = "macos"))]
pub(in crate::metal) fn read_ns_window_occluded(window: &NSObject) -> bool {
    if !window.responds_to_selector(sel!(occlusionState)) {
        return false;
    }
    // SAFETY: `window` was verified to respond to `occlusionState` above, and callers accessing
    // real AppKit windows gate on `MainThreadMarker`.
    unsafe { read_ns_window_occluded_unchecked(window) }
}

/// Shared main-thread witness for AppKit occlusion checks so off-thread calls log once.
#[cfg(target_os = "macos")]
fn occlusion_main_thread() -> Option<MainThreadMarker> {
    // `NSView` and `NSWindow` are main-thread-only; off-thread access is UB.
    static WARN_ONCE: std::sync::Once = std::sync::Once::new();
    require_main_thread(
        &WARN_ONCE,
        "get_current_texture",
        "skipping AppKit occlusion check",
    )
}

/// Whether the window hosting `layer` is fully covered or hidden, where `nextDrawable` would
/// wait out its timeout for a vsync that never comes.
///
/// AppKit's `-[NSView window]` and `-[NSWindow occlusionState]` are main-thread-only; calling
/// off the main thread skips AppKit and returns `false` (non-occluded) after logging once.
#[cfg(all(test, target_os = "macos"))]
pub(in crate::metal) fn occluded(layer: &CALayer) -> bool {
    let Some(mtm) = occlusion_main_thread() else {
        return false;
    };
    autoreleasepool(|| {
        let Some(window) = hosting_window_on_main(layer, mtm) else {
            return false;
        };
        read_ns_window_occluded(&window)
    })
}

#[cfg(target_os = "macos")]
impl MetalSurface {
    /// Lowers `CAMetalLayer.maximumDrawableCount` and evicts idle full-size back-buffer
    /// `IOSurface`s without redrawing or touching the currently displayed front buffer.
    ///
    /// Core Animation keeps previously allocated `IOSurface`s in the layer's pool and image queue
    /// after `setMaximumDrawableCount:2` alone, after cycling `drawableSize` without acquiring, and
    /// after acquiring at the unchanged size without presenting. Cycling `drawableSize` through
    /// `1×1`, acquiring and immediately dropping (never presenting) one `1×1` drawable, and
    /// restoring the original `drawableSize` inside one action-disabled `CATransaction` collects
    /// the idle full-size back buffers while keeping the last presented frame on screen intact.
    ///
    /// Caller must hold `self.layer_lock` and have verified `acquired_drawables == 0` with no GPU
    /// submission in flight for this surface.
    pub(super) fn demote_layer_drawables(&self, shared: &super::Shared, count: usize) {
        let can_trim = !shared.is_lost()
            && !shared.error_hub.is_destroyed_or_lost()
            && !(self.off_main_lease.load(Ordering::Acquire)
                && self.layer.presents_with_transaction());
        super::in_disabled_transaction(|| {
            self.layer.set_maximum_drawable_count(count);
            if !can_trim {
                return;
            }
            let size = self.layer.drawable_size();
            if size.width.is_finite()
                && size.height.is_finite()
                && size.width >= 1.0
                && size.height >= 1.0
                && (size.width > 1.0 || size.height > 1.0)
            {
                self.layer.set_drawable_size(rune_objc::CGSize::new(1.0, 1.0));
                autoreleasepool(|| {
                    drop(self.layer.next_drawable());
                });
                self.layer.set_drawable_size(size);
                self.post_evict.arm();
            }
        });
    }
}

impl MetalSurface {
    /// Releases `CAMetalLayer` drawables while the hosting window is hidden or minimised.
    ///
    /// Suppresses new acquires and unsubmitted `presentDrawable:` calls, shrinks `drawableSize` to
    /// `1×1` inside an action-disabled `CATransaction` (without touching `CALayer.contents`, which
    /// `CAMetalLayer` owns for its private `CAImageQueue`, and without flushing synchronously
    /// while holding `layer_lock`), reaps completed submissions, and lowers `maximumDrawableCount`
    /// to `2` once idle. Returns `true` when a drawable is still checked out or in flight on the
    /// GPU so the caller can re-run after retirement drains.
    #[cfg_attr(feature = "test-gpu-noop", allow(dead_code))]
    pub(super) fn release_hidden_drawables(&self) -> bool {
        let _layer_guard = self.layer_lock.lock();
        let _ = self.present_gate.suppress_and_bump();
        self.post_evict.reset();
        self.drawables_released.store(true, Ordering::Release);
        let shared = self.configured.lock().as_ref().map(|c| c.shared.clone());
        if let Some(shared) = &shared {
            shared.reap();
            shared.cancel_pace_wake(self.id);
        }
        self.wake_armed.store(false, Ordering::Release);
        let still_busy = self.acquired_drawables.load(Ordering::Acquire) != 0
            || shared.as_ref().is_some_and(|s| s.oldest_in_flight_surface(self.id).is_some());
        super::in_disabled_transaction(|| {
            self.layer.set_drawable_size(rune_objc::CGSize::new(1.0, 1.0));
            if !still_busy && shared.is_some() {
                // Minimum valid `CAMetalLayer.maximumDrawableCount` on Apple platforms is 2;
                // safe here because `acquired_drawables == 0` and no GPU frame is in flight.
                self.layer.set_maximum_drawable_count(2);
            }
        });
        still_busy
    }

    /// Restores `CAMetalLayer.maximumDrawableCount` and `drawableSize` to the configured dimensions
    /// and re-enables drawable acquisition and presentation.
    #[cfg_attr(feature = "test-gpu-noop", allow(dead_code))]
    pub(super) fn restore_hidden_drawables(&self, width: u32, height: u32) {
        let _layer_guard = self.layer_lock.lock();
        let was_shrunk = self.present_gate.is_suppressed()
            || self.drawables_released.load(Ordering::Acquire);
        let (shared, target_count) = match self.configured.lock().as_ref() {
            Some(cfg) => (Some(cfg.shared.clone()), Some((cfg.max_in_flight + 1).clamp(2, 3))),
            None => (None, None),
        };
        let can_lower = target_count == Some(2)
            && self.acquired_drawables.load(Ordering::Acquire) == 0
            && shared.as_ref().is_none_or(|s| {
                s.reap();
                s.oldest_in_flight_surface(self.id).is_none()
            });
        let (restored_w, restored_h) = (width.max(1), height.max(1));
        let count_applied = target_count.is_none_or(|count| count > 2 || can_lower);
        super::in_disabled_transaction(|| {
            if let Some(count) = target_count
                && (count > 2 || can_lower)
            {
                self.layer.set_maximum_drawable_count(count);
            }
            self.layer.set_drawable_size(rune_objc::CGSize::new(
                f64::from(restored_w),
                f64::from(restored_h),
            ));
        });
        if let Some(cfg) = self.configured.lock().as_mut() {
            (cfg.config.width, cfg.config.height) = (restored_w, restored_h);
        }
        if was_shrunk && (restored_w > 1 || restored_h > 1) {
            self.post_evict.arm();
        }
        self.drawables_released.store(!count_applied, Ordering::Release);
        self.present_gate.allow();
    }
}
