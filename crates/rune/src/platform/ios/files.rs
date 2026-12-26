//! iOS native document picker (`UIDocumentPickerViewController`) and security-scoped URL access
//! (`startAccessingSecurityScopedResource` / `stopAccessingSecurityScopedResource`).

#![allow(unsafe_code)]

use std::cell::RefCell;
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::PathBuf;
use std::ptr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use rune_objc::foundation::{NSArray, NSString, NSThread, NSURL};
use rune_objc::{
    AnyObject, BOOL, Class, NO, Retained, Sel, YES, autoreleasepool, from_objc_bool, lookup_class,
    msg_send, objc_bool, sel,
};

use crate::file_dialog::{DialogAnswer, DialogOutcome, FileDialogKind, FileHandle, FileHandleProvider};

use super::display_link::WakeSlot;
use super::host::objc::{
    add_boxed_ivars_slot, add_method, alloc_init_with_ivars, dealloc_boxed_ivars, read_boxed_ivars,
    rune_subclass,
};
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
        if !url.is_file_url() {
            return None;
        }
        // SAFETY: `url` is a live retained `NSURL`; `startAccessingSecurityScopedResource` is safe
        // to call on any file URL and returns `false` for URLs already inside the app's sandbox.
        let active = unsafe { url.start_accessing_security_scoped_resource() };
        let path_str = url.path()?.to_string_utf8();
        if path_str.is_empty() {
            if active {
                // SAFETY: matches the `true` returned above.
                unsafe { url.stop_accessing_security_scoped_resource() };
            }
            return None;
        }
        Some(Self {
            url,
            path: PathBuf::from(path_str),
            active,
        })
    }

    pub(super) fn path(&self) -> &PathBuf {
        &self.path
    }
}

