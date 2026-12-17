//! Dynamic macOS `NSServices` provider (`[NSApp setServicesProvider:]`).
//!
//! Registers one `<message>:userData:error:` (`v@:@@^@`) method per validated `App::on_service`
//! message name on a single Rune-owned `NSObject` subclass (`RuneServicesProvider`). All
//! selectors share one `extern "C"` entrypoint that inspects `_cmd`, synchronously extracts owned
//! values from the transient `NSPasteboard` and `NSString` `userData`, clears `*error = nil` when
//! non-null, catches any Rust panic before unwinding across Objective-C FFI, and forwards the
//! request into `crate::app::service::receive`.

#![allow(unsafe_code)]

use std::ffi::CString;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use rune_objc::app_kit::{
    NSApplication, NSPasteboard, NSPasteboardItem, NSPasteboardTypeFileURL, NSPasteboardTypePNG,
    NSPasteboardTypeString, NSPasteboardTypeTIFF, NSPasteboardTypeURL,
};
use rune_objc::foundation::NSThread;
use rune_objc::runtime::class_addMethod;
use rune_objc::{
    AnyObject, BOOL, Imp, NSString, Sel, autoreleasepool, class, from_objc_bool, msg_send,
    register_sel,
};
use rune_core::fx::FxHashSet;

use crate::app::service::{ServiceInput, ServiceRequest, is_valid_service_message};
use crate::sync::lock_unpoisoned;

/// Suffix appended by AppKit to every `NSServices` `NSMessage` selector.
const SELECTOR_SUFFIX: &str = ":userData:error:";

/// Objective-C runtime type encoding for
/// `- (void)<message>:(NSPasteboard *)pboard userData:(NSString *)userData error:(NSString **)error`.
const SERVICE_METHOD_ENCODING: &std::ffi::CStr = c"v@:@@^@";

/// Upper bound on plain text copied from a service pasteboard (16 MiB).
#[doc(hidden)] pub const MAX_SERVICE_TEXT_BYTES: usize = 16 * 1024 * 1024;

/// Upper bound on `NSUserData` copied from a service invocation (64 KiB).
#[doc(hidden)] pub const MAX_SERVICE_USER_DATA_BYTES: usize = 64 * 1024;

/// Upper bound on each URL string copied from a service pasteboard (16 KiB).
#[doc(hidden)] pub const MAX_SERVICE_URL_BYTES: usize = 16_384;

/// Upper bound on pasteboard items scanned per service invocation.
const MAX_SERVICE_ITEMS: usize = 1024;

/// Upper bound on raw PNG or TIFF image bytes copied from a service pasteboard (32 MiB).
#[doc(hidden)] pub const MAX_SERVICE_IMAGE_BYTES: usize = rune_transfer::clipboard::MAX_IMAGE_BYTES;

#[doc(hidden)] pub type ServiceSink = Arc<dyn Fn(ServiceRequest) + Send + Sync>;

static ACTIVE: AtomicBool = AtomicBool::new(false);
static SINGLETON: OnceLock<usize> = OnceLock::new();
/// App-defined (trusted) `App::on_service` message names already added as selectors.
static REGISTERED: Mutex<Option<FxHashSet<String>>> = Mutex::new(None);

