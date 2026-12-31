//! iOS software-keyboard frame observer (`UIKeyboardWillChangeFrameNotification` /
//! `UIKeyboardWillShowNotification` / `UIKeyboardWillHideNotification`) feeding animated
//! `Cx::keyboard_inset()` transitions.
//!
//! Pure geometry, animation-curve mapping, duration sanitization, and `NSValue` type-encoding
//! checks compile on every target so bottom-overlap math, offscreen dismissal, side-by-side
//! embedded views, non-finite inputs, UIKit curve decoding, and `CGRect` encoding validation are
//! verified off-device.

use crate::KeyboardCurve;

use super::insets;

/// `UIKeyboardWillChangeFrameNotification` name.
#[cfg(target_os = "ios")]
pub(crate) const KEYBOARD_WILL_CHANGE_FRAME: &str = "UIKeyboardWillChangeFrameNotification";
/// `UIKeyboardWillShowNotification` name.
#[cfg(target_os = "ios")]
pub(crate) const KEYBOARD_WILL_SHOW: &str = "UIKeyboardWillShowNotification";
/// `UIKeyboardWillHideNotification` name.
#[cfg(target_os = "ios")]
pub(crate) const KEYBOARD_WILL_HIDE: &str = "UIKeyboardWillHideNotification";
/// `UIKeyboardFrameBeginUserInfoKey` dictionary key.
#[cfg(target_os = "ios")]
pub(crate) const KEYBOARD_FRAME_BEGIN_KEY: &str = "UIKeyboardFrameBeginUserInfoKey";
/// `UIKeyboardFrameEndUserInfoKey` dictionary key.
#[cfg(target_os = "ios")]
pub(crate) const KEYBOARD_FRAME_END_KEY: &str = "UIKeyboardFrameEndUserInfoKey";
/// `UIKeyboardAnimationDurationUserInfoKey` dictionary key.
#[cfg(target_os = "ios")]
pub(crate) const KEYBOARD_ANIMATION_DURATION_KEY: &str = "UIKeyboardAnimationDurationUserInfoKey";
/// `UIKeyboardAnimationCurveUserInfoKey` dictionary key.
#[cfg(target_os = "ios")]
pub(crate) const KEYBOARD_ANIMATION_CURVE_KEY: &str = "UIKeyboardAnimationCurveUserInfoKey";

/// Parsed payload of a UIKit keyboard frame/show/hide notification in logical view points.
#[derive(Clone, Copy, Debug, PartialEq)]
#[cfg_attr(not(any(target_os = "ios", test)), allow(dead_code))]
pub(crate) struct KeyboardNotification {
    /// Bottom overlap at the start of the transition (`UIKeyboardFrameBeginUserInfoKey`).
    pub(crate) begin_inset: f32,
    /// Bottom overlap at the end of the transition (`UIKeyboardFrameEndUserInfoKey`).
    pub(crate) end_inset: f32,
    /// Animation duration in seconds (`UIKeyboardAnimationDurationUserInfoKey`), sanitized `>= 0`.
    pub(crate) duration_secs: f32,
    /// Animation timing curve (`UIKeyboardAnimationCurveUserInfoKey`).
    pub(crate) curve: KeyboardCurve,
}

/// Computes the bottom software-keyboard overlap height in logical points for a view whose bounds
/// are `view_bounds = [x, y, width, height]` and a keyboard frame already converted into the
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

/// Converts a UIKit `UIKeyboardAnimationCurveUserInfoKey` raw `NSInteger` into [`KeyboardCurve`].
#[cfg_attr(not(any(target_os = "ios", test)), allow(dead_code))]
#[inline]
pub(crate) const fn curve_from_uikit_raw(raw: isize) -> KeyboardCurve {
    KeyboardCurve::from_uikit_raw(raw)
}

