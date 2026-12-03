//! iOS software-keyboard frame observer (`UIKeyboardWillChangeFrameNotification` /
//! `UIKeyboardWillHideNotification`) feeding `Cx::keyboard_inset()`.
//!
//! Pure geometry and `NSValue` type-encoding checks compile on every target so bottom-overlap
//! math, offscreen dismissal, side-by-side embedded views, non-finite inputs, and `CGRect`
//! encoding validation are verified off-device.

use super::insets;

/// `UIKeyboardWillChangeFrameNotification` name.
#[cfg(target_os = "ios")]
pub(crate) const KEYBOARD_WILL_CHANGE_FRAME: &str = "UIKeyboardWillChangeFrameNotification";
/// `UIKeyboardWillHideNotification` name.
#[cfg(target_os = "ios")]
pub(crate) const KEYBOARD_WILL_HIDE: &str = "UIKeyboardWillHideNotification";
/// `UIKeyboardFrameEndUserInfoKey` dictionary key.
#[cfg(target_os = "ios")]
pub(crate) const KEYBOARD_FRAME_END_KEY: &str = "UIKeyboardFrameEndUserInfoKey";

/// Computes the bottom software-keyboard overlap height in logical points for a view whose bounds
/// are `view_bounds = [x, y, width, height]` and a keyboard end frame already converted into the
/// view's coordinate space (`kb_in_view = [x, y, width, height]`).
///
/// Returns `0.0` when either rect is non-finite or empty, or when the keyboard does not overlap
/// the view.
pub(crate) fn keyboard_inset_from_rects(view_bounds: [f32; 4], kb_in_view: [f32; 4]) -> f32 {
    if !view_bounds.iter().all(|v| v.is_finite()) || !kb_in_view.iter().all(|v| v.is_finite()) {
        return 0.0;
    }
    let [vx, vy, vw, vh] = view_bounds;
    let [kx, ky, kw, kh] = kb_in_view;
    if vw <= 0.0 || vh <= 0.0 || kw <= 0.0 || kh <= 0.0 {
        return 0.0;
    }
    let vx1 = vx + vw;
    let vy1 = vy + vh;
    let kx1 = kx + kw;
    let ky1 = ky + kh;

    let ix0 = vx.max(kx);
    let ix1 = vx1.min(kx1);
    let iy0 = vy.max(ky);
    let iy1 = vy1.min(ky1);
    if ix1 <= ix0 || iy1 <= iy0 {
        return 0.0;
    }
    let overlap = (vy1 - iy0).min(vh);
    insets::sanitize_keyboard_inset(overlap)
}

/// Validates an Objective-C `NSValue.objCType` C string as holding a `CGRect` (64-bit `double`
/// or 32-bit `float` `CGFloat` fields) before reading its bytes.
#[cfg_attr(not(any(target_os = "ios", test)), allow(dead_code))]
pub(crate) fn objc_type_is_cgrect(objc_type: &str) -> bool {
    matches!(
        objc_type,
        "{CGRect={CGPoint=dd}{CGSize=dd}}"
            | "{CGRect={CGPoint=ff}{CGSize=ff}}"
            | "{?={?=dd}{?=dd}}"
            | "{?={?=ff}{?=ff}}"
    )
}

#[cfg(target_os = "ios")]
#[allow(unsafe_code)]
mod uikit {
    use std::ffi::{CStr, c_char, c_void};
    use std::ptr;
    use std::sync::Arc;

    use block2::RcBlock;
    use objc2::encode::Encode;
    use objc2::rc::Retained;
    use objc2::runtime::{AnyClass, AnyObject, Bool};
    use objc2::{MainThreadMarker, msg_send};
    use objc2_core_foundation::{CGPoint, CGRect, CGSize};
    use objc2_foundation::NSString;

    use super::{
        KEYBOARD_FRAME_END_KEY, KEYBOARD_WILL_CHANGE_FRAME, KEYBOARD_WILL_HIDE,
        keyboard_inset_from_rects,
    };
    use crate::platform::ios::display_link::WakeSlot;
    use crate::platform::ios::machine::Event;
    use crate::platform::ios::view::step_view_retained;

    unsafe fn read_cgrect_value(value: *mut AnyObject) -> Option<CGRect> {
        if value.is_null() {
            return None;
        }
        let ns_value_cls = AnyClass::get(c"NSValue")?;
        // SAFETY: caller guarantees `value` is a live Objective-C object on the main thread.
        let is_value: Bool = unsafe { msg_send![value, isKindOfClass: ns_value_cls] };
        if !is_value.as_bool() {
            return None;
        }
        let raw_type: *const c_char = unsafe { msg_send![value, objCType] };
        if raw_type.is_null() {
            return None;
        }
        let type_str = unsafe { CStr::from_ptr(raw_type) }.to_str().ok()?;
        if !CGRect::ENCODING.equivalent_to_str(type_str) {
            return None;
        }
        let mut rect = CGRect {
            origin: CGPoint { x: 0.0, y: 0.0 },
            size: CGSize {
                width: 0.0,
                height: 0.0,
            },
        };
        // SAFETY: `objCType` matched `CGRect::ENCODING`, so `value` holds exactly one `CGRect`
        // of size `size_of::<CGRect>()`.
        let _: () = unsafe {
            msg_send![
                value,
                getValue: (&mut rect as *mut CGRect).cast::<c_void>(),
                size: std::mem::size_of::<CGRect>()
            ]
        };
        Some(rect)
    }

