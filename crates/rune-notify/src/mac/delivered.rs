//! Querying delivered notifications and dismissing notification groups on macOS via
//! `UNUserNotificationCenter`.

#![allow(unsafe_code)]

use std::sync::Mutex;

use rune_objc::{AnyObject, BOOL, Block, RcBlock, autoreleasepool, from_objc_bool, msg_send, sel};

use super::{center, string};
use crate::DeliveredNotification;

unsafe fn get_delivered_notifications(
    center: *mut AnyObject,
    done: &Block<dyn Fn(*mut AnyObject)>,
) {
    // SAFETY: caller guarantees `center` is a live `UNUserNotificationCenter` (or test stand-in)
    // and `done` matches `getDeliveredNotificationsWithCompletionHandler:`.
    unsafe {
        let _: () =
            msg_send![center, getDeliveredNotificationsWithCompletionHandler: done.as_ptr()];
    }
}

unsafe fn get_pending_notification_requests(
    center: *mut AnyObject,
    done: &Block<dyn Fn(*mut AnyObject)>,
) {
    // SAFETY: caller guarantees `center` is a live `UNUserNotificationCenter` (or test stand-in)
    // and `done` matches `getPendingNotificationRequestsWithCompletionHandler:`.
    unsafe {
        let _: () =
            msg_send![center, getPendingNotificationRequestsWithCompletionHandler: done.as_ptr()];
    }
}

/// Extracts [`DeliveredNotification`] metadata from an `NSArray<UNNotification *>`.
unsafe fn extract_delivered(notifications: *mut AnyObject) -> Vec<DeliveredNotification> {
    if notifications.is_null() {
        return Vec::new();
    }
    // SAFETY: caller passes a live `NSArray<UNNotification *>` inside an autorelease pool; every
    // intermediate pointer is checked for null before messaging.
    unsafe {
        let count: usize = msg_send![notifications, count];
        let mut out = Vec::with_capacity(count);
        for i in 0..count {
            let notif: *mut AnyObject = msg_send![notifications, objectAtIndex: i];
            if notif.is_null() {
                continue;
            }
            let request: *mut AnyObject = msg_send![notif, request];
            if request.is_null() {
                continue;
            }
            let id = string(msg_send![request, identifier]).unwrap_or_default();
            let content: *mut AnyObject = msg_send![request, content];
            if content.is_null() {
                out.push(DeliveredNotification { id, group: None, title: String::new() });
                continue;
            }
            let title = string(msg_send![content, title]).unwrap_or_default();
            let group = string(msg_send![content, threadIdentifier]).filter(|s| !s.is_empty());
            out.push(DeliveredNotification { id, group, title });
        }
        out
    }
}

/// Collects request identifiers from an `NSArray<UNNotificationRequest *>` whose
/// `content.threadIdentifier` matches `group`.
unsafe fn extract_pending_group_ids(requests: *mut AnyObject, group: &str) -> Vec<String> {
    if requests.is_null() {
        return Vec::new();
    }
    // SAFETY: caller passes a live `NSArray<UNNotificationRequest *>` inside an autorelease pool;
    // every intermediate pointer is checked for null before messaging.
    unsafe {
        let count: usize = msg_send![requests, count];
        let mut ids = Vec::new();
        for i in 0..count {
            let request: *mut AnyObject = msg_send![requests, objectAtIndex: i];
            if request.is_null() {
                continue;
            }
            let content: *mut AnyObject = msg_send![request, content];
            if content.is_null() {
                continue;
            }
            let thread = string(msg_send![content, threadIdentifier]);
            if thread.as_deref() == Some(group)
                && let Some(id) = string(msg_send![request, identifier]).filter(|s| !s.is_empty())
            {
                ids.push(id);
            }
        }
        ids
    }
}

pub(crate) fn delivered(cb: impl FnOnce(Vec<DeliveredNotification>) + Send + 'static) {
    if !super::bundled() {
        cb(Vec::new());
        return;
    }
    let Some(queue) = super::center_queue() else {
        eprintln!("rune-notify: failed to create serial notification dispatch queue");
        cb(Vec::new());
        return;
    };
    super::enqueue_on(queue, move || {
        // SAFETY: gated on `bundled()`, so `center()` returns the app's singleton
        // `UNUserNotificationCenter` without throwing.
        unsafe { delivered_on(center(), cb) };
    });
}

