//! iOS native document picker (`UIDocumentPickerViewController`) and security-scoped URL access
//! (`startAccessingSecurityScopedResource` / `stopAccessingSecurityScopedResource`).

#![allow(unsafe_code)]

use std::cell::RefCell;
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::PathBuf;
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{AnyClass, AnyObject, Bool, NSObject};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_foundation::{NSArray, NSString, NSURL};

use crate::file_dialog::{DialogAnswer, DialogOutcome, FileDialogKind, FileHandle, FileHandleProvider};

use super::display_link::WakeSlot;
use super::picker::{ContentTypeSpec, IosPickRequest, error_outcome, paths_outcome};
use super::view::deliver_file_dialog_answer;

#[link(name = "UniformTypeIdentifiers", kind = "framework")]
unsafe extern "C" {}

static SAVE_PLACEHOLDER_SEQ: AtomicU64 = AtomicU64::new(1);

/// Owns a retained security-scoped `NSURL` and calls `stopAccessingSecurityScopedResource` on drop
/// iff `startAccessingSecurityScopedResource` returned `YES`.
pub(super) struct SecurityScopedGuard {
    url: Retained<NSURL>,
    path: PathBuf,
    active: bool,
}

// SAFETY: `NSURL` is immutable and thread-safe per Foundation's thread-safety guarantees;
// `startAccessingSecurityScopedResource`, `stopAccessingSecurityScopedResource`, and Objective-C
// retain/release are thread-safe.
unsafe impl Send for SecurityScopedGuard {}
unsafe impl Sync for SecurityScopedGuard {}

impl SecurityScopedGuard {
    /// Starts security-scoped access on `url` (when needed) and extracts its local filesystem path.
    fn acquire(url: Retained<NSURL>) -> Option<Self> {
        if !url.isFileURL() {
            return None;
        }
        // SAFETY: `url` is a live retained `NSURL`; `startAccessingSecurityScopedResource` is safe
        // to call on any file URL and returns `NO` for URLs already inside the app's sandbox.
        let active: Bool = unsafe { msg_send![&*url, startAccessingSecurityScopedResource] };
        let path_str = url.path()?.to_string();
        if path_str.is_empty() {
            if active.as_bool() {
                // SAFETY: matches the `YES` returned above.
                unsafe {
                    let _: () = msg_send![&*url, stopAccessingSecurityScopedResource];
                }
            }
            return None;
        }
        Some(Self {
            url,
            path: PathBuf::from(path_str),
            active: active.as_bool(),
        })
    }

    pub(super) fn path(&self) -> &PathBuf {
        &self.path
    }
}

impl Drop for SecurityScopedGuard {
    fn drop(&mut self) {
        if self.active {
            // SAFETY: balanced 1:1 with `startAccessingSecurityScopedResource` returning `YES`.
            unsafe {
                let _: () = msg_send![&*self.url, stopAccessingSecurityScopedResource];
            }
        }
    }
}

/// Keeps a [`SecurityScopedGuard`] alive until the open `std::fs::File` stream is closed.
struct ScopedFile {
    // Declared before `_guard` so the OS file descriptor closes before revoking sandbox access.
    file: std::fs::File,
    _guard: Arc<SecurityScopedGuard>,
}

impl Read for ScopedFile {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.file.read(buf)
    }
}

impl Write for ScopedFile {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.file.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

/// [`FileHandleProvider`] backed by a security-scoped iOS document picker URL.
struct SecurityScopedProvider {
    guard: Arc<SecurityScopedGuard>,
}

impl FileHandleProvider for SecurityScopedProvider {
    fn reader(&self) -> io::Result<Box<dyn Read + Send>> {
        let file = std::fs::File::open(self.guard.path())?;
        Ok(Box::new(BufReader::new(ScopedFile {
            file,
            _guard: Arc::clone(&self.guard),
        })))
    }

    fn read_range(&self, offset: u64, len: usize) -> io::Result<Vec<u8>> {
        let mut file = std::fs::File::open(self.guard.path())?;
        crate::file_dialog::read_file_range(&mut file, offset, len)
    }

    fn writer(&self) -> io::Result<Box<dyn Write + Send>> {
        let file = std::fs::File::create(self.guard.path())?;
        Ok(Box::new(BufWriter::new(ScopedFile {
            file,
            _guard: Arc::clone(&self.guard),
        })))
    }

