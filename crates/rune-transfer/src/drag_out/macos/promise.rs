use super::uti::{ext_to_uti, mime_to_uti};
use crate::drag_out::PromisedFile;
use objc2::{
    AnyThread, DefinedClass, define_class, msg_send,
    rc::Retained,
    runtime::{AnyObject, NSObjectProtocol, ProtocolObject},
};
use objc2_app_kit::{NSFilePromiseProvider, NSFilePromiseProviderDelegate};
use objc2_foundation::{
    NSCocoaErrorDomain, NSDictionary, NSError, NSLocalizedDescriptionKey, NSObject,
    NSOperationQueue, NSPOSIXErrorDomain, NSString, NSURL,
};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

/// `NSUserCancelledError` in `NSCocoaErrorDomain`: silent user cancellation in AppKit/Finder.
pub(super) const NS_USER_CANCELLED_ERROR: isize = 3072;

struct PromiseDelegateIvars {
    promise: PromisedFile,
    queue: Retained<NSOperationQueue>,
    cancelled: Arc<AtomicBool>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = AnyThread]
    #[name = "RuneFilePromiseDelegate"]
    #[ivars = PromiseDelegateIvars]
    struct PromiseDelegate;

    // SAFETY: `PromiseDelegate` inherits from `NSObject`, which implements `NSObjectProtocol`.
    unsafe impl NSObjectProtocol for PromiseDelegate {}

    // SAFETY: `PromiseDelegate` is `AnyThread` (`PromisedFile`, `NSOperationQueue`, and
    // `Arc<AtomicBool>` are `Send + Sync`), every method matches AppKit's
    // `NSFilePromiseProviderDelegate` selector ABI, and every Rust callback boundary is guarded
    // with `catch_unwind`.
    unsafe impl NSFilePromiseProviderDelegate for PromiseDelegate {
        #[unsafe(method_id(filePromiseProvider:fileNameForType:))]
        fn file_name_for_type(
            &self,
            _provider: &NSFilePromiseProvider,
            _file_type: &NSString,
        ) -> Retained<NSString> {
            let name = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                self.ivars().promise.name().to_owned()
            }))
            .unwrap_or_else(|_| "file".to_owned());
            NSString::from_str(&name)
        }

        #[unsafe(method(filePromiseProvider:writePromiseToURL:completionHandler:))]
        fn write_promise_to_url(
            &self,
            _provider: &NSFilePromiseProvider,
            url: &NSURL,
            completion_handler: &block2::DynBlock<dyn Fn(*mut NSError)>,
        ) {
            if self.ivars().cancelled.load(Ordering::Acquire) {
                let err = cancelled_nserror();
                completion_handler.call((Retained::as_ptr(&err) as *mut NSError,));
                return;
            }
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let path = url.to_file_path().ok_or_else(|| {
                    std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "promised file destination URL is not a file path",
                    )
                })?;
                if self.ivars().cancelled.load(Ordering::Acquire) {
                    return Ok(false);
                }
                self.ivars().promise.fulfill_to(&path).map(|()| true)
            }));
            let err = match result {
                Ok(Ok(true)) => None,
                Ok(Ok(false)) => Some(cancelled_nserror()),
                Ok(Err(e)) => Some(io_error_to_nserror(&e)),
                Err(_) => Some(io_error_to_nserror(&std::io::Error::other(
                    "promised file writer panicked",
                ))),
            };
            let ptr = err.as_ref().map_or(std::ptr::null_mut(), |e| {
                Retained::as_ptr(e) as *mut NSError
            });
            completion_handler.call((ptr,));
        }

        #[unsafe(method_id(operationQueueForFilePromiseProvider:))]
        fn operation_queue(&self, _provider: &NSFilePromiseProvider) -> Retained<NSOperationQueue> {
            self.ivars().queue.clone()
        }
    }
);

fn cancelled_nserror() -> Retained<NSError> {
    // SAFETY: `NSCocoaErrorDomain` is an immutable Foundation static; passing `None` for
    // `userInfo` creates a standard `NSUserCancelledError` (`3072`) `NSError`.
    unsafe {
        NSError::errorWithDomain_code_userInfo(NSCocoaErrorDomain, NS_USER_CANCELLED_ERROR, None)
    }
}

fn io_error_to_nserror(err: &std::io::Error) -> Retained<NSError> {
    let code = err.raw_os_error().map_or(5isize, |c| c as isize);
    let desc = NSString::from_str(&err.to_string());
    let desc_obj: &AnyObject = &desc;
    // SAFETY: `NSLocalizedDescriptionKey` and `NSPOSIXErrorDomain` are immutable Foundation
    // statics, and `user_info` maps `NSString` key to `NSString` value as documented by Cocoa.
    unsafe {
        let user_info = NSDictionary::from_slices(&[NSLocalizedDescriptionKey], &[desc_obj]);
        NSError::errorWithDomain_code_userInfo(NSPOSIXErrorDomain, code, Some(&user_info))
    }
}

/// Resolves the AppKit UTI advertised by `NSFilePromiseProvider`: explicit MIME hint first, then
/// the sanitized filename's extension, falling back to `public.data`.
pub(super) fn promise_uti(promise: &PromisedFile) -> Retained<NSString> {
    if let Some(mime) = promise.mime_type()
        && let Some(uti) = mime_to_uti(mime)
    {
        return uti;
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
    let alloc = PromiseDelegate::alloc().set_ivars(PromiseDelegateIvars {
        promise: promise.clone(),
        queue,
        cancelled,
    });
    // SAFETY: `PromiseDelegate` inherits directly from `NSObject`; `super.init` initializes it.
    let delegate: Retained<PromiseDelegate> = unsafe { msg_send![super(alloc), init] };
    let file_type = promise_uti(promise);
    let proto = ProtocolObject::from_ref(&*delegate);
    let provider = NSFilePromiseProvider::initWithFileType_delegate(
        NSFilePromiseProvider::alloc(),
        &file_type,
        proto,
    );
    // SAFETY: `NSFilePromiseProvider.delegate` is weak while `userInfo` is a strong property.
    // `PromiseDelegate` holds no reference to `provider`, so storing `delegate` in `userInfo`
    // keeps it alive for the full lifetime of the promise (including async writes after
    // `draggingSession:endedAtPoint:operation:`) with no retain cycle.
    unsafe {
        provider.setUserInfo(Some(proto.as_ref()));
    }
    provider
}