pub(in crate::mac) unsafe fn delivered_on(
    center: *mut AnyObject,
    cb: impl FnOnce(Vec<DeliveredNotification>) + Send + 'static,
) {
    if center.is_null() {
        crate::caught("a delivered-notifications callback", (), || cb(Vec::new()));
        return;
    }
    // Box so over-aligned captures stay within `rune-objc`'s 16-byte block alignment limit.
    let cb = Mutex::new(Some(Box::new(cb)));
    let done = RcBlock::new(move |notifications: *mut AnyObject| {
        crate::caught("a delivered-notifications callback", (), || {
            // SAFETY: `UNUserNotificationCenter` passes an `NSArray<UNNotification *>` (or null)
            // for this completion handler; `extract_delivered` runs inside an autorelease pool.
            let list = autoreleasepool(|| unsafe { extract_delivered(notifications) });
            let taken = cb.lock().unwrap_or_else(|e| e.into_inner()).take();
            if let Some(cb) = taken {
                cb(list);
            }
        });
    });
    // SAFETY: caller guarantees `center` is a live `UNUserNotificationCenter` (or test stand-in);
    // `&done` is a valid ObjC completion block copied by the center.
    unsafe {
        get_delivered_notifications(center, &done);
    }
}

pub(crate) fn remove_group(group: &str) {
    if group.is_empty() || !super::bundled() {
        return;
    }
    let Some(queue) = super::center_queue() else {
        eprintln!("rune-notify: failed to create serial notification dispatch queue");
        return;
    };
    let owned = group.to_owned();
    super::enqueue_on(queue, move || {
        // SAFETY: gated on `bundled()`, so `center()` returns the app's singleton
        // `UNUserNotificationCenter` without throwing.
        unsafe { remove_group_on(center(), &owned, super::remove) };
    });
}

pub(in crate::mac) unsafe fn remove_group_on(
    center: *mut AnyObject,
    group: &str,
    remove_ids: fn(&[&str]),
) {
    if center.is_null() || group.is_empty() {
        return;
    }
    // SAFETY: caller guarantees `center` is a live `UNUserNotificationCenter` (or test stand-in);
    // `respondsToSelector:` guards optional selectors on test stand-ins.
    let (has_delivered, has_pending) = unsafe {
        let d: BOOL = msg_send![center, respondsToSelector: sel!(getDeliveredNotificationsWithCompletionHandler:)];
        let p: BOOL = msg_send![center, respondsToSelector: sel!(getPendingNotificationRequestsWithCompletionHandler:)];
        (from_objc_bool(d), from_objc_bool(p))
    };
    if has_delivered {
        let target = group.to_owned();
        let done = RcBlock::new(move |notifications: *mut AnyObject| {
            crate::caught("a notification group removal callback", (), || {
                // SAFETY: `UNUserNotificationCenter` passes an `NSArray<UNNotification *>` (or null).
                let list = autoreleasepool(|| unsafe { extract_delivered(notifications) });
                let ids: Vec<&str> = list
                    .iter()
                    .filter(|n| n.group.as_deref() == Some(target.as_str()) && !n.id.is_empty())
                    .map(|n| n.id.as_str())
                    .collect();
                if !ids.is_empty() {
                    remove_ids(&ids);
                }
            });
        });
        // SAFETY: `center` responds to `getDeliveredNotificationsWithCompletionHandler:` and `&done`
        // is a valid ObjC completion block.
        unsafe {
            get_delivered_notifications(center, &done);
        }
    }
    if has_pending {
        let target = group.to_owned();
        let done = RcBlock::new(move |requests: *mut AnyObject| {
            crate::caught("a notification group removal callback", (), || {
                // SAFETY: `UNUserNotificationCenter` passes an `NSArray<UNNotificationRequest *>` (or null).
                let ids = autoreleasepool(|| unsafe {
                    extract_pending_group_ids(requests, &target)
                });
                let refs: Vec<&str> = ids.iter().map(String::as_str).collect();
                if !refs.is_empty() {
                    remove_ids(&refs);
                }
            });
        });
        // SAFETY: `center` responds to `getPendingNotificationRequestsWithCompletionHandler:` and
        // `&done` is a valid ObjC completion block.
        unsafe {
            get_pending_notification_requests(center, &done);
        }
    }
}