    fn size(&self) -> Option<u64> {
        std::fs::metadata(self.guard.path()).ok().map(|m| m.len())
    }
}

struct PickerCallbackState {
    id: u64,
    multiple: bool,
    handles: bool,
    slot: Arc<WakeSlot>,
    temp_dir: Option<PathBuf>,
}

#[derive(Default)]
struct PickerDelegateIvars {
    state: RefCell<Option<PickerCallbackState>>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "RuneIosDocumentPickerDelegate"]
    #[ivars = PickerDelegateIvars]
    struct DocumentPickerDelegate;

    impl DocumentPickerDelegate {
        #[unsafe(method(documentPicker:didPickDocumentsAtURLs:))]
        fn did_pick_documents(&self, _controller: *mut AnyObject, urls: *mut AnyObject) {
            let Some(cb) = self.ivars().state.borrow_mut().take() else {
                return;
            };
            cleanup_temp_dir(cb.temp_dir.as_deref());
            // SAFETY: UIKit delivers an `NSArray<NSURL *> *` on the main thread.
            let guards = unsafe { extract_security_scoped_urls(urls) };
            let (outcome, path_guards) = build_outcome(cb.multiple, cb.handles, guards);
            deliver_to_slot(&cb.slot, cb.id, outcome, path_guards);
        }

        #[unsafe(method(documentPickerWasCancelled:))]
        fn was_cancelled(&self, _controller: *mut AnyObject) {
            self.finish_cancelled();
        }

        #[unsafe(method(presentationControllerDidDismiss:))]
        fn presentation_did_dismiss(&self, _controller: *mut AnyObject) {
            self.finish_cancelled();
        }
    }
);

impl DocumentPickerDelegate {
    fn new(mtm: MainThreadMarker, state: PickerCallbackState) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(PickerDelegateIvars {
            state: RefCell::new(Some(state)),
        });
        // SAFETY: `NSObject`'s `init` initializes a freshly allocated instance on the main thread.
        unsafe { msg_send![super(this), init] }
    }

    fn disarm(&self) {
        let cb = self.ivars().state.borrow_mut().take();
        if let Some(cb) = cb {
            cleanup_temp_dir(cb.temp_dir.as_deref());
        }
    }

    fn finish_cancelled(&self) {
        let Some(cb) = self.ivars().state.borrow_mut().take() else {
            return;
        };
        cleanup_temp_dir(cb.temp_dir.as_deref());
        let outcome = if cb.handles {
            Ok(DialogAnswer::Handles(None))
        } else {
            paths_outcome(cb.multiple, None)
        };
        deliver_to_slot(&cb.slot, cb.id, outcome, Vec::new());
    }
}

/// Retains a presented `UIDocumentPickerViewController` and its weak-referenced delegate until
/// dismissal or `RuneView` teardown.
pub(super) struct ActivePicker {
    pub(super) id: u64,
    delegate: Retained<DocumentPickerDelegate>,
    picker: Retained<AnyObject>,
}

impl ActivePicker {
    /// Whether the picker delegate has not yet delivered its one-shot pick or cancel callback.
    pub(super) fn is_pending(&self) -> bool {
        self.delegate.ivars().state.borrow().is_some()
    }

    /// Disarms delegate callbacks, removes any temporary export folder, and dismisses the sheet if
    /// it is still presented.
    pub(super) fn dismiss_and_cleanup(self) {
        self.delegate.disarm();
        // SAFETY: main-thread UIKit dismissal of a live `UIDocumentPickerViewController`.
        unsafe {
            let _: () = msg_send![
                &*self.picker,
                dismissViewControllerAnimated: Bool::NO,
                completion: ptr::null::<AnyObject>()
            ];
        }
    }
}

fn deliver_to_slot(
    slot: &Arc<WakeSlot>,
    id: u64,
    outcome: DialogOutcome,
    path_guards: Vec<SecurityScopedGuard>,
) {
    if let Some(view) = slot.upgrade() {
        // SAFETY: main-thread UIKit callback with a strongly retained live `RuneView`.
        unsafe { deliver_file_dialog_answer(&view, id, outcome, path_guards) };
    }
}

fn build_outcome(
    multiple: bool,
    handles: bool,
    guards: Vec<SecurityScopedGuard>,
) -> (DialogOutcome, Vec<SecurityScopedGuard>) {
    if guards.is_empty() {
        let outcome = if handles {
            Ok(DialogAnswer::Handles(None))
        } else {
            paths_outcome(multiple, None)
        };
        return (outcome, Vec::new());
    }
    if handles {
        let file_handles: Vec<FileHandle> = guards
            .into_iter()
            .map(|guard| {
                let name = guard
                    .path()
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| guard.path().display().to_string());
                FileHandle::from_provider(
                    name,
                    SecurityScopedProvider {
                        guard: Arc::new(guard),
                    },
                )
            })
            .collect();
        (Ok(DialogAnswer::Handles(Some(file_handles))), Vec::new())
    } else {
        let paths: Vec<PathBuf> = guards.iter().map(|g| g.path().clone()).collect();
        (paths_outcome(multiple, Some(paths)), guards)
    }
}