#[doc(hidden)] pub mod provider_class {
    use std::ffi::{CStr, c_void};
    use std::ptr;
    use std::sync::OnceLock;

    use rune_objc::{
        AnyObject, Class, Imp, Retained, Sel, class, ivar_ptr_mut, msg_send, msg_send_super,
        register_once, sel,
    };

    const SINK_IVAR: &CStr = c"_runeSink";

    struct ProviderIvars {
        sink: Option<super::ServiceSink>,
    }

    unsafe extern "C-unwind" fn dealloc(this: *mut AnyObject, _cmd: Sel) {
        // SAFETY: `this` is a `RuneServicesProvider` being deallocated; `SINK_IVAR` holds a
        // `Box<ProviderIvars>` pointer (or null if never initialized / already cleared).
        if let Some(slot) = unsafe { ivar_ptr_mut::<*mut c_void>(this, SINK_IVAR) } {
            // SAFETY: Exclusive access during `-dealloc`; replace with null before dropping.
            let raw = unsafe { ptr::replace(slot, ptr::null_mut()) };
            if !raw.is_null() {
                // SAFETY: `raw` was allocated by `Box::into_raw` in `ServicesProvider::new`.
                unsafe { drop(Box::from_raw(raw.cast::<ProviderIvars>())) };
            }
        }
        // SAFETY: `RuneServicesProvider` directly subclasses `NSObject`.
        unsafe {
            let _: () = msg_send_super![this, class!(NSObject), dealloc];
        }
    }

    #[doc(hidden)] pub struct ServicesProvider;

    impl ServicesProvider {
        #[doc(hidden)] pub fn class() -> &'static Class {
            static CLASS: OnceLock<&'static Class> = OnceLock::new();
            register_once(&CLASS, class!(NSObject), c"RuneServicesProvider", |builder| {
                // SAFETY: `*mut c_void` matches Objective-C type encoding `^v`.
                unsafe {
                    builder.add_ivar::<*mut c_void>(SINK_IVAR, c"^v");
                }
                // SAFETY: `dealloc` matches `-(void)dealloc` (`v@:`).
                let imp: Imp = unsafe {
                    std::mem::transmute::<unsafe extern "C-unwind" fn(*mut AnyObject, Sel), Imp>(
                        dealloc,
                    )
                };
                // SAFETY: `imp` matches `v@:`.
                unsafe {
                    builder.add_method(sel!(dealloc), imp, c"v@:");
                }
            })
        }

        #[doc(hidden)] pub fn new(sink: Option<super::ServiceSink>) -> Retained<AnyObject> {
            let cls = Self::class();
            // SAFETY: `alloc` + `init` on an `NSObject` subclass returns a `+1` instance.
            let raw: *mut AnyObject = unsafe {
                let alloc: *mut AnyObject = msg_send![cls, alloc];
                msg_send![alloc, init]
            };
            // SAFETY: `raw` is `+1` retained per the `init` method family.
            let obj = unsafe { Retained::from_retained(raw) }
                .expect("RuneServicesProvider init returned null");
            let boxed = Box::into_raw(Box::new(ProviderIvars { sink })).cast::<c_void>();
            // SAFETY: `SINK_IVAR` was registered as `*mut c_void` on `RuneServicesProvider`.
            if let Some(slot) = unsafe { ivar_ptr_mut::<*mut c_void>(obj.as_ptr(), SINK_IVAR) } {
                // SAFETY: `obj` is uniquely owned prior to returning.
                unsafe { *slot = boxed };
            } else {
                // SAFETY: ivar missing; avoid leaking the allocation.
                unsafe { drop(Box::from_raw(boxed.cast::<ProviderIvars>())) };
            }
            obj
        }

        #[doc(hidden)] pub fn sink(this: *mut AnyObject) -> Option<super::ServiceSink> {
            // SAFETY: Caller verified `this` is a non-null `RuneServicesProvider` instance.
            let slot = unsafe { ivar_ptr_mut::<*mut c_void>(this, SINK_IVAR) }?;
            // SAFETY: `SINK_IVAR` is immutable after `new` until `dealloc`.
            let raw = unsafe { *slot };
            if raw.is_null() {
                return None;
            }
            // SAFETY: `raw` points to a live `ProviderIvars` owned by `this`.
            unsafe { (&*raw.cast::<ProviderIvars>()).sink.clone() }
        }
    }
}

use provider_class::ServicesProvider;

/// Returns the immortal production singleton pointer (`RuneServicesProvider` with `sink: None`).
fn singleton_ptr() -> *mut AnyObject {
    let raw = *SINGLETON.get_or_init(|| {
        let instance = ServicesProvider::new(None);
        instance.into_raw() as usize
    });
    raw as *mut AnyObject
}

/// Builds the full Objective-C selector `<message>:userData:error:` for a validated `message`.
#[doc(hidden)] pub fn selector_for_message(message: &str) -> Option<Sel> {
    if !is_valid_service_message(message) {
        return None;
    }
    let mut full = String::with_capacity(message.len() + SELECTOR_SUFFIX.len());
    full.push_str(message);
    full.push_str(SELECTOR_SUFFIX);
    let c_name = CString::new(full).ok()?;
    Some(register_sel(&c_name))
}

