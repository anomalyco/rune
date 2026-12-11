//! Shared Apple (`macOS` and `iOS`) `UNNotificationAttachment` creation and libdispatch expiry
//! scheduling for `UNUserNotificationCenter`.

#![allow(unsafe_code)]

use std::ffi::{CString, c_void};
use std::fs;
use std::ptr;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use objc2::runtime::AnyObject;
use objc2::{class, msg_send};

use crate::Notification;
use crate::image::{ExpiryTracker, NotificationImage, expiry_nanos_i64, materialize_temp_file};

const DISPATCH_TIME_NOW: u64 = 0;
// QOS_CLASS_UTILITY (0x11)
const QOS_CLASS_UTILITY: isize = 0x11;

#[repr(C)]
struct MachTimebaseInfo {
    numer: u32,
    denom: u32,
}

unsafe extern "C" {
    fn dispatch_time(when: u64, delta: i64) -> u64;
    fn dispatch_get_global_queue(identifier: isize, flags: usize) -> *const c_void;
    fn dispatch_after_f(
        when: u64,
        queue: *const c_void,
        context: *mut c_void,
        work: extern "C" fn(*mut c_void),
    );
    fn mach_timebase_info(info: *mut MachTimebaseInfo) -> i32;
    fn mach_absolute_time() -> u64;
}

fn monotonic_now_ms() -> u64 {
    static TIMEBASE: OnceLock<(u32, u32)> = OnceLock::new();
    let (numer, denom) = *TIMEBASE.get_or_init(|| {
        let mut info = MachTimebaseInfo { numer: 0, denom: 0 };
        // SAFETY: `info` is a live, writable `MachTimebaseInfo` struct.
        let rc = unsafe { mach_timebase_info(&mut info) };
        if rc == 0 {
            (info.numer.max(1), info.denom.max(1))
        } else {
            (1, 1)
        }
    });
    // SAFETY: `mach_absolute_time` is an infallible thread-safe monotonic clock read.
    let ticks = unsafe { mach_absolute_time() };
    let nanos = ticks as u128 * numer as u128 / denom as u128;
    (nanos / 1_000_000) as u64
}

unsafe fn ns_string(s: &str) -> *mut AnyObject {
    let c = if s.as_bytes().contains(&0) {
        CString::new(s.replace('\0', ""))
    } else {
        CString::new(s)
    }
    .unwrap_or_default();
    // SAFETY: `c` is a NUL-terminated UTF-8 string alive for the call; caller holds an
    // autorelease pool for the returned autoreleased `NSString`.
    unsafe { msg_send![class!(NSString), stringWithUTF8String: c.as_ptr()] }
}

unsafe fn make_attachment(identifier: &str, img: &NotificationImage) -> Option<*mut AnyObject> {
    let temp_path = materialize_temp_file(img)?;
    let Some(path_str) = temp_path.to_str() else {
        fs::remove_file(&temp_path).ok();
        return None;
    };
    // SAFETY: caller holds an autorelease pool; `NSURL` and `UNNotificationAttachment` selectors
    // match their Foundation / UserNotifications signatures and handle null `options` / `error`.
    let attachment: *mut AnyObject = unsafe {
        let path_ns = ns_string(path_str);
        let url: *mut AnyObject = msg_send![class!(NSURL), fileURLWithPath: path_ns];
        if url.is_null() {
            ptr::null_mut()
        } else {
            msg_send![
                class!(UNNotificationAttachment),
                attachmentWithIdentifier: ns_string(identifier),
                URL: url,
                options: ptr::null::<AnyObject>(),
                error: ptr::null_mut::<*mut AnyObject>()
            ]
        }
    };
    if attachment.is_null() {
        fs::remove_file(&temp_path).ok();
        None
    } else {
        Some(attachment)
    }
}

