//! Dynamic macOS `NSServices` provider (`[NSApp setServicesProvider:]`).
//!
//! Registers one `<message>:userData:error:` (`v@:@@^@`) method per validated `App::on_service`
//! message name on a single Rune-owned `NSObject` subclass (`RuneServicesProvider`). All
//! selectors share one `extern "C"` entrypoint that inspects `_cmd`, synchronously extracts owned
//! values from the transient `NSPasteboard` and `NSString` `userData`, clears `*error = nil` when
//! non-null, catches any Rust panic before unwinding across Objective-C FFI, and forwards the
//! request into `crate::app::service::receive`.

#![allow(unsafe_code)]

use std::ffi::{CString, c_char, c_void};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{AnyClass, AnyObject, Bool, Sel};
use objc2::{ClassType, DefinedClass, MainThreadMarker, msg_send};
use objc2_app_kit::{
    NSApplication, NSPasteboard, NSPasteboardTypeFileURL, NSPasteboardTypePNG,
    NSPasteboardTypeString, NSPasteboardTypeTIFF, NSPasteboardTypeURL,
};
use objc2_foundation::{NSObject, NSString};
use rune_core::fx::FxHashSet;

use crate::app::service::{ServiceInput, ServiceRequest, is_valid_service_message};
use crate::sync::lock_unpoisoned;

/// Suffix appended by AppKit to every `NSServices` `NSMessage` selector.
const SELECTOR_SUFFIX: &str = ":userData:error:";

/// Objective-C runtime type encoding for
/// `- (void)<message>:(NSPasteboard *)pboard userData:(NSString *)userData error:(NSString **)error`.
const SERVICE_METHOD_ENCODING: &std::ffi::CStr = c"v@:@@^@";

/// Upper bound on plain text copied from a service pasteboard (16 MiB).
pub(super) const MAX_SERVICE_TEXT_BYTES: usize = 16 * 1024 * 1024;

/// Upper bound on `NSUserData` copied from a service invocation (64 KiB).
pub(super) const MAX_SERVICE_USER_DATA_BYTES: usize = 64 * 1024;

/// Upper bound on each URL string copied from a service pasteboard (16 KiB).
pub(super) const MAX_SERVICE_URL_BYTES: usize = 16_384;

/// Upper bound on pasteboard items scanned per service invocation.
const MAX_SERVICE_ITEMS: usize = 1024;

/// Upper bound on raw PNG or TIFF image bytes copied from a service pasteboard (32 MiB).
pub(super) const MAX_SERVICE_IMAGE_BYTES: usize = crate::clipboard::MAX_IMAGE_BYTES;

pub(super) type ServiceSink = Arc<dyn Fn(ServiceRequest) + Send + Sync>;

static ACTIVE: AtomicBool = AtomicBool::new(false);
static SINGLETON: OnceLock<usize> = OnceLock::new();
/// App-defined (trusted) `App::on_service` message names already added as selectors.
static REGISTERED: Mutex<Option<FxHashSet<String>>> = Mutex::new(None);

unsafe extern "C" {
    fn class_addMethod(
        class: *const AnyClass,
        selector: Sel,
        implementation: *const c_void,
        types: *const c_char,
    ) -> Bool;
}

mod provider_class {
    use objc2::rc::Retained;
    use objc2::{AnyThread, define_class, msg_send};
    use objc2_foundation::{NSObject, NSObjectProtocol};

    pub(super) struct ProviderIvars {
        pub(super) sink: Option<super::ServiceSink>,
    }

    define_class!(
        #[unsafe(super(NSObject))]
        #[name = "RuneServicesProvider"]
        #[ivars = ProviderIvars]
        pub(super) struct ServicesProvider;

        // SAFETY: `ServicesProvider` subclasses `NSObject`, which conforms to `NSObjectProtocol`.
        unsafe impl NSObjectProtocol for ServicesProvider {}
    );