unsafe fn extract_security_scoped_urls(urls: *mut AnyObject) -> Vec<SecurityScopedGuard> {
    if urls.is_null() {
        return Vec::new();
    }
    // SAFETY: `urls` is an `NSArray<NSURL *> *` passed by UIKit on the main thread.
    autoreleasepool(|_| unsafe {
        let count: usize = msg_send![urls, count];
        let mut out = Vec::with_capacity(count);
        for idx in 0..count {
            let raw: *mut NSURL = msg_send![urls, objectAtIndex: idx];
            if let Some(url) = Retained::retain(raw)
                && let Some(guard) = SecurityScopedGuard::acquire(url)
            {
                out.push(guard);
            }
        }
        out
    })
}

fn cleanup_temp_dir(dir: Option<&std::path::Path>) {
    if let Some(dir) = dir {
        let _ = std::fs::remove_dir_all(dir);
    }
}

fn create_save_placeholder(suggested_name: &str) -> Result<(PathBuf, PathBuf), String> {
    let seq = SAVE_PLACEHOLDER_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let dir = std::env::temp_dir().join(format!("rune-ios-save-{pid}-{seq}"));
    std::fs::create_dir_all(&dir)
        .map_err(|e| format!("failed to prepare iOS save directory: {e}"))?;
    let file_path = dir.join(suggested_name);
    std::fs::File::create(&file_path).map_err(|e| {
        let _ = std::fs::remove_dir_all(&dir);
        format!("failed to prepare iOS save placeholder: {e}")
    })?;
    Ok((dir, file_path))
}

unsafe fn resolve_ut_types(specs: &[ContentTypeSpec]) -> Option<Retained<NSArray<AnyObject>>> {
    let ut_cls = AnyClass::get(c"UTType")?;
    let mut resolved: Vec<Retained<AnyObject>> = Vec::with_capacity(specs.len().max(1));
    for spec in specs {
        // SAFETY: `UTType` class factory methods return autoreleased `UTType *` or nil.
        let ut: Option<Retained<AnyObject>> = unsafe {
            match spec {
                ContentTypeSpec::Identifier(id) => {
                    let s = NSString::from_str(id);
                    msg_send![ut_cls, typeWithIdentifier: &*s]
                }
                ContentTypeSpec::Extension(ext) => {
                    let s = NSString::from_str(ext);
                    msg_send![ut_cls, typeWithFilenameExtension: &*s]
                }
                ContentTypeSpec::MimeType(mime) => {
                    let s = NSString::from_str(mime);
                    msg_send![ut_cls, typeWithMIMEType: &*s]
                }
            }
        };
        if let Some(ut) = ut {
            resolved.push(ut);
        }
    }
    if resolved.is_empty() {
        let fallback_id = NSString::from_str("public.item");
        // SAFETY: `public.item` is a built-in UniformTypeIdentifiers base type on iOS 14+.
        let fallback: Option<Retained<AnyObject>> =
            unsafe { msg_send![ut_cls, typeWithIdentifier: &*fallback_id] };
        if let Some(ut) = fallback {
            resolved.push(ut);
        }
    }
    if resolved.is_empty() {
        return None;
    }
    Some(NSArray::from_retained_slice(&resolved))
}

/// Walks the `UIResponder` chain from `view`, falling back to `view.window.rootViewController`,
/// then advances through any already-presented view controllers to find the topmost presenter.
pub(super) unsafe fn presenting_view_controller(view: &AnyObject) -> Option<*mut AnyObject> {
    let vc_cls = AnyClass::get(c"UIViewController")?;
    // SAFETY: responder-chain and window queries run on the UIKit main thread.
    unsafe {
        let mut candidate: *mut AnyObject = ptr::null_mut();
        let mut responder: *mut AnyObject = msg_send![view, nextResponder];
        while !responder.is_null() {
            let is_vc: Bool = msg_send![responder, isKindOfClass: vc_cls];
            if is_vc.as_bool() {
                candidate = responder;
                break;
            }
            responder = msg_send![responder, nextResponder];
        }
        if candidate.is_null() {
            let window: *mut AnyObject = msg_send![view, window];
            if !window.is_null() {
                candidate = msg_send![window, rootViewController];
            }
        }
        if candidate.is_null() {
            return None;
        }
        loop {
            let presented: *mut AnyObject = msg_send![candidate, presentedViewController];
            if presented.is_null() {
                break;
            }
            let dismissing: Bool = msg_send![presented, isBeingDismissed];
            if dismissing.as_bool() {
                break;
            }
            candidate = presented;
        }
        Some(candidate)
    }
}