/// Materializes validated avatar/image attachments into temporary files and sets
/// `UNMutableNotificationContent.attachments` when any attachment succeeds.
///
/// # Safety
/// Must be called inside an Objective-C autorelease pool with a live non-null
/// `UNMutableNotificationContent` pointer.
pub(crate) unsafe fn attach_images(content: *mut AnyObject, n: &Notification) {
    if content.is_null() || (n.avatar.is_none() && n.image.is_none()) {
        return;
    }
    let mut attachments: Vec<*mut AnyObject> = Vec::with_capacity(2);
    if let Some(avatar) = &n.avatar {
        // SAFETY: caller holds an autorelease pool.
        if let Some(att) = unsafe { make_attachment("rune.avatar", avatar) } {
            attachments.push(att);
        }
    }
    if let Some(image) = &n.image {
        // SAFETY: caller holds an autorelease pool.
        if let Some(att) = unsafe { make_attachment("rune.image", image) } {
            attachments.push(att);
        }
    }
    if !attachments.is_empty() {
        // SAFETY: `attachments` holds live autoreleased `UNNotificationAttachment` pointers for
        // `NSArray::arrayWithObjects:count:` and `content` is a live `UNMutableNotificationContent`.
        unsafe {
            let array: *mut AnyObject = msg_send![
                class!(NSArray),
                arrayWithObjects: attachments.as_ptr(),
                count: attachments.len()
            ];
            let _: () = msg_send![content, setAttachments: array];
        }
    }
}

fn expiry_tracker() -> &'static Mutex<ExpiryTracker> {
    static TRACKER: OnceLock<Mutex<ExpiryTracker>> = OnceLock::new();
    TRACKER.get_or_init(|| Mutex::new(ExpiryTracker::default()))
}

struct ExpiryContext {
    id: String,
    seq: u64,
    remove_fn: fn(&[&str]),
}

extern "C" fn fire_expiry(ctx: *mut c_void) {
    if ctx.is_null() {
        return;
    }
    // SAFETY: `ctx` was allocated with `Box::into_raw` by `schedule_expiry` and ownership
    // transfers once to this libdispatch timer callback.
    let ctx = unsafe { Box::from_raw(ctx.cast::<ExpiryContext>()) };
    crate::caught("a notification expiry timer", (), || {
        let should_remove = expiry_tracker()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .complete(&ctx.id, ctx.seq);
        if should_remove {
            (ctx.remove_fn)(&[ctx.id.as_str()]);
        }
    });
}

/// Schedules automatic removal of `id` after `expires_after` on libdispatch's utility queue,
/// superseding any previous expiry timer for `id` (or cancelling it when `expires_after` is
/// `None` or zero).
pub(crate) fn schedule_expiry(
    id: &str,
    expires_after: Option<Duration>,
    remove_fn: fn(&[&str]),
) {
    let Some(delta_ns) = expiry_nanos_i64(expires_after) else {
        expiry_tracker().lock().unwrap_or_else(|e| e.into_inner()).cancel(id);
        return;
    };
    // SAFETY: `dispatch_get_global_queue` returns a system global concurrent queue valid for the
    // process lifetime (or null on failure).
    let queue = unsafe { dispatch_get_global_queue(QOS_CLASS_UTILITY, 0) };
    if queue.is_null() {
        return;
    }
    let ttl = Duration::from_nanos(delta_ns as u64);
    let now_ms = monotonic_now_ms();
    let (seq, expired) = {
        let mut tracker = expiry_tracker().lock().unwrap_or_else(|e| e.into_inner());
        tracker.arm_at(id, now_ms, ttl)
    };
    if !expired.is_empty() {
        let refs: Vec<&str> = expired.iter().map(String::as_str).collect();
        remove_fn(&refs);
    }
    let ctx = Box::into_raw(Box::new(ExpiryContext {
            id: id.to_owned(),
            seq,
            remove_fn,
        }))
        .cast::<c_void>();
    // SAFETY: `queue` is non-null from `dispatch_get_global_queue`, `dispatch_time` computes a
    // deadline relative to `DISPATCH_TIME_NOW`, and `fire_expiry` reclaims `ctx` exactly once.
    unsafe {
        let when = dispatch_time(DISPATCH_TIME_NOW, delta_ns);
        dispatch_after_f(when, queue, ctx, fire_expiry);
    }
}

/// Cancels any pending automatic expiry timers for `ids`.
pub(crate) fn cancel_expiry(ids: &[&str]) {
    let mut tracker = expiry_tracker().lock().unwrap_or_else(|e| e.into_inner());
    for id in ids {
        tracker.cancel(id);
    }
}