    impl ServicesProvider {
        pub(super) fn new(sink: Option<super::ServiceSink>) -> Retained<Self> {
            let this = Self::alloc().set_ivars(ProviderIvars { sink });
            // SAFETY: `NSObject`'s `-init` initializes a freshly allocated instance whose ivars
            // were just populated with `set_ivars`.
            unsafe { msg_send![super(this), init] }
        }
    }
}

use provider_class::ServicesProvider;

/// Returns the immortal production singleton pointer (`RuneServicesProvider` with `sink: None`).
fn singleton_ptr() -> *mut AnyObject {
    let raw = *SINGLETON.get_or_init(|| {
        let instance = ServicesProvider::new(None);
        Retained::into_raw(instance) as usize
    });
    raw as *mut AnyObject
}

/// Builds the full Objective-C selector `<message>:userData:error:` for a validated `message`.
pub(super) fn selector_for_message(message: &str) -> Option<Sel> {
    if !is_valid_service_message(message) {
        return None;
    }
    let mut full = String::with_capacity(message.len() + SELECTOR_SUFFIX.len());
    full.push_str(message);
    full.push_str(SELECTOR_SUFFIX);
    let c_name = CString::new(full).ok()?;
    Some(Sel::register(&c_name))
}

/// Idempotently registers `-<message>:userData:error:` on `RuneServicesProvider`.
///
/// Rejects invalid selector names and refuses to override any selector already implemented by
/// `NSObject`. Safe to call concurrently or repeatedly across tests in the same process.
pub(super) fn register_selector(message: &str) -> bool {
    let Some(selector) = selector_for_message(message) else {
        return false;
    };
    let mut guard = lock_unpoisoned(&REGISTERED);
    let set = guard.get_or_insert_with(FxHashSet::default);
    if set.contains(message) {
        return true;
    }
    // SAFETY: `NSObject::class()` is a valid Objective-C class and `selector` was just registered.
    let on_super: Bool = unsafe { msg_send![NSObject::class(), instancesRespondToSelector: selector] };
    if on_super.as_bool() {
        eprintln!("rune: refusing to override NSObject selector for service message {message:?}");
        return false;
    }
    let class = ServicesProvider::class();
    let imp: extern "C" fn(
        *mut AnyObject,
        Sel,
        *mut AnyObject,
        *mut AnyObject,
        *mut *mut AnyObject,
    ) = handle_service_invocation;
    // SAFETY: `class` is Rune's own `RuneServicesProvider` class, `selector` is valid, `imp`
    // matches AppKit's `- (void)<msg>:(NSPasteboard *) userData:(NSString *) error:(NSString **)`
    // ABI, and `SERVICE_METHOD_ENCODING` (`v@:@@^@`) matches that signature exactly.
    let added = unsafe {
        class_addMethod(
            class,
            selector,
            imp as *const c_void,
            SERVICE_METHOD_ENCODING.as_ptr(),
        )
    };
    if added.as_bool() {
        set.insert(message.to_owned());
        true
    } else {
        eprintln!("rune: could not register NSServices selector for message {message:?}");
        false
    }
}

fn ns_string_bounded(s: &NSString, max_bytes: usize) -> Option<String> {
    // Every UTF-16 code unit encodes to at least 1 UTF-8 byte, so reject oversized strings before
    // allocating a Rust `String`.
    // SAFETY: `s` is a live `NSString`; `-[NSString length]` returns its UTF-16 code unit count.
    let utf16_len: usize = unsafe { msg_send![s, length] };
    if utf16_len > max_bytes {
        return None;
    }
    let owned = s.to_string();
    (owned.len() <= max_bytes).then_some(owned)
}

fn extract_user_data(ptr: *mut AnyObject) -> Option<String> {
    // SAFETY: AppKit passes an `NSString *` or nil for `userData:`; verify non-null and dynamic
    // class before casting to `NSString`.
    unsafe {
        let obj = ptr.as_ref()?;
        let is_string: Bool = msg_send![obj, isKindOfClass: NSString::class()];
        if !is_string.as_bool() {
            return None;
        }
        let ns_str = &*(obj as *const AnyObject).cast::<NSString>();
        ns_string_bounded(ns_str, MAX_SERVICE_USER_DATA_BYTES).filter(|s| !s.is_empty())
    }
}