/// Sanitizes a UIKit `UIKeyboardAnimationDurationUserInfoKey` value (seconds) into a finite,
/// bounded non-negative `f32`.
#[inline]
pub(crate) fn sanitize_animation_duration(secs: f64) -> f32 {
    if secs.is_finite() && secs > 0.0 {
        crate::runtime::sanitize_keyboard_anim_duration(secs as f32)
    } else {
        0.0
    }
}

/// Resolves a pure [`KeyboardNotification`] from view-space begin/end rects and raw UIKit
/// duration/curve user-info values. For hide notifications (`is_hide == true`), `end_inset` is
/// forced to `0.0` while preserving `begin_inset`, `duration_secs`, and `curve`.
#[cfg_attr(not(any(target_os = "ios", test)), allow(dead_code))]
pub(crate) fn keyboard_notification_from_rects(
    view_bounds: [f32; 4],
    begin_in_view: Option<[f32; 4]>,
    end_in_view: Option<[f32; 4]>,
    duration_secs: Option<f64>,
    raw_curve: Option<isize>,
    is_hide: bool,
) -> KeyboardNotification {
    let begin_inset = begin_in_view.map_or(0.0, |r| keyboard_inset_from_rects(view_bounds, r));
    let end_inset = if is_hide {
        0.0
    } else {
        end_in_view.map_or(0.0, |r| keyboard_inset_from_rects(view_bounds, r))
    };
    KeyboardNotification {
        begin_inset,
        end_inset,
        duration_secs: duration_secs.map_or(0.0, sanitize_animation_duration),
        curve: raw_curve.map_or(KeyboardCurve::IosKeyboard, curve_from_uikit_raw),
    }
}

/// Returns whether `RuneView`'s `-inputView` override should return an empty zero-sized `UIView`
/// instead of delegating to `[super inputView]`.
///
/// Since iOS 26, tapping "›" in an overflowing `UIEditMenuInteraction` reopens the edit menu as a
/// type-to-select context-menu list that calls `reloadInputViewsWithoutReset` on the first
/// responder. When non-editable text is selected, `RuneView` itself is first responder; returning
/// an empty `UIView` suppresses the system software keyboard while it is first responder.
///
/// Because `RuneTextInput` and hosted native subviews live under `RuneView` and UIKit walks
/// `-inputView` up the responder chain, `RuneView` must delegate to `[super inputView]` whenever
/// it is not itself first responder (or while tearing down), so editable text fields still receive
/// the system keyboard.
#[cfg_attr(not(any(target_os = "ios", test)), allow(dead_code))]
#[inline]
pub(crate) const fn should_use_empty_input_view(
    view_is_first_responder: bool,
    view_is_alive: bool,
) -> bool {
    view_is_first_responder && view_is_alive
}

/// Returns whether a `UIPanGestureRecognizer` velocity `(vx, vy)` should allow the interactive
/// keyboard-dismiss `UIScrollView` pan recognizer to begin. Rejects non-finite and
/// horizontal-dominant drags so horizontal carousels and edge-swipe gestures stay unaffected.
#[cfg_attr(not(any(target_os = "ios", test)), allow(dead_code))]
#[inline]
pub(crate) fn should_begin_interactive_pan(vx: f64, vy: f64) -> bool {
    vx.is_finite() && vy.is_finite() && vy.abs() >= vx.abs()
}

