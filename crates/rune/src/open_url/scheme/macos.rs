//! macOS URL scheme backend via `NSWorkspace` (`URLForApplicationToOpenURL:` and macOS 12+
//! `setDefaultApplicationAtURL:toOpenURLsWithScheme:completionHandler:`) and `NSBundle`.
//!
//! AppKit `NSWorkspace` calls stay on the main thread; synchronous filesystem checks
//! (`canonicalize`, `exists`) run off the UI thread via `rune_core::task::spawn`.

use std::path::Path;

/// Determines whether a macOS URL scheme handler matches the currently running `.app` bundle.
///
/// Compares canonicalized (falling back to raw) `.app` bundle paths when both are present so
/// two separate copies of an app with the same bundle identifier (such as `/Applications/App.app`
/// vs a dev build) are distinguished accurately; falls back to bundle identifier equality only
/// when a bundle path is unavailable.
///
/// May perform synchronous filesystem canonicalization when both paths are present and differ
/// syntactically; call off the UI thread when paths are not already equal.
pub(super) fn macos_handler_matches_current(
    handler_path: Option<&Path>,
    handler_id: Option<&str>,
    current_path: Option<&Path>,
    current_id: Option<&str>,
) -> bool {
    if let (Some(hp), Some(cp)) = (handler_path, current_path) {
        if hp == cp {
            return true;
        }
        return match (std::fs::canonicalize(hp), std::fs::canonicalize(cp)) {
            (Ok(ch), Ok(cc)) => ch == cc,
            _ => false,
        };
    }
    match (handler_id.filter(|s| !s.is_empty()), current_id.filter(|s| !s.is_empty())) {
        (Some(hid), Some(cid)) => hid == cid,
        _ => false,
    }
}

