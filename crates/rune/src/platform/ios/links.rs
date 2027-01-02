//! iOS outgoing link opening (`UIApplication.openURL:options:completionHandler:`) and incoming URL
//! scheme / universal link dispatch into [`App::on_open_url`](crate::App::on_open_url).
//!
//! URL validation, encoding, and incoming sanitization are pure Rust and compile on every host
//! target so they are unit-tested without an iOS device or simulator.

use crate::open_url::{self, OpenUrlError};
#[cfg(test)]
use crate::open_url::incoming::Inbox;
#[cfg(test)]
pub(crate) use crate::open_url::incoming::MAX_INCOMING_URL_LEN;
pub(crate) use crate::open_url::incoming::sanitize_incoming_url;

/// Validates an outgoing link (`http:`, `https:`, or `mailto:`) and percent-encodes non-ASCII
/// bytes outside an `http(s)` host so Foundation's `NSURL` / `NSURLComponents` IDNA-encodes the
/// host without mangling existing `%XX` escapes.
#[cfg_attr(not(any(target_os = "ios", test)), allow(dead_code))]
pub(crate) fn prepare_outgoing_url(url: &str) -> Result<String, OpenUrlError> {
    let checked = open_url::check(url)?;
    Ok(open_url::encode_outside_host(&checked).into_owned())
}

/// Formats the iOS asynchronous `UIApplication.openURL` completion failure line without leaking
/// sensitive URL components (or omitting the URL completely when `redact_logs` is set).
#[cfg_attr(not(any(target_os = "ios", test)), allow(dead_code))]
pub(crate) fn format_open_failure(url: &str, redact_logs: bool) -> String {
    open_url::format_failure_log(url, redact_logs, &"UIApplication failed to open URL")
}

/// Sanitizes `raw` and delivers it to `inbox`, returning `true` when accepted or buffered.
#[cfg(test)]
pub(crate) fn dispatch_incoming_url(inbox: &Inbox<String>, raw: &str) -> bool {
    let Some(url) = sanitize_incoming_url(raw) else {
        return false;
    };
    inbox.try_receive(url)
}

#[cfg(target_os = "ios")]
#[allow(unsafe_code)]
mod native {
    use rune_objc::foundation::{
        NSDictionary, NSSet, NSString, NSThread, NSURL, NSURLComponents, NSUserActivity,
    };
    use rune_objc::{
        AnyObject, BOOL, RcBlock, Retained, autoreleasepool, class, from_objc_bool, lookup_class,
        msg_send,
    };

    use super::{format_open_failure, prepare_outgoing_url, sanitize_incoming_url};
    use crate::open_url::OpenUrlError;
    use crate::platform::ios::host::objc::{downcast_ref, read_nsstring_if_kind, read_nsstring_opt};
    use crate::platform::main_queue;

    #[link(name = "UIKit", kind = "framework")]
    unsafe extern "C" {
        static UIApplicationOpenSettingsURLString: *const AnyObject;
    }

    const BROWSING_WEB_ACTIVITY: &str = "NSUserActivityTypeBrowsingWeb";

    fn build_ios_url(encoded: &str) -> Option<Retained<NSURL>> {
        let ns = NSString::from_str(encoded);
        NSURL::with_string(&ns)
            .or_else(|| NSURLComponents::with_string(&ns).and_then(|c| c.url()))
    }

    /// Calls `UIApplication.sharedApplication.openURL:options:completionHandler:` on the verified
    /// UIKit main thread inside an active autorelease pool.
    unsafe fn open_nsurl_on_main(ns_url: &NSURL, failure_log: String) -> Result<(), String> {
        let Some(app_cls) = lookup_class(c"UIApplication") else {
            return Err("UIApplication unavailable".into());
        };
        // SAFETY: caller guarantees UIKit's main thread and an active autorelease pool; the
        // completion block matches `void (^)(BOOL success)`.
        unsafe {
            let app: *mut AnyObject = msg_send![app_cls, sharedApplication];
            if app.is_null() {
                return Err("UIApplication.sharedApplication returned nil".into());
            }
            let options = NSDictionary::new();
            let completion = RcBlock::new(move |success: BOOL| {
                if !from_objc_bool(success) {
                    rune_core::eprintln_lossy!("{failure_log}");
                }
            });
            let _: () = msg_send![
                app,
                openURL: ns_url.as_ptr(),
                options: options.as_ptr(),
                completionHandler: completion.as_ptr()
            ];
        }
        Ok(())
    }