impl Drop for SecurityScopedGuard {
    fn drop(&mut self) {
        if self.active {
            // SAFETY: balanced 1:1 with `startAccessingSecurityScopedResource` returning `true`.
            unsafe { self.url.stop_accessing_security_scoped_resource() };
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

struct PickerDelegateIvars {
    state: RefCell<Option<PickerCallbackState>>,
}

impl PickerDelegateIvars {
    fn disarm(&self) {
        if let Some(cb) = self.state.borrow_mut().take() {
            cleanup_temp_dir(cb.temp_dir.as_deref());
        }
    }

    fn finish_cancelled(&self) {
        let Some(cb) = self.state.borrow_mut().take() else {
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

extern "C-unwind" fn picker_did_pick_documents(
    this: *mut AnyObject,
    _cmd: Sel,
    _controller: *mut AnyObject,
    urls: *mut AnyObject,
) {
    // SAFETY: `this` is a live `RuneIosDocumentPickerDelegate` on UIKit's main thread.
    let Some(ivars) = (unsafe { read_boxed_ivars::<PickerDelegateIvars>(this) }) else {
        return;
    };
    let Some(cb) = ivars.state.borrow_mut().take() else {
        return;
    };
    cleanup_temp_dir(cb.temp_dir.as_deref());
    // SAFETY: UIKit delivers an `NSArray<NSURL *> *` on the main thread.
    let guards = unsafe { extract_security_scoped_urls(urls) };
    let (outcome, path_guards) = build_outcome(cb.multiple, cb.handles, guards);
    deliver_to_slot(&cb.slot, cb.id, outcome, path_guards);
}

extern "C-unwind" fn picker_was_cancelled(
    this: *mut AnyObject,
    _cmd: Sel,
    _controller: *mut AnyObject,
) {
    // SAFETY: `this` is a live `RuneIosDocumentPickerDelegate` on UIKit's main thread.
    if let Some(ivars) = unsafe { read_boxed_ivars::<PickerDelegateIvars>(this) } {
        ivars.finish_cancelled();
    }
}

fn document_picker_delegate_class() -> &'static Class {
    static CLASS: OnceLock<&'static Class> = OnceLock::new();
    rune_subclass(&CLASS, c"RuneIosDocumentPickerDelegate", c"NSObject", |builder| {
        add_boxed_ivars_slot(builder);
        // SAFETY: method signatures match `UIDocumentPickerDelegate`,
        // `UIAdaptivePresentationControllerDelegate`, and `NSObject.dealloc`.
        unsafe {
            add_method!(
                builder,
                sel!(documentPicker:didPickDocumentsAtURLs:),
                c"v@:@@",
                picker_did_pick_documents => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject)
            );
            add_method!(
                builder,
                sel!(documentPickerWasCancelled:),
                c"v@:@",
                picker_was_cancelled => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject)
            );
            add_method!(
                builder,
                sel!(presentationControllerDidDismiss:),
                c"v@:@",
                picker_was_cancelled => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject)
            );
            add_method!(
                builder,
                sel!(dealloc),
                c"v@:",
                dealloc_boxed_ivars::<PickerDelegateIvars> => unsafe extern "C-unwind" fn(*mut AnyObject, Sel)
            );
        }
    })
}

fn new_document_picker_delegate(state: PickerCallbackState) -> Option<Retained<AnyObject>> {
    // SAFETY: `document_picker_delegate_class` registers `IVARS_SLOT` and `dealloc_boxed_ivars`.
    unsafe {
        alloc_init_with_ivars(
            document_picker_delegate_class(),
            PickerDelegateIvars {
                state: RefCell::new(Some(state)),
            },
        )
    }
}

/// Retains a presented `UIDocumentPickerViewController` and its weak-referenced delegate until
/// dismissal or `RuneView` teardown.
pub(super) struct ActivePicker {
    pub(super) id: u64,
    delegate: Retained<AnyObject>,
    picker: Retained<AnyObject>,
}

impl ActivePicker {
    /// Whether the picker delegate has not yet delivered its one-shot pick or cancel callback.
    pub(super) fn is_pending(&self) -> bool {
        // SAFETY: `self.delegate` is a live `RuneIosDocumentPickerDelegate` on the main thread.
        unsafe { read_boxed_ivars::<PickerDelegateIvars>(self.delegate.as_ptr()) }
            .is_some_and(|ivars| ivars.state.borrow().is_some())
    }

    /// Disarms delegate callbacks, removes any temporary export folder, and dismisses the sheet if
    /// it is still presented.
    pub(super) fn dismiss_and_cleanup(self) {
        // SAFETY: `self.delegate` is a live `RuneIosDocumentPickerDelegate` on the main thread.
        if let Some(ivars) =
            unsafe { read_boxed_ivars::<PickerDelegateIvars>(self.delegate.as_ptr()) }
        {
            ivars.disarm();
        }
        // SAFETY: main-thread UIKit dismissal of a live `UIDocumentPickerViewController`.
        unsafe {
            let _: () = msg_send![
                &*self.picker,
                dismissViewControllerAnimated: NO,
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
    autoreleasepool(|| unsafe {
        let count: usize = msg_send![urls, count];
        let mut out = Vec::with_capacity(count);
        for idx in 0..count {
            let raw: *mut NSURL = msg_send![urls, objectAtIndex: idx];
            if let Some(url) = Retained::retain_raw(raw)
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

unsafe fn resolve_ut_types(specs: &[ContentTypeSpec]) -> Option<Retained<NSArray>> {
    let ut_cls = lookup_class(c"UTType")?;
    let mut resolved: Vec<Retained<AnyObject>> = Vec::with_capacity(specs.len().max(1));
    for spec in specs {
        // SAFETY: `UTType` class factory methods return autoreleased `UTType *` or nil.
        let raw: *mut AnyObject = unsafe {
            match spec {
                ContentTypeSpec::Identifier(id) => {
                    let s = NSString::from_str(id);
                    msg_send![ut_cls, typeWithIdentifier: s.as_objc_ptr()]
                }
                ContentTypeSpec::Extension(ext) => {
                    let s = NSString::from_str(ext);
                    msg_send![ut_cls, typeWithFilenameExtension: s.as_objc_ptr()]
                }
                ContentTypeSpec::MimeType(mime) => {
                    let s = NSString::from_str(mime);
                    msg_send![ut_cls, typeWithMIMEType: s.as_objc_ptr()]
                }
            }
        };
        // SAFETY: retains the returned `UTType *` if non-null.
        if let Some(ut) = unsafe { Retained::retain_raw(raw) } {
            resolved.push(ut);
        }
    }
    if resolved.is_empty() {
        let fallback_id = NSString::from_str("public.item");
        // SAFETY: `public.item` is a built-in UniformTypeIdentifiers base type on iOS 14+.
        let raw: *mut AnyObject =
            unsafe { msg_send![ut_cls, typeWithIdentifier: fallback_id.as_objc_ptr()] };
        // SAFETY: retains the returned `UTType *` if non-null.
        if let Some(ut) = unsafe { Retained::retain_raw(raw) } {
            resolved.push(ut);
        }
    }
    if resolved.is_empty() {
        return None;
    }
    let ptrs: Vec<*const AnyObject> = resolved.iter().map(|u| u.as_ptr().cast_const()).collect();
    // SAFETY: every pointer in `ptrs` is kept alive and non-null by `resolved`.
    Some(unsafe { NSArray::from_ptrs(&ptrs) })
}

/// Walks the `UIResponder` chain from `view`, falling back to `view.window.rootViewController`,
/// then advances through any already-presented view controllers to find the topmost presenter.
pub(super) unsafe fn presenting_view_controller(view: &AnyObject) -> Option<*mut AnyObject> {
    let vc_cls = lookup_class(c"UIViewController")?;
    // SAFETY: responder-chain and window queries run on the UIKit main thread.
    unsafe {
        let mut candidate: *mut AnyObject = ptr::null_mut();
        let mut responder: *mut AnyObject = msg_send![view, nextResponder];
        while !responder.is_null() {
            let is_vc: BOOL = msg_send![responder, isKindOfClass: ptr::from_ref(vc_cls)];
            if from_objc_bool(is_vc) {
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
            let dismissing: BOOL = msg_send![presented, isBeingDismissed];
            if from_objc_bool(dismissing) {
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
    if !NSThread::is_main_thread() {
        return Err(error_outcome(
            "iOS document picker must be presented on the main thread",
        ));
    }
    // SAFETY: verified main thread; UIKit classes and selectors match iOS 15+ contracts.
    autoreleasepool(|| unsafe {
        let Some(presenter) = presenting_view_controller(view) else {
            return Err(error_outcome(
                "no iOS view controller available to present document picker",
            ));
        };
        let Some(picker_cls) = lookup_class(c"UIDocumentPickerViewController") else {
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
                    initForOpeningContentTypes: ut_array.as_ptr(),
                    asCopy: NO
                ];
                let Some(picker) = Retained::from_retained(raw) else {
                    return Err(error_outcome(
                        "UIDocumentPickerViewController initialization failed",
                    ));
                };
                let _: () =
                    msg_send![&*picker, setAllowsMultipleSelection: objc_bool(req.multiple)];
                (picker, None)
            }
            FileDialogKind::Save => {
                let (dir, placeholder) = create_save_placeholder(&req.suggested_name)
                    .map_err(error_outcome)?;
                let Some(path_str) = placeholder.to_str() else {
                    cleanup_temp_dir(Some(&dir));
                    return Err(error_outcome("iOS save placeholder path is not valid UTF-8"));
                };
                let Some(url) =
                    NSURL::file_url_with_path_is_directory(&NSString::from_str(path_str), false)
                else {
                    cleanup_temp_dir(Some(&dir));
                    return Err(error_outcome(
                        "iOS save placeholder path is not a valid file URL",
                    ));
                };
                let urls = NSArray::from_ptrs(&[url.as_objc_ptr().cast_const()]);
                let alloc: *mut AnyObject = msg_send![picker_cls, alloc];
                let raw: *mut AnyObject = msg_send![
                    alloc,
                    initForExportingURLs: urls.as_ptr(),
                    asCopy: NO
                ];
                let Some(picker) = Retained::from_retained(raw) else {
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
            && let Some(dir_url) =
                NSURL::file_url_with_path_is_directory(&NSString::from_str(dir_str), true)
        {
            let _: () = msg_send![&*picker, setDirectoryURL: dir_url.as_ptr()];
        }

        let Some(delegate) = new_document_picker_delegate(PickerCallbackState {
            id: req.id,
            multiple: req.multiple,
            handles: req.handles,
            slot,
            temp_dir: temp_dir.clone(),
        }) else {
            cleanup_temp_dir(temp_dir.as_deref());
            return Err(error_outcome("UIDocumentPickerViewController delegate init failed"));
        };
        let _: () = msg_send![&*picker, setDelegate: delegate.as_ptr()];
        let pres: *mut AnyObject = msg_send![&*picker, presentationController];
        if !pres.is_null() {
            let _: () = msg_send![pres, setDelegate: delegate.as_ptr()];
        }
        let _: () = msg_send![
            presenter,
            presentViewController: picker.as_ptr(),
            animated: YES,
            completion: ptr::null::<AnyObject>()
        ];
        Ok(ActivePicker {
            id: req.id,
            delegate,
            picker,
        })
    })
}