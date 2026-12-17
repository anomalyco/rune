//! iOS `UIViewController` system chrome control (supported interface orientations, status bar
//! visibility/style, home indicator auto-hide, and deferred screen-edge system gestures).
//!
//! Pure UIKit constant mappings and update-plan decisions compile on every target so off-device
//! tests verify exact `UIInterfaceOrientationMask`, `UIStatusBarStyle`, `UIRectEdge`, and iOS 16+
//! vs legacy orientation refresh routing.

use crate::{Orientations, ScreenEdges, StatusBarStyle, SystemChrome};

/// `UIInterfaceOrientationMaskPortrait = (1 << UIInterfaceOrientationPortrait)` (`1 << 1`).
pub(crate) const UI_INTERFACE_ORIENTATION_MASK_PORTRAIT: usize = 1 << 1;
/// `UIInterfaceOrientationMaskPortraitUpsideDown = (1 << UIInterfaceOrientationPortraitUpsideDown)` (`1 << 2`).
pub(crate) const UI_INTERFACE_ORIENTATION_MASK_PORTRAIT_UPSIDE_DOWN: usize = 1 << 2;
/// `UIInterfaceOrientationMaskLandscapeRight = (1 << UIInterfaceOrientationLandscapeRight)` (`1 << 3`).
pub(crate) const UI_INTERFACE_ORIENTATION_MASK_LANDSCAPE_RIGHT: usize = 1 << 3;
/// `UIInterfaceOrientationMaskLandscapeLeft = (1 << UIInterfaceOrientationLandscapeLeft)` (`1 << 4`).
pub(crate) const UI_INTERFACE_ORIENTATION_MASK_LANDSCAPE_LEFT: usize = 1 << 4;
/// `UIInterfaceOrientationMaskAllButUpsideDown`.
#[cfg_attr(not(any(target_os = "ios", test)), allow(dead_code))]
pub(crate) const UI_INTERFACE_ORIENTATION_MASK_ALL_BUT_UPSIDE_DOWN: usize =
    UI_INTERFACE_ORIENTATION_MASK_PORTRAIT
        | UI_INTERFACE_ORIENTATION_MASK_LANDSCAPE_LEFT
        | UI_INTERFACE_ORIENTATION_MASK_LANDSCAPE_RIGHT;

/// `UIStatusBarStyleDefault` (`0`).
pub(crate) const UI_STATUS_BAR_STYLE_DEFAULT: isize = 0;
/// `UIStatusBarStyleLightContent` (`1`).
pub(crate) const UI_STATUS_BAR_STYLE_LIGHT_CONTENT: isize = 1;
/// `UIStatusBarStyleDarkContent` (`3`, iOS 13+).
pub(crate) const UI_STATUS_BAR_STYLE_DARK_CONTENT: isize = 3;

/// `UIRectEdgeNone` (`0`).
pub(crate) const UI_RECT_EDGE_NONE: usize = 0;
/// `UIRectEdgeTop` (`1 << 0`).
pub(crate) const UI_RECT_EDGE_TOP: usize = 1 << 0;
/// `UIRectEdgeLeft` (`1 << 1`).
pub(crate) const UI_RECT_EDGE_LEFT: usize = 1 << 1;
/// `UIRectEdgeBottom` (`1 << 2`).
pub(crate) const UI_RECT_EDGE_BOTTOM: usize = 1 << 2;
/// `UIRectEdgeRight` (`1 << 3`).
pub(crate) const UI_RECT_EDGE_RIGHT: usize = 1 << 3;

/// Maps an optional [`Orientations`] mask to UIKit's `UIInterfaceOrientationMask`.
///
/// Returns `None` when `orientations` is `None` or [`Orientations::NONE`] so `UIViewController`
/// delegates to `[super supportedInterfaceOrientations]` instead of returning an empty mask
/// (which UIKit rejects with `NSInvalidArgumentException`).
#[inline]
#[cfg_attr(not(any(target_os = "ios", test)), allow(dead_code))]
pub(crate) const fn orientation_mask(orientations: Option<Orientations>) -> Option<usize> {
    let Some(mask) = orientations else {
        return None;
    };
    if mask.is_empty() {
        return None;
    }
    let mut raw = 0usize;
    if mask.contains(Orientations::PORTRAIT) {
        raw |= UI_INTERFACE_ORIENTATION_MASK_PORTRAIT;
    }
    if mask.contains(Orientations::PORTRAIT_UPSIDE_DOWN) {
        raw |= UI_INTERFACE_ORIENTATION_MASK_PORTRAIT_UPSIDE_DOWN;
    }
    if mask.contains(Orientations::LANDSCAPE_LEFT) {
        raw |= UI_INTERFACE_ORIENTATION_MASK_LANDSCAPE_LEFT;
    }
    if mask.contains(Orientations::LANDSCAPE_RIGHT) {
        raw |= UI_INTERFACE_ORIENTATION_MASK_LANDSCAPE_RIGHT;
    }
    Some(raw)
}