    /// Opens `url` in the system handler via `UIApplication.sharedApplication.openURL:options:completionHandler:`.
    pub(crate) fn open_url(url: &str, redact_logs: bool) -> Result<(), OpenUrlError> {
        let encoded = prepare_outgoing_url(url)?;
        if !NSThread::is_main_thread() {
            return Err(OpenUrlError::Failed(
                "UIApplication.openURL must be called on the main thread".into(),
            ));
        }
        autoreleasepool(|| {
            let ns_url = build_ios_url(&encoded).ok_or(OpenUrlError::Invalid)?;
            let failure_log = format_open_failure(url, redact_logs);
            // SAFETY: verified UIKit main thread inside an autorelease pool.
            unsafe { open_nsurl_on_main(&ns_url, failure_log) }.map_err(OpenUrlError::Failed)
        })
    }

    fn resolve_app_settings_url() -> Result<String, String> {
        // SAFETY: `UIApplicationOpenSettingsURLString` is an immutable public UIKit
        // `NSString * const` global (iOS 8+); `read_nsstring_opt` checks for null before reading.
        autoreleasepool(|| unsafe { read_nsstring_opt(UIApplicationOpenSettingsURLString) })
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "UIApplicationOpenSettingsURLString is unavailable".to_owned())
    }

    fn open_app_settings_on_main(url: &str) -> Result<(), String> {
        autoreleasepool(|| {
            let ns = NSString::from_str(url);
            let ns_url = NSURL::with_string(&ns).ok_or_else(|| {
                "NSURL.URLWithString: returned nil for app settings URL".to_owned()
            })?;
            // SAFETY: caller guarantees UIKit's main thread; runs inside an autorelease pool.
            unsafe {
                open_nsurl_on_main(
                    &ns_url,
                    "rune: UIApplication failed to open app settings".to_owned(),
                )
            }
        })
    }

    /// Opens this app's own page in iOS Settings via UIKit's public
    /// `UIApplicationOpenSettingsURLString` constant and
    /// `UIApplication.sharedApplication.openURL:options:completionHandler:`.
    ///
    /// Safe to call from any thread: runs directly on UIKit's main thread when already there, and
    /// otherwise dispatches onto the main queue.
    pub(crate) fn open_app_settings() -> Result<(), String> {
        let url = resolve_app_settings_url()?;
        if NSThread::is_main_thread() {
            open_app_settings_on_main(&url)
        } else {
            main_queue::on_main(move || {
                if let Err(err) = open_app_settings_on_main(&url) {
                    rune_core::eprintln_lossy!("rune: failed to open app settings: {err}");
                }
            });
            Ok(())
        }
    }

    /// Delivers an incoming URL (from `UIApplicationDelegate`, `UISceneDelegate`, SwiftUI
    /// `.onOpenURL`, or embedded `RuneView`) into Rune's `App::on_open_url` inbox.
    ///
    /// Returns `true` if the URL was valid and either delivered to a listening app or buffered
    /// before startup settled.
    pub fn handle_open_url(url: &str) -> bool {
        let Some(clean) = sanitize_incoming_url(url) else {
            return false;
        };
        crate::open_url::incoming::try_receive(clean)
    }

    fn handle_nsurl_ref(url: &NSURL) -> bool {
        url.absolute_string()
            .is_some_and(|abs| handle_open_url(&abs.to_string_utf8()))
    }

    /// Extracts `absoluteString` from an `NSURL *` and forwards it to [`handle_open_url`].
    pub(in crate::platform::ios) unsafe fn handle_nsurl(url: *mut AnyObject) -> bool {
        autoreleasepool(|| {
            // SAFETY: caller passes null or a valid `NSURL *` on the main thread.
            unsafe { url.as_ref().and_then(|obj| downcast_ref::<NSURL>(obj, class!(NSURL))) }
                .is_some_and(handle_nsurl_ref)
        })
    }

    /// Accepts either an `NSURL *` or an `NSString *` (for Objective-C callers of
    /// `[RuneView handleOpenURL:]`) and forwards it to [`handle_open_url`].
    pub(in crate::platform::ios) unsafe fn handle_nsurl_or_nsstring(obj: *mut AnyObject) -> bool {
        autoreleasepool(|| {
            // SAFETY: caller passes null or a valid Objective-C object on the main thread.
            let Some(obj) = (unsafe { obj.as_ref() }) else {
                return false;
            };
            // SAFETY: `obj` is a live Objective-C object.
            if let Some(s) = unsafe { read_nsstring_if_kind(obj) } {
                return handle_open_url(&s);
            }
            // SAFETY: `obj` is a live Objective-C object.
            unsafe { downcast_ref::<NSURL>(obj, class!(NSURL)) }.is_some_and(handle_nsurl_ref)
        })
    }

    /// Handles a Universal Link `NSUserActivity *` (`NSUserActivityTypeBrowsingWeb`), forwarding
    /// `activity.webpageURL` to [`handle_open_url`].
    pub(in crate::platform::ios) unsafe fn handle_user_activity(activity: *mut AnyObject) -> bool {
        autoreleasepool(|| {
            // SAFETY: caller passes null or a valid `NSUserActivity *` on the main thread.
            let Some(activity) = (unsafe {
                activity
                    .as_ref()
                    .and_then(|o| downcast_ref::<NSUserActivity>(o, class!(NSUserActivity)))
            }) else {
                return false;
            };
            if activity.activity_type().to_string_utf8() != BROWSING_WEB_ACTIVITY {
                return false;
            }
            activity
                .webpage_url()
                .is_some_and(|url| handle_nsurl_ref(&url))
        })
    }

    /// Handles an `NSSet<UIOpenURLContext *> *` from `UISceneDelegate` (`scene:openURLContexts:`
    /// or `UISceneConnectionOptions.URLContexts`), returning `true` if at least one URL was
    /// delivered or buffered.
    pub(in crate::platform::ios) unsafe fn handle_url_contexts(contexts: *mut AnyObject) -> bool {
        autoreleasepool(|| {
            // SAFETY: caller passes null or a valid `NSSet<UIOpenURLContext *> *` on the main thread.
            let Some(contexts) = (unsafe {
                contexts
                    .as_ref()
                    .and_then(|o| downcast_ref::<NSSet>(o, class!(NSSet)))
            }) else {
                return false;
            };
            let all = contexts.all_objects();
            let mut handled = false;
            for idx in 0..all.count() {
                let Some(ctx) = all.object_at_index(idx) else {
                    continue;
                };
                // SAFETY: each element of `UIScene`'s URL contexts set is a live
                // `UIOpenURLContext` whose `URL` property returns an autoreleased `NSURL *`.
                let raw_url: *mut NSURL = unsafe { msg_send![ctx.as_ptr(), URL] };
                // SAFETY: retains the returned `NSURL *` if non-null.
                let url = unsafe { Retained::retain_raw(raw_url) };
                if url.is_some_and(|u| handle_nsurl_ref(&u)) {
                    handled = true;
                }
            }
            handled
        })
    }
}

#[cfg(target_os = "ios")]
pub use native::handle_open_url;
#[cfg(target_os = "ios")]
pub(crate) use native::{open_app_settings, open_url};
#[cfg(target_os = "ios")]
pub(super) use native::{
    handle_nsurl, handle_nsurl_or_nsstring, handle_url_contexts, handle_user_activity,
};