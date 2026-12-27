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
#[doc(hidden)] pub fn macos_handler_matches_current(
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
#[doc(hidden)] pub fn bundle_name_from_path(path: &Path) -> Option<String> {
    let stem = path.file_stem()?.to_str()?;
    (!stem.trim().is_empty()).then(|| stem.to_owned())
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
#[doc(hidden)] pub mod live {
    use std::path::{Path, PathBuf};

    use rune_objc::foundation::{NSError, NSOperationQueue, NSURL};
    use rune_objc::{
        AnyObject, BOOL, NSString, RcBlock, Retained, autoreleasepool, class, from_objc_bool,
        msg_send, sel,
    };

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
                return UrlSchemeStatus::from_parts(None, self.can_claim);
            }
            let is_current_app = self.main_is_app_bundle
                && macos_handler_matches_current(
                    self.handler_path.as_deref(),
                    self.handler_id.as_deref(),
                    self.main_path.as_deref(),
                    self.main_id.as_deref(),
                );
            UrlSchemeStatus::from_parts(Some(UrlSchemeHandler::from_parts(self.handler_name, self.handler_path, self.handler_id, is_current_app)), self.can_claim)
        }
    }

    /// SAFETY: caller must be on the main thread inside an `autoreleasepool`.
    unsafe fn main_bundle_info() -> MainBundleInfo {
        // SAFETY: `NSBundle.mainBundle` returns a valid pointer or null on the main thread.
        let bundle: *mut AnyObject = unsafe { msg_send![class!(NSBundle), mainBundle] };
        if bundle.is_null() {
            return MainBundleInfo { path: None, id: None, url: None, is_app_bundle: false };
        }
        // SAFETY: `bundle` was verified non-null above; each getter returns `+0` or nil.
        let (path, id, url) = unsafe {
            let path_raw: *const AnyObject = msg_send![bundle, bundlePath];
            let id_raw: *const AnyObject = msg_send![bundle, bundleIdentifier];
            let url_raw: *mut NSURL = msg_send![bundle, bundleURL];
            (
                NSString::retain_ptr(path_raw),
                NSString::retain_ptr(id_raw),
                Retained::retain_raw(url_raw),
            )
        };
        let path_str = path.map(|p| p.to_string_utf8());
        let id_str = id.map(|s| s.to_string_utf8()).filter(|s| !s.is_empty());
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
        let responds: BOOL = unsafe {
            msg_send![
                workspace,
                respondsToSelector: sel!(setDefaultApplicationAtURL:toOpenURLsWithScheme:completionHandler:)
            ]
        };
        from_objc_bool(responds)
    }

    /// SAFETY: `bundle` must be a valid non-null `NSBundle` instance inside an `autoreleasepool`.
    unsafe fn read_bundle_display_name(bundle: &AnyObject) -> Option<String> {
        for key in ["CFBundleDisplayName", "CFBundleName"] {
            let ns_key = NSString::from_str(key);
            // SAFETY: `objectForInfoDictionaryKey:` returns an optional `+0` plist object.
            let obj: Option<Retained<AnyObject>> = unsafe {
                let raw: *mut AnyObject =
                    msg_send![bundle, objectForInfoDictionaryKey: ns_key.as_objc_ptr()];
                Retained::retain_raw(raw)
            };
            let Some(obj) = obj else { continue };
            // SAFETY: `isKindOfClass:` checks dynamic class membership safely before reading.
            let is_str: BOOL = unsafe {
                msg_send![obj.as_ptr(), isKindOfClass: std::ptr::from_ref(class!(NSString))]
            };
            if from_objc_bool(is_str) {
                // SAFETY: `isKindOfClass: NSString` returned true above.
                let text = unsafe { NSString::read_ptr(obj.as_ptr().cast_const()) };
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
        let Some(probe_url) = NSURL::with_string(&probe_str) else {
            return Err(UrlSchemeError::Invalid);
        };
        // SAFETY: `URLForApplicationToOpenURL:` takes a valid `NSURL` and returns an optional `+0` `NSURL`.
        let app_url: Option<Retained<NSURL>> = unsafe {
            let raw: *mut NSURL =
                msg_send![workspace, URLForApplicationToOpenURL: probe_url.as_ptr()];
            Retained::retain_raw(raw)
        };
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
            .file_path_url()
            .and_then(|u| u.path())
            .or_else(|| app_url.path())
            .map(|p| PathBuf::from(p.to_string_utf8()));

        // SAFETY: `bundleWithURL:` returns an optional `+0` `NSBundle` for a file URL.
        let app_bundle: Option<Retained<AnyObject>> = unsafe {
            let raw: *mut AnyObject = msg_send![class!(NSBundle), bundleWithURL: app_url.as_ptr()];
            Retained::retain_raw(raw)
        };
        let (name, id) = match app_bundle {
            Some(bundle) => {
                // SAFETY: `bundle` is a live `NSBundle`; `bundleIdentifier` returns `+0` or nil.
                let id = unsafe {
                    let raw: *const AnyObject = msg_send![bundle.as_ptr(), bundleIdentifier];
                    NSString::retain_ptr(raw)
                };
                // SAFETY: `bundle` is a live `NSBundle`.
                let name = unsafe { read_bundle_display_name(&bundle) }
                    .or_else(|| path.as_deref().and_then(bundle_name_from_path));
                (name, id.map(|s| s.to_string_utf8()).filter(|s| !s.is_empty()))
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

    #[doc(hidden)] pub fn status(scheme: String, reply: Reply<UrlSchemeStatus>) {
        // SAFETY: runs on the UI (main) thread, which AppKit's `NSWorkspace` requires.
        let raw = autoreleasepool(|| unsafe { query_raw_status(&scheme) });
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

    #[doc(hidden)] pub fn register(scheme: String, reply: Reply<()>) {
        autoreleasepool(|| {
            let unsupported = |why: &str| reply.send(Err(UrlSchemeError::Unsupported(why.into())));
            // SAFETY: runs on the UI (main) thread inside an `autoreleasepool`.
            let main = unsafe { main_bundle_info() };
            let Some(url) = main.url.filter(|_| main.is_app_bundle) else {
                return unsupported(
                    "the app isn't running from an .app bundle with a bundle identifier",
                );
            };
            // SAFETY: `NSWorkspace.sharedWorkspace` returns the process singleton or null.
            let workspace: *mut AnyObject = unsafe { msg_send![class!(NSWorkspace), sharedWorkspace] };
            if workspace.is_null() {
                return unsupported("NSWorkspace unavailable");
            }
            // SAFETY: `workspace` is non-null on the main thread.
            if !unsafe { workspace_supports_set_default(workspace) } {
                return unsupported("needs macOS 12 or later");
            }
            let ns_scheme = NSString::from_str(&scheme);
            let answer = reply.clone();
            let done = RcBlock::new(move |error: *mut NSError| {
                // SAFETY: AppKit passes null on success or a live `NSError *` on failure.
                let res = match unsafe { error.as_ref() } {
                    Some(e) => Err(UrlSchemeError::Failed(e.localized_description().to_string_utf8())),
                    None => Ok(()),
                };
                answer.send(res);
            });
            // SAFETY: `workspace` responded to `setDefaultApplicationAtURL:toOpenURLsWithScheme:completionHandler:`
            // above and copies `done` before invoking it asynchronously.
            unsafe {
                let _: () = msg_send![
                    workspace,
                    setDefaultApplicationAtURL: url.as_ptr(),
                    toOpenURLsWithScheme: ns_scheme.as_objc_ptr(),
                    completionHandler: done.as_ptr()
                ];
            }
        });
    }

    #[doc(hidden)] pub fn claim(scheme: String, reply: Reply<UrlSchemeRestoreToken>) {
        autoreleasepool(|| {
            let unsupported = |why: &str| reply.send(Err(UrlSchemeError::Unsupported(why.into())));
            // SAFETY: runs on the UI (main) thread inside an `autoreleasepool`.
            let main = unsafe { main_bundle_info() };
            let Some(url) = main.url.filter(|_| main.is_app_bundle) else {
                return unsupported(
                    "the app isn't running from an .app bundle with a bundle identifier",
                );
            };
            // SAFETY: `NSWorkspace.sharedWorkspace` returns the process singleton or null.
            let workspace: *mut AnyObject = unsafe { msg_send![class!(NSWorkspace), sharedWorkspace] };
            if workspace.is_null() {
                return unsupported("NSWorkspace unavailable");
            }
            // SAFETY: `workspace` is non-null on the main thread.
            if !unsafe { workspace_supports_set_default(workspace) } {
                return unsupported("needs macOS 12 or later");
            }
            // SAFETY: runs on the UI (main) thread inside an `autoreleasepool`.
            let previous_app_path = unsafe { query_raw_status(&scheme) }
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
            let done = RcBlock::new(move |error: *mut NSError| {
                // SAFETY: AppKit passes null on success or a live `NSError *` on failure.
                let res = match unsafe { error.as_ref() } {
                    Some(e) => Err(UrlSchemeError::Failed(e.localized_description().to_string_utf8())),
                    None => Ok(token.clone()),
                };
                answer.send(res);
            });
            // SAFETY: `workspace` responded to the selector above and copies `done`.
            unsafe {
                let _: () = msg_send![
                    workspace,
                    setDefaultApplicationAtURL: url.as_ptr(),
                    toOpenURLsWithScheme: ns_scheme.as_objc_ptr(),
                    completionHandler: done.as_ptr()
                ];
            }
        });
    }

    /// Dispatches `setDefaultApplicationAtURL:toOpenURLsWithScheme:completionHandler:` onto the
    /// main queue after background filesystem verification succeeds.
    fn finish_restore_on_main_queue(
        scheme: String,
        prev_path: String,
        reply: Reply<UrlSchemeRestore>,
    ) {
        autoreleasepool(|| {
            let block = RcBlock::new(move || {
                autoreleasepool(|| {
                    // SAFETY: executes on `NSOperationQueue.mainQueue`, which AppKit requires.
                    let workspace: *mut AnyObject =
                        unsafe { msg_send![class!(NSWorkspace), sharedWorkspace] };
                    if workspace.is_null() {
                        reply.send(Err(UrlSchemeError::Unsupported(
                            "NSWorkspace unavailable".into(),
                        )));
                        return;
                    }
                    // SAFETY: `workspace` is non-null on the main thread.
                    if !unsafe { workspace_supports_set_default(workspace) } {
                        reply.send(Err(UrlSchemeError::Unsupported(
                            "needs macOS 12 or later".into(),
                        )));
                        return;
                    }
                    let Some(target_url) = NSURL::file_url_with_path_is_directory(
                        &NSString::from_str(&prev_path),
                        true,
                    ) else {
                        reply.send(Err(UrlSchemeError::Failed(
                            "previous handler path is not a valid file URL".into(),
                        )));
                        return;
                    };
                    let ns_scheme = NSString::from_str(&scheme);
                    let answer = reply.clone();
                    let done = RcBlock::new(move |error: *mut NSError| {
                        // SAFETY: AppKit passes null on success or a live `NSError *` on failure.
                        let res = match unsafe { error.as_ref() } {
                            Some(e) => Err(UrlSchemeError::Failed(
                                e.localized_description().to_string_utf8(),
                            )),
                            None => Ok(UrlSchemeRestore::Restored),
                        };
                        answer.send(res);
                    });
                    // SAFETY: `workspace` responded to the selector above and copies `done`.
                    unsafe {
                        let _: () = msg_send![
                            workspace,
                            setDefaultApplicationAtURL: target_url.as_ptr(),
                            toOpenURLsWithScheme: ns_scheme.as_objc_ptr(),
                            completionHandler: done.as_ptr()
                        ];
                    }
                });
            });
            let main = NSOperationQueue::main_queue();
            // SAFETY: `block` captures only `Send` values (`String`, `Reply`) and dispatches
            // AppKit `NSWorkspace` work onto `NSOperationQueue.mainQueue`.
            unsafe { main.add_operation_with_block(&block) };
        });
    }

    #[doc(hidden)] pub fn restore(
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
        let snapshot = match autoreleasepool(|| unsafe { query_raw_status(&scheme) }) {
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
#[doc(hidden)] pub use live::{claim, register, restore, status};