/// Maps [`StatusBarStyle`] to UIKit's `UIStatusBarStyle` (`NSInteger`).
#[inline]
#[cfg_attr(not(any(target_os = "ios", test)), allow(dead_code))]
pub(crate) const fn status_bar_style(style: StatusBarStyle) -> isize {
    match style {
        StatusBarStyle::Auto => UI_STATUS_BAR_STYLE_DEFAULT,
        StatusBarStyle::Light => UI_STATUS_BAR_STYLE_LIGHT_CONTENT,
        StatusBarStyle::Dark => UI_STATUS_BAR_STYLE_DARK_CONTENT,
    }
}

/// Maps [`ScreenEdges`] to UIKit's `UIRectEdge` (`NSUInteger`).
#[inline]
#[cfg_attr(not(any(target_os = "ios", test)), allow(dead_code))]
pub(crate) const fn deferred_screen_edges(edges: ScreenEdges) -> usize {
    let mut raw = UI_RECT_EDGE_NONE;
    if edges.contains(ScreenEdges::TOP) {
        raw |= UI_RECT_EDGE_TOP;
    }
    if edges.contains(ScreenEdges::LEFT) {
        raw |= UI_RECT_EDGE_LEFT;
    }
    if edges.contains(ScreenEdges::BOTTOM) {
        raw |= UI_RECT_EDGE_BOTTOM;
    }
    if edges.contains(ScreenEdges::RIGHT) {
        raw |= UI_RECT_EDGE_RIGHT;
    }
    raw
}

/// How UIKit should be notified when `supportedInterfaceOrientations` changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(any(target_os = "ios", test)), allow(dead_code))]
pub(crate) enum OrientationRefresh {
    /// Orientations did not change.
    None,
    /// iOS 16+: call `[vc setNeedsUpdateOfSupportedInterfaceOrientations]`.
    Ios16,
    /// iOS < 16 fallback: call `[UIViewController attemptRotationToDeviceOrientation]`.
    Legacy,
}

/// Exact set of UIKit `UIViewController` invalidation calls owed for a `prev -> next` transition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(any(target_os = "ios", test)), allow(dead_code))]
pub(crate) struct ChromeUpdatePlan {
    pub(crate) status_bar: bool,
    pub(crate) home_indicator: bool,
    pub(crate) deferred_edges: bool,
    pub(crate) orientations: OrientationRefresh,
}

impl ChromeUpdatePlan {
    /// Returns `true` when at least one UIKit appearance/orientation update is needed.
    #[inline]
    #[cfg_attr(not(any(target_os = "ios", test)), allow(dead_code))]
    pub(crate) const fn any(self) -> bool {
        self.status_bar
            || self.home_indicator
            || self.deferred_edges
            || !matches!(self.orientations, OrientationRefresh::None)
    }
}

/// Plans which UIKit update selectors to invoke for a `prev -> next` [`SystemChrome`] transition.
#[inline]
#[cfg_attr(not(any(target_os = "ios", test)), allow(dead_code))]
pub(crate) const fn plan_update(
    prev: SystemChrome,
    next: SystemChrome,
    supports_ios16_orientations: bool,
) -> ChromeUpdatePlan {
    let diff = prev.diff(next);
    let orientations = if !diff.orientations {
        OrientationRefresh::None
    } else if supports_ios16_orientations {
        OrientationRefresh::Ios16
    } else {
        OrientationRefresh::Legacy
    };
    ChromeUpdatePlan {
        status_bar: diff.status_bar,
        home_indicator: diff.home_indicator,
        deferred_edges: diff.deferred_edges,
        orientations,
    }
}

/// C-ABI snapshot of [`SystemChrome`] matching `RuneIosSystemChrome` in `RuneView.h` for embedded
/// Swift / Objective-C `RuneViewController` hosts.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(any(target_os = "ios", test)), allow(dead_code))]
pub struct FfiSystemChrome {
    /// `UIInterfaceOrientationMask` bits (`0` when `has_orientations` is `false`).
    pub orientation_mask: u32,
    /// `true` when `orientation_mask` overrides the default `supportedInterfaceOrientations`.
    pub has_orientations: bool,
    /// `prefersStatusBarHidden`.
    pub status_bar_hidden: bool,
    /// `UIStatusBarStyle` (`0 = Default`, `1 = LightContent`, `3 = DarkContent`).
    pub status_bar_style: i32,
    /// `prefersHomeIndicatorAutoHidden`.
    pub home_indicator_auto_hidden: bool,
    /// `UIRectEdge` bitmask (`preferredScreenEdgesDeferringSystemGestures`).
    pub deferred_system_gesture_edges: u32,
}