fn extract_from_raw_pasteboard(ptr: *mut AnyObject, user_data: Option<String>) -> ServiceInput {
    // SAFETY: AppKit passes an `NSPasteboard *` or nil for the service pasteboard; verify
    // non-null and dynamic class before casting to `NSPasteboard`.
    let pb = unsafe {
        ptr.as_ref().and_then(|obj| {
            let is_pb: Bool = msg_send![obj, isKindOfClass: NSPasteboard::class()];
            is_pb
                .as_bool()
                .then(|| &*(obj as *const AnyObject).cast::<NSPasteboard>())
        })
    };
    match pb {
        Some(pb) => extract_pasteboard_input(pb, user_data),
        None => ServiceInput {
            user_data,
            ..ServiceInput::default()
        },
    }
}

/// Synchronously copies supported representations out of `pb` into an owned [`ServiceInput`].
pub(super) fn extract_pasteboard_input(pb: &NSPasteboard, user_data: Option<String>) -> ServiceInput {
    autoreleasepool(|_| {
        // SAFETY: `pb` is a live `NSPasteboard`, the `NSPasteboardType*` constants are immutable
        // AppKit statics, and `autoreleasepool` bounds autoreleased Foundation/AppKit temporaries.
        unsafe {
            let text = pb
                .stringForType(NSPasteboardTypeString)
                .and_then(|s| ns_string_bounded(&s, MAX_SERVICE_TEXT_BYTES));

            let mut urls = Vec::new();
            let mut files: Vec<PathBuf> = Vec::new();
            if let Some(items) = pb.pasteboardItems() {
                for item in items.iter().take(MAX_SERVICE_ITEMS) {
                    let mut had_file = false;
                    if let Some(raw_file) = item.stringForType(NSPasteboardTypeFileURL)
                        && let Some(path) = crate::platform::macos::drop::file_path(&raw_file)
                        && !path.as_os_str().is_empty()
                    {
                        files.push(path);
                        had_file = true;
                    }
                    if let Some(raw_url) = item.stringForType(NSPasteboardTypeURL)
                        && let Some(url) = ns_string_bounded(&raw_url, MAX_SERVICE_URL_BYTES)
                        && !url.is_empty()
                        && !(had_file && url.starts_with("file:"))
                    {
                        urls.push(url);
                    }
                }
            }
            if files.is_empty()
                && let Some(raw_file) = pb.stringForType(NSPasteboardTypeFileURL)
                && let Some(path) = crate::platform::macos::drop::file_path(&raw_file)
                && !path.as_os_str().is_empty()
            {
                files.push(path);
            }
            if urls.is_empty()
                && let Some(raw_url) = pb.stringForType(NSPasteboardTypeURL)
                && let Some(url) = ns_string_bounded(&raw_url, MAX_SERVICE_URL_BYTES)
                && !url.is_empty()
                && !(!files.is_empty() && url.starts_with("file:"))
            {
                urls.push(url);
            }

            let image = pb
                .dataForType(NSPasteboardTypePNG)
                .filter(|d| !d.is_empty() && d.len() <= MAX_SERVICE_IMAGE_BYTES)
                .map(|d| d.to_vec())
                .or_else(|| {
                    pb.dataForType(NSPasteboardTypeTIFF)
                        .filter(|d| !d.is_empty() && d.len() <= MAX_SERVICE_IMAGE_BYTES)
                        .map(|d| d.to_vec())
                });

            ServiceInput {
                text,
                urls,
                files,
                image,
                user_data,
            }
        }
    })
}