/// Idempotently registers `-<message>:userData:error:` on `RuneServicesProvider`.
///
/// Rejects invalid selector names and refuses to override any selector already implemented by
/// `NSObject`. Safe to call concurrently or repeatedly across tests in the same process.
#[doc(hidden)] pub fn register_selector(message: &str) -> bool {
    let Some(selector) = selector_for_message(message) else {
        return false;
    };
    let mut guard = lock_unpoisoned(&REGISTERED);
    let set = guard.get_or_insert_with(FxHashSet::default);
    if set.contains(message) {
        return true;
    }
    // SAFETY: `NSObject` is a valid Objective-C class and `selector` was just registered.
    let on_super: BOOL = unsafe { msg_send![class!(NSObject), instancesRespondToSelector: selector] };
    if from_objc_bool(on_super) {
        eprintln!("rune: refusing to override NSObject selector for service message {message:?}");
        return false;
    }
    let class = ServicesProvider::class();
    // SAFETY: `handle_service_invocation` has `C-unwind` ABI matching `v@:@@^@`.
    let imp: Imp = unsafe {
        std::mem::transmute::<
            unsafe extern "C-unwind" fn(
                *mut AnyObject,
                Sel,
                *mut AnyObject,
                *mut AnyObject,
                *mut *mut AnyObject,
            ),
            Imp,
        >(handle_service_invocation)
    };
    // SAFETY: `class` is Rune's own `RuneServicesProvider` class, `selector` is valid, `imp`
    // matches AppKit's `- (void)<msg>:(NSPasteboard *) userData:(NSString *) error:(NSString **)`
    // ABI, and `SERVICE_METHOD_ENCODING` (`v@:@@^@`) matches that signature exactly.
    let added: BOOL = unsafe {
        class_addMethod(
            std::ptr::from_ref(class).cast_mut(),
            selector,
            imp,
            SERVICE_METHOD_ENCODING.as_ptr(),
        )
    };
    if from_objc_bool(added) {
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
    if s.length() > max_bytes {
        return None;
    }
    let owned = s.to_string_utf8();
    (owned.len() <= max_bytes).then_some(owned)
}

fn extract_user_data(ptr: *mut AnyObject) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    // SAFETY: AppKit passes an `NSString *` or nil for `userData:`; verify dynamic class first.
    let is_string: BOOL = unsafe { msg_send![ptr, isKindOfClass: class!(NSString)] };
    if !from_objc_bool(is_string) {
        return None;
    }
    // SAFETY: `ptr` was confirmed to be a non-null `NSString *` above.
    let ns_str = unsafe { NSString::retain_ptr(ptr) }?;
    ns_string_bounded(&ns_str, MAX_SERVICE_USER_DATA_BYTES).filter(|s| !s.is_empty())
}

fn extract_from_raw_pasteboard(ptr: *mut AnyObject, user_data: Option<String>) -> ServiceInput {
    let pb = if ptr.is_null() {
        None
    } else {
        // SAFETY: AppKit passes an `NSPasteboard *` or nil; verify dynamic class before casting.
        let is_pb: BOOL = unsafe { msg_send![ptr, isKindOfClass: class!(NSPasteboard)] };
        if from_objc_bool(is_pb) {
            // SAFETY: `ptr` is a non-null `NSPasteboard *` and `NSPasteboard` is an opaque ZST.
            Some(unsafe { &*ptr.cast::<NSPasteboard>() })
        } else {
            None
        }
    };
    match pb {
        Some(pb) => extract_pasteboard_input(pb, user_data),
        None => ServiceInput {
            user_data,
            ..ServiceInput::default()
        },
    }
}

#[doc(hidden)] pub fn pb_type(raw: *const AnyObject) -> Option<NSString> {
    // SAFETY: Caller passes an immutable AppKit `NSPasteboardType*` static `NSString *`.
    unsafe { NSString::retain_ptr(raw) }
}

