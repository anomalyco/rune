//! `UNUserNotificationCenterDelegate` registration and notification-response parsing.

use std::ffi::CStr;
use std::ptr;
use std::sync::{Once, OnceLock};

use block2::Block;
use objc2::runtime::{AnyClass, AnyObject, AnyProtocol, ClassBuilder, Sel};
use objc2::{class, msg_send, sel};

use crate::Click;
use crate::ios_format;

use super::{center, string};

/// Extracts a [`Click`] and optional response deduplication key from a `UNNotificationResponse`.
/// Returns `None` for dismiss actions or malformed null responses.
unsafe fn click_and_key(response: *mut AnyObject) -> Option<(Click, Option<String>)> {
    if response.is_null() {
        return None;
    }
    // SAFETY: caller passes a live `UNNotificationResponse` inside an autorelease pool; every
    // intermediate pointer is checked for null and `isKindOfClass:` guards `NSString` /
    // `UNTextInputNotificationResponse` accesses.
    unsafe {
        let notification: *mut AnyObject = msg_send![response, notification];
        if notification.is_null() {
            return None;
        }
        let request: *mut AnyObject = msg_send![notification, request];
        if request.is_null() {
            return None;
        }
        let id = string(msg_send![request, identifier]).unwrap_or_default();
        let date_secs: Option<f64> = {
            let has_date: bool = msg_send![notification, respondsToSelector: sel!(date)];
            if has_date {
                let date: *mut AnyObject = msg_send![notification, date];
                if date.is_null() {
                    None
                } else {
                    let t: f64 = msg_send![date, timeIntervalSinceReferenceDate];
                    Some(t)
                }
            } else {
                None
            }
        };
        let content: *mut AnyObject = msg_send![request, content];
        let info: *mut AnyObject =
            if content.is_null() { ptr::null_mut() } else { msg_send![content, userInfo] };
        let mut pairs = Vec::new();
        if !info.is_null() {
            let keys: *mut AnyObject = msg_send![info, allKeys];
            if !keys.is_null() {
                let n: usize = msg_send![keys, count];
                let str_cls = class!(NSString);
                for i in 0..n {
                    let key: *mut AnyObject = msg_send![keys, objectAtIndex: i];
                    if key.is_null() {
                        continue;
                    }
                    let key_is_str: bool = msg_send![key, isKindOfClass: str_cls];
                    if !key_is_str {
                        continue;
                    }
                    let value: *mut AnyObject = msg_send![info, objectForKey: key];
                    if value.is_null() {
                        continue;
                    }
                    let val_is_str: bool = msg_send![value, isKindOfClass: str_cls];
                    if val_is_str {
                        pairs.push((
                            string(key).unwrap_or_default(),
                            string(value).unwrap_or_default(),
                        ));
                    }
                }
            }
        }
        let action = string(msg_send![response, actionIdentifier]);
        let user_text = if action.as_deref().is_some_and(ios_format::is_custom_action) {
            AnyClass::get(c"UNTextInputNotificationResponse").and_then(|text_cls| {
                let typed: bool = msg_send![response, isKindOfClass: text_cls];
                if typed { string(msg_send![response, userText]) } else { None }
            })
        } else {
            None
        };
        let click = ios_format::build_click(id, pairs, action.as_deref(), user_text)?;
        let dedup_key = ios_format::response_dedup_key(&click.id, click.action(), date_secs);
        Some((click, dedup_key))
    }
}

extern "C" fn did_receive(
    _this: *mut AnyObject,
    _cmd: Sel,
    _center: *mut AnyObject,
    response: *mut AnyObject,
    done: &Block<dyn Fn()>,
) {
    // Always invoke `done` even if parsing or the user's handler panics; iOS penalizes or kills
    // apps that abandon a notification response completion handler.
    crate::caught("a notification callback", (), || {
        // SAFETY: `UNUserNotificationCenter` passes a live `UNNotificationResponse` (or null in
        // synthetic calls); `click_and_key` checks null and runs inside this autorelease pool.
        let parsed = objc2::rc::autoreleasepool(|_| unsafe { click_and_key(response) });
        if let Some((click, dedup_key)) = parsed {
            crate::deliver_or_buffer(click, dedup_key);
        }
    });
    done.call(());
}

extern "C" fn will_present(
    _this: *mut AnyObject,
    _cmd: Sel,
    _center: *mut AnyObject,
    notification: *mut AnyObject,
    done: &Block<dyn Fn(usize)>,
) {
    let (has_sound, has_badge) =
        crate::caught("a notification presentation callback", (false, false), || {
            // SAFETY: `UNUserNotificationCenter` passes a live `UNNotification` (or null in
            // synthetic calls); every pointer is checked for null before messaging.
            unsafe {
                if notification.is_null() {
                    return (false, false);
                }
                let request: *mut AnyObject = msg_send![notification, request];
                if request.is_null() {
                    return (false, false);
                }
                let content: *mut AnyObject = msg_send![request, content];
                if content.is_null() {
                    return (false, false);
                }
                let sound: *mut AnyObject = msg_send![content, sound];
                let badge: *mut AnyObject = msg_send![content, badge];
                (!sound.is_null(), !badge.is_null())
            }
        });
    done.call((ios_format::presentation_options(has_sound, has_badge),));
}

fn delegate_class() -> &'static AnyClass {
    static CLASS: OnceLock<&'static AnyClass> = OnceLock::new();
    CLASS.get_or_init(|| {
        const NAME: &CStr = c"RuneIosNotificationDelegate";
        if let Some(c) = AnyClass::get(NAME) {
            return c;
        }
        let Some(mut b) = ClassBuilder::new(NAME, class!(NSObject)) else {
            return AnyClass::get(NAME).unwrap_or_else(|| class!(NSObject));
        };
        if let Some(p) = AnyProtocol::get(c"UNUserNotificationCenterDelegate") {
            b.add_protocol(p);
        }
        // SAFETY: both `did_receive` and `will_present` match the Objective-C ABI and parameter
        // types of `UNUserNotificationCenterDelegate`'s optional selectors.
        unsafe {
            b.add_method(
                sel!(userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:),
                did_receive as extern "C" fn(_, _, _, _, _),
            );
            b.add_method(
                sel!(userNotificationCenter:willPresentNotification:withCompletionHandler:),
                will_present as extern "C" fn(_, _, _, _, _),
            );
        }
        b.register()
    })
}

pub(crate) fn install_delegate() {
    static DELEGATE: Once = Once::new();
    // SAFETY: `install_delegate` is gated on `bundled()`; `new` allocates a retained delegate
    // kept alive for the process lifetime because `UNUserNotificationCenter` holds its delegate
    // weakly.
    DELEGATE.call_once(|| unsafe {
        let delegate: *mut AnyObject = msg_send![delegate_class(), new];
        if !delegate.is_null() {
            let _: () = msg_send![center(), setDelegate: delegate];
        }
    });
}
