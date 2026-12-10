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
    use block2::RcBlock;
    use objc2::rc::{Retained, autoreleasepool};
    use objc2::runtime::{AnyClass, AnyObject, Bool};
    use objc2::{MainThreadMarker, msg_send};
    use objc2_foundation::{NSDictionary, NSSet, NSString, NSURL, NSURLComponents, NSUserActivity};

    use super::{format_open_failure, prepare_outgoing_url, sanitize_incoming_url};
    use crate::open_url::OpenUrlError;

    const BROWSING_WEB_ACTIVITY: &str = "NSUserActivityTypeBrowsingWeb";

    fn build_ios_url(encoded: &str) -> Option<Retained<NSURL>> {
        let ns = NSString::from_str(encoded);
        NSURL::URLWithString(&ns)
            .or_else(|| NSURLComponents::componentsWithString(&ns).and_then(|c| c.URL()))
    }

    /// Opens `url` in the system handler via `UIApplication.sharedApplication.openURL:options:completionHandler:`.
    pub(crate) fn open_url(url: &str, redact_logs: bool) -> Result<(), OpenUrlError> {
        let encoded = prepare_outgoing_url(url)?;
        if MainThreadMarker::new().is_none() {
            return Err(OpenUrlError::Failed(
                "UIApplication.openURL must be called on the main thread".into(),
            ));
        }
        // SAFETY: UIKit's `UIApplication` and Foundation's `NSURL` / `NSDictionary` calls run on
        // the verified main thread inside an autorelease pool; the completion block matches
        // `void (^)(BOOL success)`.
        autoreleasepool(|_| unsafe {
            let ns_url = build_ios_url(&encoded).ok_or(OpenUrlError::Invalid)?;
            let Some(app_cls) = AnyClass::get(c"UIApplication") else {
                return Err(OpenUrlError::Failed("UIApplication unavailable".into()));
            };
            let app: *mut AnyObject = msg_send![app_cls, sharedApplication];
            if app.is_null() {
                return Err(OpenUrlError::Failed(
                    "UIApplication.sharedApplication returned nil".into(),
                ));
            }
            let options: Retained<NSDictionary<NSString, AnyObject>> = NSDictionary::new();
            let failure_log = format_open_failure(url, redact_logs);
            let completion = RcBlock::new(move |success: Bool| {
                if !success.as_bool() {
                    eprintln!("{failure_log}");
                }
            });
            let _: () = msg_send![
                app,
                openURL: &*ns_url,
                options: &*options,
                completionHandler: &*completion
            ];
            Ok(())
        })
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
        url.absoluteString()
            .is_some_and(|abs| handle_open_url(&abs.to_string()))
    }

    /// Extracts `absoluteString` from an `NSURL *` and forwards it to [`handle_open_url`].
    pub(in crate::platform::ios) unsafe fn handle_nsurl(url: *mut AnyObject) -> bool {
        autoreleasepool(|_| {
            // SAFETY: caller passes null or a valid `NSURL *` on the main thread.
            unsafe { url.as_ref() }
                .and_then(|obj| obj.downcast_ref::<NSURL>())
                .is_some_and(handle_nsurl_ref)
        })
    }

    /// Accepts either an `NSURL *` or an `NSString *` (for Objective-C callers of
    /// `[RuneView handleOpenURL:]`) and forwards it to [`handle_open_url`].
    pub(in crate::platform::ios) unsafe fn handle_nsurl_or_nsstring(obj: *mut AnyObject) -> bool {
        autoreleasepool(|_| {
            // SAFETY: caller passes null or a valid Objective-C object on the main thread.
            let Some(obj) = (unsafe { obj.as_ref() }) else {
                return false;
            };
            if let Some(s) = obj.downcast_ref::<NSString>() {
                return handle_open_url(&s.to_string());
            }
            obj.downcast_ref::<NSURL>().is_some_and(handle_nsurl_ref)
        })
    }

    /// Handles a Universal Link `NSUserActivity *` (`NSUserActivityTypeBrowsingWeb`), forwarding
    /// `activity.webpageURL` to [`handle_open_url`].
    pub(in crate::platform::ios) unsafe fn handle_user_activity(activity: *mut AnyObject) -> bool {
        autoreleasepool(|_| {
            // SAFETY: caller passes null or a valid `NSUserActivity *` on the main thread.
            let Some(activity) =
                (unsafe { activity.as_ref() }).and_then(|o| o.downcast_ref::<NSUserActivity>())
            else {
                return false;
            };
            if activity.activityType().to_string() != BROWSING_WEB_ACTIVITY {
                return false;
            }
            activity
                .webpageURL()
                .is_some_and(|url| handle_nsurl_ref(&url))
        })
    }

    /// Handles an `NSSet<UIOpenURLContext *> *` from `UISceneDelegate` (`scene:openURLContexts:`
    /// or `UISceneConnectionOptions.URLContexts`), returning `true` if at least one URL was
    /// delivered or buffered.
    pub(in crate::platform::ios) unsafe fn handle_url_contexts(contexts: *mut AnyObject) -> bool {
        autoreleasepool(|_| {
            // SAFETY: caller passes null or a valid `NSSet<UIOpenURLContext *> *` on the main thread.
            let Some(contexts) =
                (unsafe { contexts.as_ref() }).and_then(|o| o.downcast_ref::<NSSet>())
            else {
                return false;
            };
            let all = contexts.allObjects();
            let mut handled = false;
            for idx in 0..all.count() {
                let ctx = all.objectAtIndex(idx);
                // SAFETY: each element of `UIScene`'s URL contexts set is a live
                // `UIOpenURLContext` whose `URL` property returns `NSURL *`.
                let url: Option<Retained<NSURL>> = unsafe { msg_send![&*ctx, URL] };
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
pub(crate) use native::open_url;
#[cfg(target_os = "ios")]
pub(super) use native::{
    handle_nsurl, handle_nsurl_or_nsstring, handle_url_contexts, handle_user_activity,
};