/// Presents a native `UIDocumentPickerViewController` over `view`'s view controller.
///
/// Must be called on the UIKit main thread without holding `RuneView`'s `RefCell` borrow.
pub(super) unsafe fn present_picker(
    view: &AnyObject,
    slot: Arc<WakeSlot>,
    req: IosPickRequest,
) -> Result<ActivePicker, DialogOutcome> {
    let Some(mtm) = MainThreadMarker::new() else {
        return Err(error_outcome(
            "iOS document picker must be presented on the main thread",
        ));
    };
    // SAFETY: verified main thread; UIKit classes and selectors match iOS 15+ contracts.
    autoreleasepool(|_| unsafe {
        let Some(presenter) = presenting_view_controller(view) else {
            return Err(error_outcome(
                "no iOS view controller available to present document picker",
            ));
        };
        let Some(picker_cls) = AnyClass::get(c"UIDocumentPickerViewController") else {
            return Err(error_outcome("UIDocumentPickerViewController unavailable"));
        };

        let (picker, temp_dir) = match req.kind {
            FileDialogKind::Open | FileDialogKind::Folder => {
                let Some(ut_array) = resolve_ut_types(&req.content_types) else {
                    return Err(error_outcome("UniformTypeIdentifiers UTType unavailable"));
                };
                let alloc: *mut AnyObject = msg_send![picker_cls, alloc];
                let raw: *mut AnyObject = msg_send![
                    alloc,
                    initForOpeningContentTypes: &*ut_array,
                    asCopy: Bool::NO
                ];
                let Some(picker) = Retained::from_raw(raw) else {
                    return Err(error_outcome(
                        "UIDocumentPickerViewController initialization failed",
                    ));
                };
                let _: () = msg_send![&*picker, setAllowsMultipleSelection: Bool::new(req.multiple)];
                (picker, None)
            }
            FileDialogKind::Save => {
                let (dir, placeholder) = create_save_placeholder(&req.suggested_name)
                    .map_err(error_outcome)?;
                let Some(path_str) = placeholder.to_str() else {
                    cleanup_temp_dir(Some(&dir));
                    return Err(error_outcome("iOS save placeholder path is not valid UTF-8"));
                };
                let url = NSURL::fileURLWithPath_isDirectory(&NSString::from_str(path_str), false);
                let urls = NSArray::from_retained_slice(&[url]);
                let alloc: *mut AnyObject = msg_send![picker_cls, alloc];
                let raw: *mut AnyObject = msg_send![
                    alloc,
                    initForExportingURLs: &*urls,
                    asCopy: Bool::NO
                ];
                let Some(picker) = Retained::from_raw(raw) else {
                    cleanup_temp_dir(Some(&dir));
                    return Err(error_outcome(
                        "UIDocumentPickerViewController export initialization failed",
                    ));
                };
                (picker, Some(dir))
            }
        };

        if let Some(dir) = &req.directory
            && let Some(dir_str) = dir.to_str()
            && !dir_str.is_empty()
        {
            let dir_url = NSURL::fileURLWithPath_isDirectory(&NSString::from_str(dir_str), true);
            let _: () = msg_send![&*picker, setDirectoryURL: &*dir_url];
        }

        let delegate = DocumentPickerDelegate::new(
            mtm,
            PickerCallbackState {
                id: req.id,
                multiple: req.multiple,
                handles: req.handles,
                slot,
                temp_dir,
            },
        );
        let _: () = msg_send![&*picker, setDelegate: &*delegate];
        let pres: *mut AnyObject = msg_send![&*picker, presentationController];
        if !pres.is_null() {
            let _: () = msg_send![pres, setDelegate: &*delegate];
        }
        let _: () = msg_send![
            presenter,
            presentViewController: &*picker,
            animated: Bool::YES,
            completion: ptr::null::<AnyObject>()
        ];
        Ok(ActivePicker {
            id: req.id,
            delegate,
            picker,
        })
    })
}