fn provider_sink(this: *mut AnyObject) -> Option<ServiceSink> {
    // SAFETY: `this` is the Objective-C receiver for a method added to `RuneServicesProvider`;
    // verify non-null and dynamic class before reading its Rust ivars.
    unsafe {
        let obj = this.as_ref()?;
        let is_provider: Bool = msg_send![obj, isKindOfClass: ServicesProvider::class()];
        if !is_provider.as_bool() {
            return None;
        }
        let provider = &*(obj as *const AnyObject).cast::<ServicesProvider>();
        provider.ivars().sink.clone()
    }
}

extern "C" fn handle_service_invocation(
    this: *mut AnyObject,
    cmd: Sel,
    pasteboard: *mut AnyObject,
    user_data: *mut AnyObject,
    error: *mut *mut AnyObject,
) {
    if !error.is_null() {
        // SAFETY: AppKit supplies a writable `NSString **` out-pointer (or null); setting it to
        // nil signals success with no error message.
        unsafe { *error = std::ptr::null_mut(); }
    }
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        autoreleasepool(|_| {
            let Ok(sel_name) = cmd.name().to_str() else { return };
            let Some(message) = sel_name.strip_suffix(SELECTOR_SUFFIX) else { return };
            if !is_valid_service_message(message) {
                return;
            }
            let sink = provider_sink(this);
            if sink.is_none() && !ACTIVE.load(Ordering::Acquire) {
                return;
            }
            let user_data = extract_user_data(user_data);
            let input = extract_from_raw_pasteboard(pasteboard, user_data);
            let req = ServiceRequest {
                message: message.to_owned(),
                input,
            };
            if let Some(sink) = sink {
                sink(req);
            } else {
                let _ = crate::app::service::receive(req);
            }
        });
    }));
    if caught.is_err() {
        eprintln!("rune: macOS NSServices handler panicked");
    }
}

/// Returns `true` if `NSApplication` already has a non-Rune `servicesProvider`.
pub(crate) fn handled_elsewhere() -> bool {
    let Some(mtm) = MainThreadMarker::new() else { return false };
    let app = NSApplication::sharedApplication(mtm);
    // SAFETY: main-thread query of `-[NSApplication servicesProvider]`.
    let current: *mut AnyObject = unsafe { msg_send![&app, servicesProvider] };
    if current.is_null() {
        return false;
    }
    let ours = SINGLETON.get().copied().unwrap_or(0) as *mut AnyObject;
    !std::ptr::eq(current, ours)
}

/// Registers every valid `<message>:userData:error:` selector on `RuneServicesProvider` and
/// installs Rune's singleton provider on `NSApplication` (main thread only).
pub(crate) fn install(messages: &[String]) -> bool {
    let Some(mtm) = MainThreadMarker::new() else { return false };
    let mut any_registered = false;
    for msg in messages {
        if register_selector(msg) {
            any_registered = true;
        }
    }
    if !any_registered {
        return false;
    }
    let provider = singleton_ptr();
    let app = NSApplication::sharedApplication(mtm);
    ACTIVE.store(true, Ordering::Release);
    // SAFETY: `app` is the main-thread `NSApplication` singleton and `provider` is Rune's
    // immortal `RuneServicesProvider` instance answering every registered selector.
    unsafe {
        let _: () = msg_send![&app, setServicesProvider: provider];
    }
    true
}

/// Clears `NSApplication.servicesProvider` when it is still Rune's singleton and stops routing.
pub(crate) fn remove() {
    ACTIVE.store(false, Ordering::Release);
    let Some(mtm) = MainThreadMarker::new() else { return };
    let Some(&ours) = SINGLETON.get() else { return };
    if ours == 0 {
        return;
    }
    let app = NSApplication::sharedApplication(mtm);
    // SAFETY: main-thread query and clear of `-[NSApplication servicesProvider]`; only clears
    // when the installed provider is still Rune's singleton so a user-installed provider survives.
    unsafe {
        let current: *mut AnyObject = msg_send![&app, servicesProvider];
        if std::ptr::eq(current, ours as *mut AnyObject) {
            let _: () = msg_send![&app, setServicesProvider: std::ptr::null_mut::<AnyObject>()];
        }
    }
}

#[cfg(test)]
#[path = "services_tests.rs"]
mod tests;