impl FfiSystemChrome {
    /// Converts [`SystemChrome`] into its C-ABI UIKit snapshot.
    #[inline]
    #[cfg_attr(not(any(target_os = "ios", test)), allow(dead_code))]
    pub const fn from_chrome(chrome: SystemChrome) -> Self {
        let (has_orientations, mask) = match orientation_mask(chrome.orientations) {
            Some(bits) => (true, bits as u32),
            None => (false, 0),
        };
        Self {
            orientation_mask: mask,
            has_orientations,
            status_bar_hidden: chrome.status_bar_hidden,
            status_bar_style: status_bar_style(chrome.status_bar_style) as i32,
            home_indicator_auto_hidden: chrome.home_indicator_auto_hidden,
            deferred_system_gesture_edges: deferred_screen_edges(
                chrome.deferred_system_gesture_edges,
            ) as u32,
        }
    }
}

#[cfg(target_os = "ios")]
#[allow(unsafe_code)]
mod native {
    use std::ffi::CStr;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::ptr;
    use std::sync::OnceLock;

    use rune_objc::{
        AnyObject, BOOL, Class, NO, Retained, Sel, from_objc_bool, ivar_ptr_mut, lookup_class,
        msg_send, msg_send_super, objc_bool, sel,
    };

    use crate::SystemChrome;
    use crate::platform::ios::host::objc::{add_method, has_ivar, responds_to, rune_subclass};

    use super::{
        OrientationRefresh, UI_INTERFACE_ORIENTATION_MASK_ALL_BUT_UPSIDE_DOWN,
        UI_RECT_EDGE_NONE, UI_STATUS_BAR_STYLE_DEFAULT, deferred_screen_edges, orientation_mask,
        plan_update, status_bar_style,
    };

    const CHROME_IVAR: &CStr = c"_runeSystemChrome";

    unsafe fn read_chrome(obj: &AnyObject) -> SystemChrome {
        // SAFETY: `_runeSystemChrome` is registered as `u16` on `RuneIosViewController`.
        let Some(slot) = (unsafe { ivar_ptr_mut::<u16>(ptr::from_ref(obj).cast_mut(), CHROME_IVAR) })
        else {
            return SystemChrome::default();
        };
        // SAFETY: `slot` points to the initialized `u16` ivar on `obj`.
        SystemChrome::from_packed_u16(unsafe { slot.read() })
    }

    unsafe fn write_chrome(obj: &AnyObject, chrome: SystemChrome) {
        // SAFETY: `_runeSystemChrome` is registered as `u16` on `RuneIosViewController`.
        if let Some(slot) = unsafe { ivar_ptr_mut::<u16>(ptr::from_ref(obj).cast_mut(), CHROME_IVAR) } {
            // SAFETY: `slot` points to the `u16` ivar on `obj`.
            unsafe { slot.write(chrome.to_packed_u16()) };
        }
    }

