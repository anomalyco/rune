use super::uti::{ext_to_uti, mime_to_uti};
use crate::clipboard::macos::static_nsstring;
use crate::clipboard::mime::media_type;
use crate::drag_out::PromisedFile;
use rune_objc::app_kit::NSFilePromiseProvider;
use rune_objc::foundation::{
    NSCocoaErrorDomain, NSDictionary, NSError, NSLocalizedDescriptionKey, NSOperationQueue,
    NSPOSIXErrorDomain, NSURL,
};
use rune_objc::runtime::objc_getProtocol;
use rune_objc::{
    AnyObject, BOOL, Block, Class, Imp, NSString, Retained, Sel, class, from_objc_bool,
    ivar_ptr_mut, msg_send, msg_send_super, register_once, sel,
};
use std::ffi::{CStr, OsStr, c_char, c_void};
use std::mem;
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;
use std::ptr;
use std::sync::{
    Arc, OnceLock,
    atomic::{AtomicBool, Ordering},
};

/// `NSUserCancelledError` in `NSCocoaErrorDomain`: silent user cancellation in AppKit/Finder.
pub(super) const NS_USER_CANCELLED_ERROR: isize = 3072;

const IVAR_NAME: &CStr = c"_ivars";
static PROMISE_DELEGATE_CLS: OnceLock<&'static Class> = OnceLock::new();

struct PromiseDelegateIvars {
    promise: PromisedFile,
    queue: Retained<NSOperationQueue>,
    cancelled: Arc<AtomicBool>,
}

/// # Safety
///
/// `this` must be a live `RuneFilePromiseDelegate` instance whose `_ivars` slot was zeroed by
/// `+alloc` or initialized once with a `Box<PromiseDelegateIvars>` pointer.
unsafe fn delegate_ivars<'a>(this: *mut AnyObject) -> Option<&'a PromiseDelegateIvars> {
    // SAFETY: caller guarantees `this` is a live `RuneFilePromiseDelegate`.
    let slot = unsafe { ivar_ptr_mut::<*mut c_void>(this, IVAR_NAME)? };
    // SAFETY: `_ivars` holds null or the immutable `Box<PromiseDelegateIvars>` pointer set on init.
    let raw = unsafe { ptr::read(slot) }.cast::<PromiseDelegateIvars>();
    // SAFETY: `raw` remains valid and immutable until `dealloc` runs at refcount zero.
    unsafe { raw.as_ref() }
}

unsafe extern "C-unwind" fn file_name_for_type(
    this: *mut AnyObject,
    _cmd: Sel,
    _provider: *mut AnyObject,
    _file_type: *mut AnyObject,
) -> *mut AnyObject {
    let name = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: `this` is a live `RuneFilePromiseDelegate` invoked by AppKit.
        unsafe { delegate_ivars(this) }
            .map(|iv| iv.promise.name().to_owned())
            .unwrap_or_else(|| "file".to_owned())
    }))
    .unwrap_or_else(|_| "file".to_owned());
    NSString::from_str(&name).into_retained().autorelease()
}

unsafe extern "C-unwind" fn write_promise_to_url(
    this: *mut AnyObject,
    _cmd: Sel,
    _provider: *mut AnyObject,
    url: *mut NSURL,
    completion_handler: *const c_void,
) {
    let finish = |err: Option<Retained<NSError>>| {
        if completion_handler.is_null() {
            return;
        }
        let ptr = err.as_ref().map_or(ptr::null_mut(), Retained::as_ptr);
        let block = completion_handler.cast::<Block<dyn Fn(*mut NSError)>>();
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            // SAFETY: `completion_handler` is a non-null Objective-C block matching
            // `void (^)(NSError * _Nullable)` for this call, and `err` stays alive across `.call`.
            unsafe { (*block).call((ptr,)) };
        }))
        .is_err()
        {
            eprintln!("rune: file promise completion handler panicked");
        }
    };
    // SAFETY: `this` is a live `RuneFilePromiseDelegate` invoked by AppKit.
    let Some(iv) = (unsafe { delegate_ivars(this) }) else {
        finish(Some(io_error_to_nserror(&std::io::Error::other(
            "promised file delegate missing state",
        ))));
        return;
    };
    if iv.cancelled.load(Ordering::Acquire) {
        finish(Some(cancelled_nserror()));
        return;
    }
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: `url` is null or a live `NSURL` passed by AppKit for the duration of this call.
        let path = unsafe { url.as_ref() }
            .and_then(url_to_file_path)
            .ok_or_else(|| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "promised file destination URL is not a file path",
                )
            })?;
        if iv.cancelled.load(Ordering::Acquire) {
            return Ok(false);
        }
        iv.promise.fulfill_to(&path).map(|()| true)
    }));
    let err = match result {
        Ok(Ok(true)) => None,
        Ok(Ok(false)) => Some(cancelled_nserror()),
        Ok(Err(e)) => Some(io_error_to_nserror(&e)),
        Err(_) => Some(io_error_to_nserror(&std::io::Error::other(
            "promised file writer panicked",
        ))),
    };
    finish(err);
}