    unsafe fn inset_from_notification(view: &AnyObject, notification: *mut AnyObject) -> f32 {
        if notification.is_null() {
            return 0.0;
        }
        // SAFETY: `UIView.window` and `NSNotification.userInfo` are main-thread UIKit/Foundation calls.
        let window: *mut AnyObject = unsafe { msg_send![view, window] };
        if window.is_null() {
            return 0.0;
        }
        let user_info: *mut AnyObject = unsafe { msg_send![notification, userInfo] };
        if user_info.is_null() {
            return 0.0;
        }
        let key = NSString::from_str(KEYBOARD_FRAME_END_KEY);
        let value: *mut AnyObject = unsafe { msg_send![user_info, objectForKey: &*key] };
        let Some(screen_rect) = (unsafe { read_cgrect_value(value) }) else {
            return 0.0;
        };
        // Convert screen coordinates -> window coordinates -> `RuneView` local bounds coordinates.
        let win_rect: CGRect =
            unsafe { msg_send![window, convertRect: screen_rect, fromWindow: ptr::null::<AnyObject>()] };
        let kb_in_view: CGRect =
            unsafe { msg_send![view, convertRect: win_rect, fromView: ptr::null::<AnyObject>()] };
        let bounds: CGRect = unsafe { msg_send![view, bounds] };
        keyboard_inset_from_rects(
            [
                bounds.origin.x as f32,
                bounds.origin.y as f32,
                bounds.size.width as f32,
                bounds.size.height as f32,
            ],
            [
                kb_in_view.origin.x as f32,
                kb_in_view.origin.y as f32,
                kb_in_view.size.width as f32,
                kb_in_view.size.height as f32,
            ],
        )
    }

    /// Registers main-thread `NSNotificationCenter` observers for keyboard frame changes and
    /// dismissal, forwarding bottom overlap in points into `RuneView`'s `KeyboardInsetChanged`.
    ///
    /// # Safety
    /// Must be called on UIKit's main thread; returned tokens must be removed via
    /// `NSNotificationCenter.removeObserver:` on teardown.
    pub(in crate::platform::ios) unsafe fn register_observers(
        slot: Arc<WakeSlot>,
    ) -> Vec<Retained<AnyObject>> {
        let Some(center_cls) = AnyClass::get(c"NSNotificationCenter") else {
            return Vec::new();
        };
        // SAFETY: `NSNotificationCenter.defaultCenter` is a process-lifetime singleton.
        let center: Retained<AnyObject> = unsafe { msg_send![center_cls, defaultCenter] };
        let mut tokens = Vec::with_capacity(2);

        let change_slot = Arc::clone(&slot);
        let change_block = RcBlock::new(move |notification: *mut AnyObject| {
            // Main thread only: never touch `UIView` or `NSNotification` from a background thread.
            if MainThreadMarker::new().is_none() {
                return;
            }
            if let Some(view) = change_slot.upgrade() {
                // SAFETY: verified main thread with a strongly retained live `RuneView`.
                let inset = unsafe { inset_from_notification(&*view, notification) };
                unsafe { step_view_retained(&view, Event::KeyboardInsetChanged(inset)) };
            }
        });
        let change_name = NSString::from_str(KEYBOARD_WILL_CHANGE_FRAME);
        let change_token: Option<Retained<AnyObject>> = unsafe {
            msg_send![
                &*center,
                addObserverForName: &*change_name,
                object: ptr::null::<AnyObject>(),
                queue: ptr::null::<AnyObject>(),
                usingBlock: &*change_block
            ]
        };
        if let Some(token) = change_token {
            tokens.push(token);
        }

        let hide_slot = slot;
        let hide_block = RcBlock::new(move |_notification: *mut AnyObject| {
            if MainThreadMarker::new().is_none() {
                return;
            }
            if let Some(view) = hide_slot.upgrade() {
                // SAFETY: verified main thread with a strongly retained live `RuneView`.
                unsafe { step_view_retained(&view, Event::KeyboardInsetChanged(0.0)) };
            }
        });
        let hide_name = NSString::from_str(KEYBOARD_WILL_HIDE);
        let hide_token: Option<Retained<AnyObject>> = unsafe {
            msg_send![
                &*center,
                addObserverForName: &*hide_name,
                object: ptr::null::<AnyObject>(),
                queue: ptr::null::<AnyObject>(),
                usingBlock: &*hide_block
            ]
        };
        if let Some(token) = hide_token {
            tokens.push(token);
        }

        tokens
    }
}

#[cfg(target_os = "ios")]
pub(super) use uikit::register_observers;