    fn view_controller_class() -> &'static Class {
        static CLASS: OnceLock<&'static Class> = OnceLock::new();
        rune_subclass(
            &CLASS,
            c"RuneIosViewController",
            c"UIViewController",
            |builder| {
                // SAFETY: all ivar/method encodings and signatures match UIKit's `UIViewController`.
                unsafe {
                    builder.add_ivar::<u16>(CHROME_IVAR, c"S");
                    add_method!(
                        builder,
                        sel!(supportedInterfaceOrientations),
                        c"Q@:",
                        vc_supported_orientations => extern "C-unwind" fn(*mut AnyObject, Sel) -> usize
                    );
                    add_method!(
                        builder,
                        sel!(prefersStatusBarHidden),
                        c"B@:",
                        vc_prefers_status_bar_hidden => extern "C-unwind" fn(*mut AnyObject, Sel) -> BOOL
                    );
                    add_method!(
                        builder,
                        sel!(preferredStatusBarStyle),
                        c"q@:",
                        vc_preferred_status_bar_style => extern "C-unwind" fn(*mut AnyObject, Sel) -> isize
                    );
                    add_method!(
                        builder,
                        sel!(prefersHomeIndicatorAutoHidden),
                        c"B@:",
                        vc_prefers_home_indicator_auto_hidden => extern "C-unwind" fn(*mut AnyObject, Sel) -> BOOL
                    );
                    add_method!(
                        builder,
                        sel!(preferredScreenEdgesDeferringSystemGestures),
                        c"Q@:",
                        vc_preferred_screen_edges_deferring_system_gestures => extern "C-unwind" fn(*mut AnyObject, Sel) -> usize
                    );
                }
            },
        )
    }

    extern "C-unwind" fn vc_supported_orientations(this: *mut AnyObject, _cmd: Sel) -> usize {
        catch_unwind(AssertUnwindSafe(|| {
            if this.is_null() {
                return UI_INTERFACE_ORIENTATION_MASK_ALL_BUT_UPSIDE_DOWN;
            }
            // SAFETY: `this` is a live `RuneIosViewController` on UIKit's main thread.
            let chrome = unsafe { read_chrome(&*this) };
            if let Some(mask) = orientation_mask(chrome.orientations) {
                return mask;
            }
            if let Some(superclass) = lookup_class(c"UIViewController") {
                // SAFETY: forwards to `UIViewController`'s default orientation mask on main thread.
                return unsafe {
                    msg_send_super![this, superclass, supportedInterfaceOrientations]
                };
            }
            UI_INTERFACE_ORIENTATION_MASK_ALL_BUT_UPSIDE_DOWN
        }))
        .unwrap_or(UI_INTERFACE_ORIENTATION_MASK_ALL_BUT_UPSIDE_DOWN)
    }

    extern "C-unwind" fn vc_prefers_status_bar_hidden(this: *mut AnyObject, _cmd: Sel) -> BOOL {
        catch_unwind(AssertUnwindSafe(|| {
            if this.is_null() {
                return NO;
            }
            // SAFETY: `this` is a live `RuneIosViewController` on UIKit's main thread.
            objc_bool(unsafe { read_chrome(&*this) }.status_bar_hidden)
        }))
        .unwrap_or(NO)
    }

    extern "C-unwind" fn vc_preferred_status_bar_style(this: *mut AnyObject, _cmd: Sel) -> isize {
        catch_unwind(AssertUnwindSafe(|| {
            if this.is_null() {
                return UI_STATUS_BAR_STYLE_DEFAULT;
            }
            // SAFETY: `this` is a live `RuneIosViewController` on UIKit's main thread.
            status_bar_style(unsafe { read_chrome(&*this) }.status_bar_style)
        }))
        .unwrap_or(UI_STATUS_BAR_STYLE_DEFAULT)
    }

    extern "C-unwind" fn vc_prefers_home_indicator_auto_hidden(
        this: *mut AnyObject,
        _cmd: Sel,
    ) -> BOOL {
        catch_unwind(AssertUnwindSafe(|| {
            if this.is_null() {
                return NO;
            }
            // SAFETY: `this` is a live `RuneIosViewController` on UIKit's main thread.
            objc_bool(unsafe { read_chrome(&*this) }.home_indicator_auto_hidden)
        }))
        .unwrap_or(NO)
    }

    extern "C-unwind" fn vc_preferred_screen_edges_deferring_system_gestures(
        this: *mut AnyObject,
        _cmd: Sel,
    ) -> usize {
        catch_unwind(AssertUnwindSafe(|| {
            if this.is_null() {
                return UI_RECT_EDGE_NONE;
            }
            // SAFETY: `this` is a live `RuneIosViewController` on UIKit's main thread.
            deferred_screen_edges(unsafe { read_chrome(&*this) }.deferred_system_gesture_edges)
        }))
        .unwrap_or(UI_RECT_EDGE_NONE)
    }

    /// Walks the `UIResponder` chain from `view` to its hosting `UIViewController`, falling back
    /// to `view.window.rootViewController` without advancing into presented modal controllers.
    unsafe fn owning_view_controller(view: &AnyObject) -> Option<Retained<AnyObject>> {
        let vc_cls = lookup_class(c"UIViewController")?;
        // SAFETY: responder-chain and window queries run on UIKit's main thread.
        unsafe {
            let mut responder: *mut AnyObject = msg_send![view, nextResponder];
            while !responder.is_null() {
                let is_vc: BOOL = msg_send![responder, isKindOfClass: ptr::from_ref(vc_cls)];
                if from_objc_bool(is_vc) {
                    return Retained::retain_raw(responder);
                }
                responder = msg_send![responder, nextResponder];
            }
            let window: *mut AnyObject = msg_send![view, window];
            if !window.is_null() {
                let root: *mut AnyObject = msg_send![window, rootViewController];
                if !root.is_null() {
                    return Retained::retain_raw(root);
                }
            }
        }
        None
    }

    /// Creates a `RuneIosViewController` pre-seeded with `initial` [`SystemChrome`] preferences.
    pub(in crate::platform::ios) unsafe fn new_root_view_controller(
        initial: SystemChrome,
    ) -> Option<Retained<AnyObject>> {
        let cls = view_controller_class();
        // SAFETY: allocates a +1 owned `RuneIosViewController` on UIKit's main thread.
        let raw: *mut AnyObject = unsafe { msg_send![cls, new] };
        // SAFETY: `raw` is null or a +1 owned instance returned by `+new`.
        let vc = unsafe { Retained::from_retained(raw) }?;
        // SAFETY: `vc` is a freshly allocated `RuneIosViewController`.
        unsafe { write_chrome(&vc, initial) };
        Some(vc)
    }

    /// Pushes updated [`SystemChrome`] preferences to `view`'s hosting `UIViewController` and
    /// triggers the exact UIKit invalidation selectors owed for the change.
    ///
    /// Must be called on UIKit's main thread with no `RuneView` `RefCell` borrows held so any
    /// synchronous layout, safe-area, or trait callbacks UIKit fires cannot re-enter mutably.
    pub(in crate::platform::ios) unsafe fn sync_view_controller_chrome(
        view: &AnyObject,
        next: SystemChrome,
    ) {
        // SAFETY: caller guarantees UIKit's main thread and a live `RuneView`.
        let Some(vc) = (unsafe { owning_view_controller(view) }) else {
            return;
        };
        if has_ivar(&vc, CHROME_IVAR) {
            // SAFETY: `vc` is a strongly retained `RuneIosViewController` on the main thread.
            let prev = unsafe { read_chrome(&vc) };
            // SAFETY: `respondsToSelector:` is safe on any live `UIViewController` on main thread.
            let supports_ios16 = unsafe {
                responds_to(
                    vc.as_ptr(),
                    sel!(setNeedsUpdateOfSupportedInterfaceOrientations),
                )
            };
            let plan = plan_update(prev, next, supports_ios16);
            if !plan.any() {
                return;
            }
            // SAFETY: update stored preferences before notifying UIKit so immediate re-queries
            // observe the new state.
            unsafe { write_chrome(&*vc, next) };
            if plan.status_bar {
                // SAFETY: standard `UIViewController` main-thread method (iOS 7+).
                unsafe {
                    let () = msg_send![&*vc, setNeedsStatusBarAppearanceUpdate];
                }
            }
            if plan.home_indicator {
                // SAFETY: standard `UIViewController` main-thread method (iOS 11+).
                unsafe {
                    let () = msg_send![&*vc, setNeedsUpdateOfHomeIndicatorAutoHidden];
                }
            }
            if plan.deferred_edges {
                // SAFETY: standard `UIViewController` main-thread method (iOS 11+).
                unsafe {
                    let () = msg_send![&*vc, setNeedsUpdateOfScreenEdgesDeferringSystemGestures];
                }
            }
            match plan.orientations {
                OrientationRefresh::None => {}
                OrientationRefresh::Ios16 => {
                    // SAFETY: verified via `respondsToSelector:` above (iOS 16+).
                    unsafe {
                        let () = msg_send![&*vc, setNeedsUpdateOfSupportedInterfaceOrientations];
                    }
                }
                OrientationRefresh::Legacy => {
                    if let Some(vc_cls) = lookup_class(c"UIViewController") {
                        // SAFETY: legacy orientation refresh class method for iOS < 16.
                        let has_legacy: BOOL = unsafe {
                            msg_send![
                                vc_cls,
                                respondsToSelector: sel!(attemptRotationToDeviceOrientation)
                            ]
                        };
                        if from_objc_bool(has_legacy) {
                            // SAFETY: verified via `respondsToSelector:` on main thread.
                            unsafe {
                                let () = msg_send![vc_cls, attemptRotationToDeviceOrientation];
                            }
                        }
                    }
                }
            }
            return;
        }
        // Embedded host (such as Swift `RuneViewController`): notify via `@objc` hook if present.
        // SAFETY: `vc` is a strongly retained `UIViewController` on the main thread.
        let has_hook = unsafe { responds_to(vc.as_ptr(), sel!(runeSystemChromeDidChange)) };
        if has_hook {
            // SAFETY: verified via `respondsToSelector:` on the main thread.
            unsafe {
                let () = msg_send![&*vc, runeSystemChromeDidChange];
            }
        }
    }
}

#[cfg(target_os = "ios")]
pub(super) use native::{new_root_view_controller, sync_view_controller_chrome};