/// Derives a fallback application display name from a `.app` bundle path when `Info.plist` omits
/// both `CFBundleDisplayName` and `CFBundleName`.
pub(super) fn bundle_name_from_path(path: &Path) -> Option<String> {
    let stem = path.file_stem()?.to_str()?;
    (!stem.trim().is_empty()).then(|| stem.to_owned())
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod live {
    use std::path::{Path, PathBuf};

    use objc2::rc::{Retained, autoreleasepool};
    use objc2::runtime::{AnyObject, Bool};
    use objc2::{class, msg_send, sel};
    use objc2_foundation::{NSError, NSOperationQueue, NSString, NSURL};

    use super::{bundle_name_from_path, macos_handler_matches_current};
    use crate::open_url::scheme::token::{RestorePayload, UrlSchemeRestoreToken};
    use crate::open_url::scheme::{
        Reply, UrlSchemeError, UrlSchemeHandler, UrlSchemeRestore, UrlSchemeStatus,
    };

    struct MainBundleInfo {
        path: Option<PathBuf>,
        id: Option<String>,
        url: Option<Retained<NSURL>>,
        is_app_bundle: bool,
    }

    struct RawStatusSnapshot {
        handler_name: Option<String>,
        handler_path: Option<PathBuf>,
        handler_id: Option<String>,
        has_handler: bool,
        can_claim: bool,
        main_is_app_bundle: bool,
        main_path: Option<PathBuf>,
        main_id: Option<String>,
    }

    impl RawStatusSnapshot {
        /// Whether resolving `is_current_app` requires calling `std::fs::canonicalize` off the
        /// UI thread (both bundle paths exist and differ syntactically).
        fn needs_path_canonicalize(&self) -> bool {
            self.has_handler
                && self.main_is_app_bundle
                && matches!(
                    (&self.handler_path, &self.main_path),
                    (Some(hp), Some(mp)) if hp != mp
                )
        }

        fn into_status(self) -> UrlSchemeStatus {
            if !self.has_handler {
                return UrlSchemeStatus { handler: None, can_claim: self.can_claim };
            }
            let is_current_app = self.main_is_app_bundle
                && macos_handler_matches_current(
                    self.handler_path.as_deref(),
                    self.handler_id.as_deref(),
                    self.main_path.as_deref(),
                    self.main_id.as_deref(),
                );
            UrlSchemeStatus {
                handler: Some(UrlSchemeHandler {
                    name: self.handler_name,
                    path: self.handler_path,
                    id: self.handler_id,
                    is_current_app,
                }),
                can_claim: self.can_claim,
            }
        }
    }

    /// SAFETY: caller must be on the main thread inside an `autoreleasepool`.
    unsafe fn main_bundle_info() -> MainBundleInfo {
        // SAFETY: `NSBundle.mainBundle` returns a valid pointer or null on the main thread.
        let bundle: *mut AnyObject = unsafe { msg_send![class!(NSBundle), mainBundle] };
        if bundle.is_null() {
            return MainBundleInfo { path: None, id: None, url: None, is_app_bundle: false };
        }
        // SAFETY: `bundle` was verified non-null above.
        let path: Option<Retained<NSString>> = unsafe { msg_send![bundle, bundlePath] };
        // SAFETY: `bundle` was verified non-null above.
        let id: Option<Retained<NSString>> = unsafe { msg_send![bundle, bundleIdentifier] };
        // SAFETY: `bundle` was verified non-null above.
        let url: Option<Retained<NSURL>> = unsafe { msg_send![bundle, bundleURL] };
        let path_str = path.map(|p| p.to_string());
        let id_str = id.map(|s| s.to_string()).filter(|s| !s.is_empty());
        let is_app_bundle = path_str.as_deref().is_some_and(|p| p.ends_with(".app"))
            && id_str.is_some()
            && url.is_some();
        MainBundleInfo {
            path: path_str.map(PathBuf::from),
            id: id_str,
            url,
            is_app_bundle,
        }
    }

    /// SAFETY: `workspace` must be a valid non-null `NSWorkspace` pointer on the main thread.
    unsafe fn workspace_supports_set_default(workspace: *mut AnyObject) -> bool {
        // SAFETY: `respondsToSelector:` is valid on any `NSObject`.
        let responds: Bool = unsafe {
            msg_send![
                workspace,
                respondsToSelector: sel!(setDefaultApplicationAtURL:toOpenURLsWithScheme:completionHandler:)
            ]
        };
        responds.as_bool()
    }

    /// SAFETY: `bundle` must be a valid non-null `NSBundle` instance inside an `autoreleasepool`.
    unsafe fn read_bundle_display_name(bundle: &AnyObject) -> Option<String> {
        for key in ["CFBundleDisplayName", "CFBundleName"] {
            let ns_key = NSString::from_str(key);
            // SAFETY: `objectForInfoDictionaryKey:` returns an optional plist object.
            let obj: Option<Retained<AnyObject>> =
                unsafe { msg_send![bundle, objectForInfoDictionaryKey: &*ns_key] };
            let Some(obj) = obj else { continue };
            // SAFETY: `isKindOfClass:` checks dynamic class membership safely before casting.
            let is_str: Bool = unsafe { msg_send![&*obj, isKindOfClass: class!(NSString)] };
            if is_str.as_bool() {
                // SAFETY: `isKindOfClass: NSString` returned true above.
                let ns_str: &NSString = unsafe { &*Retained::as_ptr(&obj).cast::<NSString>() };
                let text = ns_str.to_string();
                if !text.trim().is_empty() {
                    return Some(text);
                }
            }
        }
        None
    }

    /// Queries AppKit/NSWorkspace for `scheme` on the main thread without performing synchronous
    /// `std::fs` canonicalization.
    ///
    /// SAFETY: runs on the main thread inside an `autoreleasepool`.
    unsafe fn query_raw_status(scheme: &str) -> Result<RawStatusSnapshot, UrlSchemeError> {
        // SAFETY: called on the main thread inside an `autoreleasepool`.
        let workspace: *mut AnyObject = unsafe { msg_send![class!(NSWorkspace), sharedWorkspace] };
        if workspace.is_null() {
            return Err(UrlSchemeError::Unsupported("NSWorkspace unavailable".into()));
        }
        // SAFETY: main thread inside `autoreleasepool`.
        let main = unsafe { main_bundle_info() };
        // SAFETY: `workspace` is non-null.
        let can_claim =
            main.is_app_bundle && unsafe { workspace_supports_set_default(workspace) };

        let probe_str = NSString::from_str(&format!("{scheme}:"));
        let Some(probe_url) = NSURL::URLWithString(&probe_str) else {
            return Err(UrlSchemeError::Invalid);
        };
        // SAFETY: `URLForApplicationToOpenURL:` takes a valid `NSURL` and returns an optional `NSURL`.
        let app_url: Option<Retained<NSURL>> =
            unsafe { msg_send![workspace, URLForApplicationToOpenURL: &*probe_url] };
        let Some(app_url) = app_url else {
            return Ok(RawStatusSnapshot {
                handler_name: None,
                handler_path: None,
                handler_id: None,
                has_handler: false,
                can_claim,
                main_is_app_bundle: main.is_app_bundle,
                main_path: main.path,
                main_id: main.id,
            });
        };

        let path = app_url
            .filePathURL()
            .and_then(|u| u.path())
            .or_else(|| app_url.path())
            .map(|p| PathBuf::from(p.to_string()));

        // SAFETY: `bundleWithURL:` returns an optional `NSBundle` for a file URL.
        let app_bundle: Option<Retained<AnyObject>> =
            unsafe { msg_send![class!(NSBundle), bundleWithURL: &*app_url] };
        let (name, id) = match app_bundle {
            Some(bundle) => {
                // SAFETY: `bundle` is a live `NSBundle`.
                let id: Option<Retained<NSString>> = unsafe { msg_send![&*bundle, bundleIdentifier] };
                // SAFETY: `bundle` is a live `NSBundle`.
                let name = unsafe { read_bundle_display_name(&bundle) }
                    .or_else(|| path.as_deref().and_then(bundle_name_from_path));
                (name, id.map(|s| s.to_string()).filter(|s| !s.is_empty()))
            }
            None => (path.as_deref().and_then(bundle_name_from_path), None),
        };

        Ok(RawStatusSnapshot {
            handler_name: name,
            handler_path: path,
            handler_id: id,
            has_handler: true,
            can_claim,
            main_is_app_bundle: main.is_app_bundle,
            main_path: main.path,
            main_id: main.id,
        })
    }

    pub(in super::super) fn status(scheme: String, reply: Reply<UrlSchemeStatus>) {
        // SAFETY: runs on the UI (main) thread, which AppKit's `NSWorkspace` requires.
        let raw = autoreleasepool(|_| unsafe { query_raw_status(&scheme) });
        let snapshot = match raw {
            Ok(s) => s,
            Err(e) => {
                reply.send(Err(e));
                return;
            }
        };
        if !snapshot.needs_path_canonicalize() {
            reply.send(Ok(snapshot.into_status()));
            return;
        }
        // Keep `std::fs::canonicalize` off the UI thread when bundle paths differ syntactically.
        let answer = reply.clone();
        if let Err(e) = rune_core::task::spawn("rune url scheme", move || {
            answer.send(Ok(snapshot.into_status()));
        }) {
            reply.send(Err(UrlSchemeError::Failed(format!("thread: {e}"))));
        }
    }

    pub(in super::super) fn register(scheme: String, reply: Reply<()>) {
        // SAFETY: runs on the UI (main) thread; `NSWorkspace` copies the completion block.
        autoreleasepool(|_| unsafe {
            let unsupported = |why: &str| reply.send(Err(UrlSchemeError::Unsupported(why.into())));
            let main = main_bundle_info();
            let Some(url) = main.url.filter(|_| main.is_app_bundle) else {
                return unsupported(
                    "the app isn't running from an .app bundle with a bundle identifier",
                );
            };
            let workspace: *mut AnyObject = msg_send![class!(NSWorkspace), sharedWorkspace];
            if workspace.is_null() {
                return unsupported("NSWorkspace unavailable");
            }
            if !workspace_supports_set_default(workspace) {
                return unsupported("needs macOS 12 or later");
            }
            let ns_scheme = NSString::from_str(&scheme);
            let answer = reply.clone();
            let done = block2::RcBlock::new(move |error: *mut NSError| {
                answer.send(match error.as_ref() {
                    Some(e) => Err(UrlSchemeError::Failed(e.localizedDescription().to_string())),
                    None => Ok(()),
                });
            });
            let _: () = msg_send![
                workspace,
                setDefaultApplicationAtURL: &*url,
                toOpenURLsWithScheme: &*ns_scheme,
                completionHandler: &*done
            ];
        });
    }

    pub(in super::super) fn claim(scheme: String, reply: Reply<UrlSchemeRestoreToken>) {
        // SAFETY: runs on the UI (main) thread; snapshots prior handler before claiming.
        autoreleasepool(|_| unsafe {
            let unsupported = |why: &str| reply.send(Err(UrlSchemeError::Unsupported(why.into())));
            let main = main_bundle_info();
            let Some(url) = main.url.filter(|_| main.is_app_bundle) else {
                return unsupported(
                    "the app isn't running from an .app bundle with a bundle identifier",
                );
            };
            let workspace: *mut AnyObject = msg_send![class!(NSWorkspace), sharedWorkspace];
            if workspace.is_null() {
                return unsupported("NSWorkspace unavailable");
            }
            if !workspace_supports_set_default(workspace) {
                return unsupported("needs macOS 12 or later");
            }
            let previous_app_path = query_raw_status(&scheme)
                .ok()
                .filter(|s| s.has_handler)
                .and_then(|s| s.handler_path)
                .map(|p| p.to_string_lossy().into_owned());
            let token = match UrlSchemeRestoreToken::encode(
                &scheme,
                &RestorePayload::Macos { previous_app_path },
            ) {
                Ok(t) => t,
                Err(e) => {
                    reply.send(Err(e));
                    return;
                }
            };
            let ns_scheme = NSString::from_str(&scheme);
            let answer = reply.clone();
            let done = block2::RcBlock::new(move |error: *mut NSError| {
                answer.send(match error.as_ref() {
                    Some(e) => Err(UrlSchemeError::Failed(e.localizedDescription().to_string())),
                    None => Ok(token.clone()),
                });
            });
            let _: () = msg_send![
                workspace,
                setDefaultApplicationAtURL: &*url,
                toOpenURLsWithScheme: &*ns_scheme,
                completionHandler: &*done
            ];
        });
    }

    /// Dispatches `setDefaultApplicationAtURL:toOpenURLsWithScheme:completionHandler:` onto the
    /// main queue after background filesystem verification succeeds.
    fn finish_restore_on_main_queue(
        scheme: String,
        prev_path: String,
        reply: Reply<UrlSchemeRestore>,
    ) {
        autoreleasepool(|_| {
            let block = block2::RcBlock::new(move || {
                // SAFETY: executes on `NSOperationQueue.mainQueue`, which AppKit requires.
                autoreleasepool(|_| unsafe {
                    let workspace: *mut AnyObject =
                        msg_send![class!(NSWorkspace), sharedWorkspace];
                    if workspace.is_null() {
                        reply.send(Err(UrlSchemeError::Unsupported(
                            "NSWorkspace unavailable".into(),
                        )));
                        return;
                    }
                    if !workspace_supports_set_default(workspace) {
                        reply.send(Err(UrlSchemeError::Unsupported(
                            "needs macOS 12 or later".into(),
                        )));
                        return;
                    }
                    let target_url =
                        NSURL::fileURLWithPath_isDirectory(&NSString::from_str(&prev_path), true);
                    let ns_scheme = NSString::from_str(&scheme);
                    let answer = reply.clone();
                    let done = block2::RcBlock::new(move |error: *mut NSError| {
                        answer.send(match error.as_ref() {
                            Some(e) => {
                                Err(UrlSchemeError::Failed(e.localizedDescription().to_string()))
                            }
                            None => Ok(UrlSchemeRestore::Restored),
                        });
                    });
                    let _: () = msg_send![
                        workspace,
                        setDefaultApplicationAtURL: &*target_url,
                        toOpenURLsWithScheme: &*ns_scheme,
                        completionHandler: &*done
                    ];
                });
            });
            let main = NSOperationQueue::mainQueue();
            // SAFETY: `block` captures only `Send` values (`String`, `Reply`) and dispatches
            // AppKit `NSWorkspace` work onto `NSOperationQueue.mainQueue`.
            unsafe { main.addOperationWithBlock(&block) };
        });
    }

    pub(in super::super) fn restore(
        scheme: String,
        previous: Option<UrlSchemeRestoreToken>,
        reply: Reply<UrlSchemeRestore>,
    ) {
        let previous_app_path = match previous {
            Some(tok) => match tok.decode_for_scheme(&scheme) {
                Ok(RestorePayload::Macos { previous_app_path }) => previous_app_path,
                Ok(_) => {
                    reply.send(Err(UrlSchemeError::Failed(
                        "restore token is for a different platform".into(),
                    )));
                    return;
                }
                Err(e) => {
                    reply.send(Err(e));
                    return;
                }
            },
            None => None,
        };

        // Step 1 (UI thread, zero filesystem I/O): snapshot current AppKit handler metadata.
        // SAFETY: runs on the UI (main) thread, which AppKit's `NSWorkspace` requires.
        let snapshot = match autoreleasepool(|_| unsafe { query_raw_status(&scheme) }) {
            Ok(s) => s,
            Err(e) => {
                reply.send(Err(e));
                return;
            }
        };

        // Step 2 (off UI thread): run `canonicalize()` and `Path::exists()` off the main thread,
        // then hop back to `NSOperationQueue.mainQueue` to invoke `NSWorkspace`.
        let answer = reply.clone();
        if let Err(e) = rune_core::task::spawn("rune url scheme", move || {
            let status = snapshot.into_status();
            if !status.handler.as_ref().is_some_and(|h| h.is_current_app) {
                answer.send(Ok(UrlSchemeRestore::NotCurrentDefault));
                return;
            }
            let Some(prev_path) = previous_app_path else {
                answer.send(Err(UrlSchemeError::Unsupported(
                    "macOS requires a previously recorded application to restore a URL scheme handler"
                        .into(),
                )));
                return;
            };
            if !Path::new(&prev_path).exists() {
                answer.send(Err(UrlSchemeError::Failed(format!(
                    "previous handler application no longer exists at {prev_path}"
                ))));
                return;
            }
            finish_restore_on_main_queue(scheme, prev_path, answer);
        }) {
            reply.send(Err(UrlSchemeError::Failed(format!("thread: {e}"))));
        }
    }
}

#[cfg(target_os = "macos")]
pub(super) use live::{claim, register, restore, status};