/// Validates an Objective-C `NSValue.objCType` C string as holding a `CGRect` (64-bit `double`
/// or 32-bit `float` `CGFloat` fields) before reading its bytes.
#[cfg(test)]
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
    use std::ffi::c_void;
    use std::ptr::{self, NonNull};
    use std::sync::Arc;

    use rune_objc::foundation::{
        NSNotification, NSNotificationCenter, NSNumber, NSString, NSThread, NSValue,
    };
    use rune_objc::{AnyObject, CGRect, RcBlock, Retained, class, msg_send};

    use super::{
        KEYBOARD_ANIMATION_CURVE_KEY, KEYBOARD_ANIMATION_DURATION_KEY, KEYBOARD_FRAME_BEGIN_KEY,
        KEYBOARD_FRAME_END_KEY, KEYBOARD_WILL_CHANGE_FRAME, KEYBOARD_WILL_HIDE, KEYBOARD_WILL_SHOW,
        KeyboardNotification, keyboard_notification_from_rects,
    };
    use crate::KeyboardCurve;
    use crate::platform::ios::display_link::WakeSlot;
    use crate::platform::ios::host::objc::downcast_ref;
    use crate::platform::ios::machine::Event;
    use crate::platform::ios::view::step_view_retained;

    fn read_cgrect_value(value: &AnyObject) -> Option<CGRect> {
        // SAFETY: `value` is a live Objective-C object from UIKit's `userInfo` dictionary.
        let value = unsafe { downcast_ref::<NSValue>(value, class!(NSValue)) }?;
        if let Some(rect) = value.get_rect() {
            return Some(rect);
        }
        #[cfg(target_pointer_width = "64")]
        let anon_enc = "{?={?=dd}{?=dd}}";
        #[cfg(target_pointer_width = "32")]
        let anon_enc = "{?={?=ff}{?=ff}}";
        if value.encoding() != Some(anon_enc) {
            return None;
        }
        let mut rect = CGRect::default();
        // SAFETY: `objCType` matched the anonymous 4-`CGFloat` rect encoding matching `CGRect`.
        unsafe {
            value.get_value_size(
                ptr::from_mut(&mut rect).cast::<c_void>(),
                std::mem::size_of::<CGRect>(),
            );
        }
        Some(rect)
    }

    unsafe fn convert_screen_rect_to_view(
        window: *mut AnyObject,
        view: &AnyObject,
        screen_rect: CGRect,
    ) -> [f32; 4] {
        // SAFETY: `window` is a live non-null `UIWindow` on the main thread; nil `fromWindow:`
        // denotes screen coordinates.
        let win_rect: CGRect = unsafe {
            msg_send![window, convertRect: screen_rect, fromWindow: ptr::null::<AnyObject>()]
        };
        // SAFETY: `view` is a live `UIView` on the main thread; nil `fromView:` denotes window
        // coordinates.
        let kb_in_view: CGRect =
            unsafe { msg_send![view, convertRect: win_rect, fromView: ptr::null::<AnyObject>()] };
        [
            kb_in_view.origin.x as f32,
            kb_in_view.origin.y as f32,
            kb_in_view.size.width as f32,
            kb_in_view.size.height as f32,
        ]
    }

    unsafe fn notification_from_uikit(
        view: &AnyObject,
        notification: &NSNotification,
        is_hide: bool,
    ) -> KeyboardNotification {
        let Some(user_info) = notification.user_info() else {
            return KeyboardNotification {
                begin_inset: 0.0,
                end_inset: 0.0,
                duration_secs: 0.0,
                curve: KeyboardCurve::IosKeyboard,
            };
        };

        let duration_key = NSString::from_str(KEYBOARD_ANIMATION_DURATION_KEY);
        let duration_secs = user_info.object_for_str_key(&duration_key).and_then(|v| {
            // SAFETY: `v` is a live Objective-C object retained from `userInfo`.
            unsafe { downcast_ref::<NSNumber>(&v, class!(NSNumber)) }.map(NSNumber::double_value)
        });

        let curve_key = NSString::from_str(KEYBOARD_ANIMATION_CURVE_KEY);
        let raw_curve = user_info.object_for_str_key(&curve_key).and_then(|v| {
            // SAFETY: `v` is a live Objective-C object retained from `userInfo`.
            unsafe { downcast_ref::<NSNumber>(&v, class!(NSNumber)) }
                .map(|n| n.long_long_value() as isize)
        });

        // SAFETY: `UIView.window` is a standard main-thread UIKit property on a live `UIView`.
        let window: *mut AnyObject = unsafe { msg_send![view, window] };
        if window.is_null() {
            return keyboard_notification_from_rects(
                [0.0; 4],
                None,
                None,
                duration_secs,
                raw_curve,
                is_hide,
            );
        }

        let begin_key = NSString::from_str(KEYBOARD_FRAME_BEGIN_KEY);
        let begin_in_view = user_info
            .object_for_str_key(&begin_key)
            .and_then(|v| read_cgrect_value(&v))
            .map(|r| unsafe { convert_screen_rect_to_view(window, view, r) });

        let end_key = NSString::from_str(KEYBOARD_FRAME_END_KEY);
        let end_in_view = user_info
            .object_for_str_key(&end_key)
            .and_then(|v| read_cgrect_value(&v))
            .map(|r| unsafe { convert_screen_rect_to_view(window, view, r) });

        // SAFETY: `UIView.bounds` is a standard main-thread property on a live `UIView`.
        let bounds: CGRect = unsafe { msg_send![view, bounds] };
        let view_bounds = [
            bounds.origin.x as f32,
            bounds.origin.y as f32,
            bounds.size.width as f32,
            bounds.size.height as f32,
        ];

        keyboard_notification_from_rects(
            view_bounds,
            begin_in_view,
            end_in_view,
            duration_secs,
            raw_curve,
            is_hide,
        )
    }

    unsafe fn add_keyboard_observer(
        center: &NSNotificationCenter,
        slot: Arc<WakeSlot>,
        name: &str,
        is_hide: bool,
    ) -> Retained<AnyObject> {
        let block = RcBlock::new(move |notification: NonNull<NSNotification>| {
            // Main thread only: never touch `UIView` or `NSNotification` from a background thread.
            if !NSThread::is_main_thread() {
                return;
            }
            if let Some(view) = slot.upgrade() {
                // SAFETY: verified main thread; Foundation passes a live `NSNotification` for
                // the duration of this callback, and `view` is strongly retained.
                let parsed =
                    unsafe { notification_from_uikit(&view, notification.as_ref(), is_hide) };
                // SAFETY: verified main thread with a strongly retained live `RuneView`.
                unsafe {
                    step_view_retained(
                        &view,
                        Event::KeyboardInsetAnimated {
                            begin: parsed.begin_inset,
                            end: parsed.end_inset,
                            duration_secs: parsed.duration_secs,
                            curve: parsed.curve,
                        },
                    );
                }
            }
        });
        let ns_name = NSString::from_str(name);
        // SAFETY: `block` captures only `Arc<WakeSlot>` (`Send + Sync`) and `bool`, checks
        // `NSThread::is_main_thread` before touching UIKit, delivers synchronously on the posting
        // queue, and the returned token is removed on teardown.
        unsafe { center.add_observer_for_name(Some(&ns_name), None, None, &block) }
    }

    /// Registers main-thread `NSNotificationCenter` observers for keyboard frame changes,
    /// presentation, and dismissal, forwarding begin/end overlap, duration, and curve into
    /// `RuneView`'s `KeyboardInsetAnimated` event.
    ///
    /// # Safety
    /// Must be called on UIKit's main thread; returned tokens must be removed via
    /// `NSNotificationCenter.removeObserver:` on teardown.
    pub(in crate::platform::ios) unsafe fn register_observers(
        slot: Arc<WakeSlot>,
    ) -> Vec<Retained<AnyObject>> {
        let center = NSNotificationCenter::default_center();
        // SAFETY: caller guarantees main-thread registration and teardown removal.
        unsafe {
            vec![
                add_keyboard_observer(&center, Arc::clone(&slot), KEYBOARD_WILL_CHANGE_FRAME, false),
                add_keyboard_observer(&center, Arc::clone(&slot), KEYBOARD_WILL_SHOW, false),
                add_keyboard_observer(&center, slot, KEYBOARD_WILL_HIDE, true),
            ]
        }
    }
}

#[cfg(target_os = "ios")]
pub(super) use uikit::register_observers;