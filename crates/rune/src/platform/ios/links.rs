//! iOS outgoing link opening (`UIApplication.openURL:options:completionHandler:`) and incoming URL
//! scheme / universal link dispatch into [`App::on_open_url`](crate::App::on_open_url).
//!
//! URL validation, encoding, and incoming sanitization are pure Rust and compile on every host
//! target so they are unit-tested without an iOS device or simulator.

use crate::open_url::{self, OpenUrlError};
#[cfg(test)]
use crate::open_url::incoming::Inbox;

/// Upper bound on an incoming URL forwarded to `App::on_open_url` (16 KiB accommodates OAuth
/// callbacks with long tokens while rejecting unbounded payloads).
pub(crate) const MAX_INCOMING_URL_LEN: usize = 16_384;

/// Validates an outgoing link (`http:`, `https:`, or `mailto:`) and percent-encodes non-ASCII
/// bytes outside an `http(s)` host so Foundation's `NSURL` / `NSURLComponents` IDNA-encodes the
/// host without mangling existing `%XX` escapes.
#[cfg_attr(not(any(target_os = "ios", test)), allow(dead_code))]
pub(crate) fn prepare_outgoing_url(url: &str) -> Result<String, OpenUrlError> {
    let checked = open_url::check(url)?;
    Ok(open_url::encode_outside_host(&checked).into_owned())
}

/// Validates and trims an incoming URL arriving from iOS (`application:openURL:options:`,
/// `application:continueUserActivity:restorationHandler:`, `scene:openURLContexts:`,
/// `RuneView.handleOpenURL:`, or `rune_ios_open_url`).
///
/// Custom app schemes (`myapp://...`), universal links (`https://...`), and `file://` URLs are
/// accepted as long as the string is non-empty, within [`MAX_INCOMING_URL_LEN`], free of control
/// characters and embedded whitespace, not scheme-relative (`//...`), and begins with a valid
/// RFC 3986 scheme followed by a non-empty body.
pub(crate) fn sanitize_incoming_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_INCOMING_URL_LEN {
        return None;
    }
    if trimmed.starts_with("//") {
        return None;
    }
    if trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return None;
    }
    let colon = trimmed.find([':', '/', '?', '#'])?;
    if trimmed.as_bytes()[colon] != b':' {
        return None;
    }
    let (scheme, rest) = trimmed.split_at(colon);
    let body = &rest[1..];
    if scheme.is_empty()
        || body.is_empty()
        || !scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        || !scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
    {
        return None;
    }
    Some(trimmed.to_owned())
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
    use objc2_foundation::{NSDictionary, NSString, NSURL, NSURLComponents};

    use super::{prepare_outgoing_url, sanitize_incoming_url};
    use crate::open_url::OpenUrlError;

    const BROWSING_WEB_ACTIVITY: &str = "NSUserActivityTypeBrowsingWeb";

    fn build_ios_url(encoded: &str) -> Option<Retained<NSURL>> {
        let ns = NSString::from_str(encoded);
        NSURL::URLWithString(&ns)
            .or_else(|| NSURLComponents::componentsWithString(&ns).and_then(|c| c.URL()))
    }

    /// Opens `url` in the system handler via `UIApplication.sharedApplication.openURL:options:completionHandler:`.
    pub(crate) fn open_url(url: &str) -> Result<(), OpenUrlError> {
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
            let label = encoded;
            let completion = RcBlock::new(move |success: Bool| {
                if !success.as_bool() {
                    eprintln!("rune: open_url({label}): UIApplication failed to open URL");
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

    /// Extracts `absoluteString` from an `NSURL *` and forwards it to [`handle_open_url`].
    pub(in crate::platform::ios) unsafe fn handle_nsurl(url: *mut AnyObject) -> bool {
        if url.is_null() {
            return false;
        }
        // SAFETY: caller passes a valid `NSURL *` on the main thread; `absoluteString` returns an
        // autoreleased `NSString *` or nil bounded by the autorelease pool.
        autoreleasepool(|_| unsafe {
            let abs: *mut NSString = msg_send![url, absoluteString];
            let Some(abs) = abs.as_ref() else {
                return false;
            };
            handle_open_url(&abs.to_string())
        })
    }

    /// Accepts either an `NSURL *` or an `NSString *` (for Objective-C callers of
    /// `[RuneView handleOpenURL:]`) and forwards it to [`handle_open_url`].
    pub(in crate::platform::ios) unsafe fn handle_nsurl_or_nsstring(obj: *mut AnyObject) -> bool {
        if obj.is_null() {
            return false;
        }
        // SAFETY: caller passes a valid Objective-C object on the main thread; class checks guard
        // the subsequent message send.
        autoreleasepool(|_| unsafe {
            if let Some(str_cls) = AnyClass::get(c"NSString") {
                let is_str: Bool = msg_send![obj, isKindOfClass: str_cls];
                if is_str.as_bool() {
                    let s: &NSString = &*obj.cast::<NSString>();
                    return handle_open_url(&s.to_string());
                }
            }
            if let Some(url_cls) = AnyClass::get(c"NSURL") {
                let is_url: Bool = msg_send![obj, isKindOfClass: url_cls];
                if is_url.as_bool() {
                    return handle_nsurl(obj);
                }
            }
            false
        })
    }

    /// Handles a Universal Link `NSUserActivity *` (`NSUserActivityTypeBrowsingWeb`), forwarding
    /// `activity.webpageURL` to [`handle_open_url`].
    pub(in crate::platform::ios) unsafe fn handle_user_activity(activity: *mut AnyObject) -> bool {
        if activity.is_null() {
            return false;
        }
        // SAFETY: caller passes a valid `NSUserActivity *` on the main thread.
        autoreleasepool(|_| unsafe {
            let kind: *mut NSString = msg_send![activity, activityType];
            let Some(kind) = kind.as_ref() else {
                return false;
            };
            if kind.to_string() != BROWSING_WEB_ACTIVITY {
                return false;
            }
            let webpage_url: *mut AnyObject = msg_send![activity, webpageURL];
            handle_nsurl(webpage_url)
        })
    }

    /// Handles an `NSSet<UIOpenURLContext *> *` from `UISceneDelegate` (`scene:openURLContexts:`
    /// or `UISceneConnectionOptions.URLContexts`), returning `true` if at least one URL was
    /// delivered or buffered.
    pub(in crate::platform::ios) unsafe fn handle_url_contexts(contexts: *mut AnyObject) -> bool {
        if contexts.is_null() {
            return false;
        }
        // SAFETY: caller passes a valid `NSSet<UIOpenURLContext *> *` on the main thread.
        autoreleasepool(|_| unsafe {
            let all: *mut AnyObject = msg_send![contexts, allObjects];
            if all.is_null() {
                return false;
            }
            let count: usize = msg_send![all, count];
            let mut handled = false;
            for idx in 0..count {
                let ctx: *mut AnyObject = msg_send![all, objectAtIndex: idx];
                if ctx.is_null() {
                    continue;
                }
                let url: *mut AnyObject = msg_send![ctx, URL];
                if handle_nsurl(url) {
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