unsafe extern "C-unwind" fn operation_queue(
    this: *mut AnyObject,
    _cmd: Sel,
    _provider: *mut AnyObject,
) -> *mut NSOperationQueue {
    // SAFETY: `this` is a live `RuneFilePromiseDelegate` invoked by AppKit.
    match unsafe { delegate_ivars(this) } {
        Some(iv) => iv.queue.clone().autorelease(),
        None => ptr::null_mut(),
    }
}

unsafe extern "C-unwind" fn dealloc(this: *mut AnyObject, _cmd: Sel) {
    // SAFETY: `this` is a `RuneFilePromiseDelegate` being deallocated; `_ivars` holds null or the
    // `Box::into_raw` pointer installed once in `promise_provider`.
    let raw = unsafe {
        ivar_ptr_mut::<*mut c_void>(this, IVAR_NAME)
            .map_or(ptr::null_mut(), |slot| ptr::replace(slot, ptr::null_mut()))
    };
    if !raw.is_null()
        && std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            // SAFETY: `raw` was produced by `Box::into_raw` in `promise_provider` and taken once.
            unsafe { drop(Box::from_raw(raw.cast::<PromiseDelegateIvars>())) };
        }))
        .is_err()
    {
        eprintln!("rune: file promise delegate dealloc panicked");
    }
    // SAFETY: `this` is a live `RuneFilePromiseDelegate` subclassing `NSObject`.
    unsafe {
        let (): () = msg_send_super![this, class!(NSObject), dealloc];
    }
}

fn promise_delegate_class() -> &'static Class {
    register_once(
        &PROMISE_DELEGATE_CLS,
        class!(NSObject),
        c"RuneFilePromiseDelegate",
        |builder| {
            // SAFETY: `objc_getProtocol` returns null or a `'static` protocol descriptor.
            let proto = unsafe { objc_getProtocol(c"NSFilePromiseProviderDelegate".as_ptr()) };
            // SAFETY: non-null protocol descriptors live for `'static`.
            if let Some(proto) = unsafe { proto.as_ref() } {
                builder.add_protocol(proto);
            }
            // SAFETY: `_ivars` stores a raw `*mut c_void` matching Objective-C encoding `^v`.
            assert!(unsafe { builder.add_ivar::<*mut c_void>(IVAR_NAME, c"^v") });
            // SAFETY: each `extern "C-unwind"` function pointer matches its selector's ABI and
            // Objective-C type encoding.
            unsafe {
                let file_name_imp = mem::transmute::<
                    unsafe extern "C-unwind" fn(
                        *mut AnyObject,
                        Sel,
                        *mut AnyObject,
                        *mut AnyObject,
                    ) -> *mut AnyObject,
                    Imp,
                >(file_name_for_type);
                assert!(builder.add_method(
                    sel!(filePromiseProvider:fileNameForType:),
                    file_name_imp,
                    c"@@:@@",
                ));
                let write_imp = mem::transmute::<
                    unsafe extern "C-unwind" fn(
                        *mut AnyObject,
                        Sel,
                        *mut AnyObject,
                        *mut NSURL,
                        *const c_void,
                    ),
                    Imp,
                >(write_promise_to_url);
                assert!(builder.add_method(
                    sel!(filePromiseProvider:writePromiseToURL:completionHandler:),
                    write_imp,
                    c"v@:@@@?",
                ));
                let queue_imp = mem::transmute::<
                    unsafe extern "C-unwind" fn(
                        *mut AnyObject,
                        Sel,
                        *mut AnyObject,
                    ) -> *mut NSOperationQueue,
                    Imp,
                >(operation_queue);
                assert!(builder.add_method(
                    sel!(operationQueueForFilePromiseProvider:),
                    queue_imp,
                    c"@@:@",
                ));
                let dealloc_imp =
                    mem::transmute::<unsafe extern "C-unwind" fn(*mut AnyObject, Sel), Imp>(
                        dealloc,
                    );
                assert!(builder.add_method(sel!(dealloc), dealloc_imp, c"v@:"));
            }
        },
    )
}