/// Synchronously copies supported representations out of `pb` into an owned [`ServiceInput`].
#[doc(hidden)] pub fn extract_pasteboard_input(pb: &NSPasteboard, user_data: Option<String>) -> ServiceInput {
    autoreleasepool(|| {
        // SAFETY: `NSPasteboardType*` constants are immutable AppKit `NSString *` statics.
        let (t_string, t_file, t_url, t_png, t_tiff) = unsafe {
            (
                pb_type(NSPasteboardTypeString),
                pb_type(NSPasteboardTypeFileURL),
                pb_type(NSPasteboardTypeURL),
                pb_type(NSPasteboardTypePNG),
                pb_type(NSPasteboardTypeTIFF),
            )
        };
        let text = t_string
            .as_ref()
            .and_then(|t| pb.string_for_type(t))
            .and_then(|s| ns_string_bounded(&s, MAX_SERVICE_TEXT_BYTES));

        let mut urls = Vec::new();
        let mut files: Vec<PathBuf> = Vec::new();
        if let Some(items) = pb.pasteboard_items() {
            let count = items.count().min(MAX_SERVICE_ITEMS);
            for i in 0..count {
                let Some(obj) = items.object_at_index(i) else { continue };
                // SAFETY: `NSPasteboard.pasteboardItems` contains `NSPasteboardItem` instances.
                let item = unsafe { obj.cast::<NSPasteboardItem>() };
                let mut had_file = false;
                if let Some(tf) = &t_file
                    && let Some(raw_file) = item.string_for_type(tf)
                    && let Some(path) = crate::platform::macos::drop::file_path(&raw_file)
                    && !path.as_os_str().is_empty()
                {
                    files.push(path);
                    had_file = true;
                }
                if let Some(tu) = &t_url
                    && let Some(raw_url) = item.string_for_type(tu)
                    && let Some(url) = ns_string_bounded(&raw_url, MAX_SERVICE_URL_BYTES)
                    && !url.is_empty()
                    && !(had_file && url.starts_with("file:"))
                {
                    urls.push(url);
                }
            }
        }
        if files.is_empty()
            && let Some(tf) = &t_file
            && let Some(raw_file) = pb.string_for_type(tf)
            && let Some(path) = crate::platform::macos::drop::file_path(&raw_file)
            && !path.as_os_str().is_empty()
        {
            files.push(path);
        }
        if urls.is_empty()
            && let Some(tu) = &t_url
            && let Some(raw_url) = pb.string_for_type(tu)
            && let Some(url) = ns_string_bounded(&raw_url, MAX_SERVICE_URL_BYTES)
            && !url.is_empty()
            && !(!files.is_empty() && url.starts_with("file:"))
        {
            urls.push(url);
        }

        let image = t_png
            .as_ref()
            .and_then(|t| pb.data_for_type(t))
            .filter(|d| !d.is_empty() && d.len() <= MAX_SERVICE_IMAGE_BYTES)
            .map(|d| d.to_vec())
            .or_else(|| {
                t_tiff
                    .as_ref()
                    .and_then(|t| pb.data_for_type(t))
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
    })
}

fn provider_sink(this: *mut AnyObject) -> Option<ServiceSink> {
    if this.is_null() {
        return None;
    }
    // SAFETY: `this` is the Objective-C receiver; verify dynamic class before reading its ivar.
    let is_provider: BOOL = unsafe { msg_send![this, isKindOfClass: ServicesProvider::class()] };
    if !from_objc_bool(is_provider) {
        return None;
    }
    ServicesProvider::sink(this)
}

unsafe extern "C-unwind" fn handle_service_invocation(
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
        autoreleasepool(|| {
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
#[doc(hidden)] pub fn handled_elsewhere() -> bool {
    if !NSThread::is_main_thread() { return false; }
    // SAFETY: Main thread verified above.
    let app = unsafe { NSApplication::shared_application() };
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
#[doc(hidden)] pub fn install(messages: &[String]) -> bool {
    if !NSThread::is_main_thread() { return false; }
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
    // SAFETY: Main thread verified above.
    let app = unsafe { NSApplication::shared_application() };
    ACTIVE.store(true, Ordering::Release);
    // SAFETY: `app` is the main-thread `NSApplication` singleton and `provider` is Rune's
    // immortal `RuneServicesProvider` instance answering every registered selector.
    unsafe {
        let _: () = msg_send![&app, setServicesProvider: provider];
    }
    true
}

/// Clears `NSApplication.servicesProvider` when it is still Rune's singleton and stops routing.
#[doc(hidden)] pub fn remove() {
    ACTIVE.store(false, Ordering::Release);
    if !NSThread::is_main_thread() { return; }
    let Some(&ours) = SINGLETON.get() else { return };
    if ours == 0 {
        return;
    }
    // SAFETY: Main thread verified above.
    let app = unsafe { NSApplication::shared_application() };
    // SAFETY: main-thread query and clear of `-[NSApplication servicesProvider]`; only clears
    // when the installed provider is still Rune's singleton so a user-installed provider survives.
    unsafe {
        let current: *mut AnyObject = msg_send![&app, servicesProvider];
        if std::ptr::eq(current, ours as *mut AnyObject) {
            let _: () = msg_send![&app, setServicesProvider: std::ptr::null_mut::<AnyObject>()];
        }
    }
}