/// Converts a file `NSURL` to a `PathBuf` using its native POSIX filesystem representation
/// (preserving arbitrary non-UTF-8 bytes and resolving file-reference URLs without throwing).
fn url_to_file_path(url: &NSURL) -> Option<PathBuf> {
    if !url.is_file_url() {
        return None;
    }
    let mut buf = [0u8; libc::PATH_MAX as usize];
    // SAFETY: `url` is a live file `NSURL`; `buf` is valid for `buf.len()` writable bytes
    // matching `-[NSURL getFileSystemRepresentation:maxLength:]` (`char *`, `NSUInteger`).
    let ok: BOOL = unsafe {
        msg_send![
            url,
            getFileSystemRepresentation: buf.as_mut_ptr().cast::<c_char>(),
            maxLength: buf.len()
        ]
    };
    if !from_objc_bool(ok) {
        return None;
    }
    let len = buf.iter().position(|&b| b == 0)?;
    (len > 0).then(|| PathBuf::from(OsStr::from_bytes(&buf[..len])))
}

fn cancelled_nserror() -> Retained<NSError> {
    // SAFETY: `NSCocoaErrorDomain` is an immutable Foundation `NSString *` static; passing `None`
    // for `user_info` creates a standard `NSUserCancelledError` (`3072`) `NSError`.
    unsafe {
        let domain = static_nsstring(NSCocoaErrorDomain);
        NSError::with_domain_code_user_info(&domain, NS_USER_CANCELLED_ERROR, None)
    }
}

fn io_error_to_nserror(err: &std::io::Error) -> Retained<NSError> {
    let code = err.raw_os_error().map_or(5isize, |c| c as isize);
    let desc = NSString::from_str(&err.to_string());
    // SAFETY: `NSLocalizedDescriptionKey` and `NSPOSIXErrorDomain` are immutable Foundation
    // `NSString *` statics, and `user_info` maps `NSString` key to `NSString` value as documented
    // by Cocoa.
    unsafe {
        let user_info =
            NSDictionary::from_pairs(&[NSLocalizedDescriptionKey], &[desc.as_objc_ptr()]);
        let domain = static_nsstring(NSPOSIXErrorDomain);
        NSError::with_domain_code_user_info(&domain, code, Some(&user_info))
    }
}

/// Resolves the AppKit UTI advertised by `NSFilePromiseProvider`: `public.folder` for
/// [`PromisedFile::FOLDER_MIME`] (because `mime_to_uti` constrains lookups to `public.data`), then
/// the explicit MIME hint, then the sanitized filename's extension, falling back to `public.data`.
pub(super) fn promise_uti(promise: &PromisedFile) -> NSString {
    if let Some(mime) = promise.mime_type() {
        if media_type(mime).eq_ignore_ascii_case(PromisedFile::FOLDER_MIME) {
            return NSString::from_str("public.folder");
        }
        if let Some(uti) = mime_to_uti(mime) {
            return uti;
        }
    }
    if let Some(ext) = std::path::Path::new(promise.name())
        .extension()
        .and_then(|e| e.to_str())
        && !ext.is_empty()
        && let Some(uti) = ext_to_uti(ext)
    {
        return uti;
    }
    NSString::from_str("public.data")
}

pub(super) fn promise_provider(
    promise: &PromisedFile,
    queue: Retained<NSOperationQueue>,
    cancelled: Arc<AtomicBool>,
) -> Retained<NSFilePromiseProvider> {
    let cls = promise_delegate_class();
    // SAFETY: `cls` is a registered `NSObject` subclass (`RuneFilePromiseDelegate`) whose
    // `+alloc`/`-init` returns an owned `+1` instance.
    let raw: *mut AnyObject = unsafe {
        let alloc: *mut AnyObject = msg_send![cls, alloc];
        msg_send![alloc, init]
    };
    // SAFETY: `raw` is `+1` retained per the `init` method family.
    let delegate =
        unsafe { Retained::from_retained(raw) }.expect("RuneFilePromiseDelegate init failed");
    let boxed = Box::into_raw(Box::new(PromiseDelegateIvars {
        promise: promise.clone(),
        queue,
        cancelled,
    }));
    // SAFETY: `_ivars` is a registered `*mut c_void` ivar on `RuneFilePromiseDelegate`,
    // initialized once before sharing `delegate` across threads and freed in `dealloc`.
    unsafe {
        let slot = ivar_ptr_mut::<*mut c_void>(delegate.as_ptr(), IVAR_NAME)
            .expect("RuneFilePromiseDelegate missing _ivars ivar");
        ptr::write(slot, boxed.cast::<c_void>());
    }
    let file_type = promise_uti(promise);
    // SAFETY: `delegate` implements all `NSFilePromiseProviderDelegate` selectors with
    // ABI-matching signatures; `NSFilePromiseProvider.delegate` is weak while `userInfo` is a
    // strong property. `RuneFilePromiseDelegate` holds no reference to `provider`, so storing
    // `delegate` in `userInfo` keeps it alive for the full lifetime of the promise (including
    // async writes after `draggingSession:endedAtPoint:operation:`) with no retain cycle.
    unsafe {
        let provider = NSFilePromiseProvider::with_file_type_delegate(&file_type, &delegate);
        provider.set_user_info(Some(&delegate));
        provider
    }
}
