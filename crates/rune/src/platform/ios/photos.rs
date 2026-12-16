//! Native iOS photo library picker (`PHPickerViewController` in `PhotosUI`).
//!
//! Copies each picked `NSItemProvider` file representation synchronously inside Foundation's
//! asynchronous background `loadFileRepresentationForTypeIdentifier:completionHandler:` callback
//! into a scoped temporary directory managed by [`copy_to_temp_photo_handle`] so neither the main
//! thread nor iOS's ephemeral provider file lifetime is violated.

#![allow(unsafe_code)]

use std::cell::RefCell;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::ptr;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use rune_objc::foundation::{NSArray, NSError, NSItemProvider, NSString, NSThread, NSURL};
use rune_objc::{
    AnyObject, Class, NO, RcBlock, Retained, Sel, YES, autoreleasepool, class, lookup_class,
    msg_send, sel,
};

use crate::file_dialog::{DialogAnswer, DialogOutcome, FileDialogError, FileHandle, PhotoFilter};
use crate::platform::main_queue;

use super::display_link::WakeSlot;
use super::files::presenting_view_controller;
use super::host::objc::{
    add_boxed_ivars_slot, add_method, alloc_init_with_ivars, dealloc_boxed_ivars, downcast_ref,
    read_boxed_ivars, read_nsstring_if_kind, rune_subclass,
};
use super::picker::{
    IosPhotoPickRequest, copy_to_temp_photo_handle, error_outcome, phpicker_representation_mode,
    preferred_photo_type_identifier, resolve_photo_file_name,
};
use super::view::deliver_file_dialog_answer;

#[link(name = "PhotosUI", kind = "framework")]
unsafe extern "C" {
    // Anchors a direct symbol reference so Apple's linker preserves `PhotosUI`'s load command.
    #[link_name = "OBJC_CLASS_$_PHPickerConfiguration"]
    static PHPICKER_CONFIGURATION_CLASS: Class;
}

#[link(name = "UniformTypeIdentifiers", kind = "framework")]
unsafe extern "C" {}

struct BatchState {
    slots: Vec<Option<Result<FileHandle, String>>>,
    remaining: usize,
    delivered: bool,
}

/// Coordinates concurrent background `NSItemProvider` copies for one `PHPickerViewController`
/// selection while preserving the user's pick order and supporting view-teardown cancellation.
struct PhotoBatch {
    id: u64,
    slot: Arc<WakeSlot>,
    cancelled: AtomicBool,
    state: Mutex<BatchState>,
}

impl PhotoBatch {
    fn new(id: u64, slot: Arc<WakeSlot>, count: usize) -> Arc<Self> {
        let mut slots = Vec::with_capacity(count);
        slots.resize_with(count, || None);
        Arc::new(Self {
            id,
            slot,
            cancelled: AtomicBool::new(false),
            state: Mutex::new(BatchState {
                slots,
                remaining: count,
                delivered: false,
            }),
        })
    }

    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire) || !self.slot.is_alive()
    }

    fn is_finished(&self) -> bool {
        if self.cancelled.load(Ordering::Acquire) {
            return true;
        }
        let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.delivered
    }

    fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
        let slots = {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.delivered = true;
            guard.remaining = 0;
            std::mem::take(&mut guard.slots)
        };
        // Release any already-copied temporary files outside the lock.
        drop(slots);
    }

    fn complete(self: &Arc<Self>, index: usize, item: Result<FileHandle, String>) {
        if self.is_cancelled() {
            drop(item);
            return;
        }
        let slots = {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if guard.delivered || index >= guard.slots.len() || guard.slots[index].is_some() {
                drop(guard);
                drop(item);
                return;
            }
            guard.slots[index] = Some(item);
            guard.remaining = guard.remaining.saturating_sub(1);
            if guard.remaining > 0 {
                return;
            }
            guard.delivered = true;
            std::mem::take(&mut guard.slots)
        };
        let outcome = finalize_slots(slots);
        if self.is_cancelled() {
            drop(outcome);
            return;
        }
        let id = self.id;
        let slot = Arc::clone(&self.slot);
        main_queue::on_main(move || {
            if let Some(view) = slot.upgrade() {
                // SAFETY: `main_queue::on_main` executes on UIKit's main queue with a strongly
                // retained live `RuneView`.
                unsafe { deliver_file_dialog_answer(&view, id, outcome, Vec::new()) };
            }
        });
    }
}

fn finalize_slots(slots: Vec<Option<Result<FileHandle, String>>>) -> DialogOutcome {
    let mut handles = Vec::with_capacity(slots.len());
    for entry in slots {
        match entry {
            Some(Ok(handle)) => handles.push(handle),
            Some(Err(msg)) => {
                // Dropping `handles` removes every already-copied temporary directory.
                return Err(FileDialogError(msg));
            }
            None => {
                return Err(FileDialogError(
                    "photo picker finished with a missing asset result".into(),
                ));
            }
        }
    }
    if handles.is_empty() {
        Ok(DialogAnswer::Handles(None))
    } else {
        Ok(DialogAnswer::Handles(Some(handles)))
    }
}

struct ScopeStop<'a> {
    url: &'a NSURL,
    active: bool,
}

impl Drop for ScopeStop<'_> {
    fn drop(&mut self) {
        if self.active {
            // SAFETY: balanced 1:1 with `startAccessingSecurityScopedResource` returning `true`.
            unsafe {
                self.url.stop_accessing_security_scoped_resource();
            }
        }
    }
}

/// Copies the ephemeral `NSURL` delivered by `NSItemProvider` before returning from the handler.
///
/// # Safety
/// `url` and `error` must be null or valid Objective-C pointers for the duration of the callback.
unsafe fn copy_provider_result(
    index: usize,
    suggested_name: Option<&str>,
    url: *mut NSURL,
    error: *mut NSError,
) -> Result<FileHandle, String> {
    // SAFETY: `error` is null or a valid `NSError *` for this callback invocation.
    if let Some(err) = unsafe { error.as_ref() } {
        let desc = err.localized_description().to_string_utf8();
        let msg = if desc.is_empty() {
            "iOS failed to load the selected photo".into()
        } else {
            desc
        };
        return Err(msg);
    }
    // SAFETY: `url` is null or a valid `NSURL *` for the duration of this completion callback.
    let Some(url_ref) = (unsafe { url.as_ref() }) else {
        return Err("iOS photo picker returned no file URL".into());
    };
    if !url_ref.is_file_url() {
        return Err("iOS photo picker returned a non-file URL".into());
    }
    // SAFETY: `startAccessingSecurityScopedResource` is safe on any file URL and returns `false`
    // when no security scope is required; balanced by `ScopeStop::drop`.
    let active = unsafe { url_ref.start_accessing_security_scoped_resource() };
    let _scope = ScopeStop {
        url: url_ref,
        active,
    };
    let Some(path_ns) = url_ref.path() else {
        return Err("iOS photo picker returned a URL with no filesystem path".into());
    };
    let path_str = path_ns.to_string_utf8();
    if path_str.is_empty() {
        return Err("iOS photo picker returned an empty filesystem path".into());
    }
    let src_path = Path::new(&path_str);
    let url_name = src_path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned());
    let display_name = resolve_photo_file_name(index, suggested_name, url_name.as_deref());
    copy_to_temp_photo_handle(src_path, &display_name)
        .map_err(|e| format!("failed to copy selected photo: {e}"))
}

struct PhotoCallbackState {
    id: u64,
    filter: PhotoFilter,
    slot: Arc<WakeSlot>,
    batch_slot: Rc<RefCell<Option<Arc<PhotoBatch>>>>,
}

struct PhotoPickerDelegateIvars {
    state: RefCell<Option<PhotoCallbackState>>,
}

impl PhotoPickerDelegateIvars {
    fn is_pending(&self) -> bool {
        self.state.borrow().is_some()
    }

    fn disarm(&self) {
        drop(self.state.borrow_mut().take());
    }

    fn finish_cancelled(&self) {
        let Some(cb) = self.state.borrow_mut().take() else {
            return;
        };
        deliver_now(&cb.slot, cb.id, Ok(DialogAnswer::Handles(None)));
    }
}

extern "C-unwind" fn photo_picker_did_finish_picking(
    this: *mut AnyObject,
    _cmd: Sel,
    picker: *mut AnyObject,
    results: *mut AnyObject,
) {
    // `PHPickerViewController` requires the delegate to dismiss it explicitly.
    if !picker.is_null() {
        // SAFETY: UIKit invokes `picker:didFinishPicking:` on the main thread with the
        // presented `PHPickerViewController *`.
        unsafe {
            let _: () = msg_send![
                picker,
                dismissViewControllerAnimated: YES,
                completion: ptr::null::<AnyObject>()
            ];
        }
    }
    // SAFETY: `this` is a live `RuneIosPhotoPickerDelegate` on UIKit's main thread.
    let Some(ivars) = (unsafe { read_boxed_ivars::<PhotoPickerDelegateIvars>(this) }) else {
        return;
    };
    let Some(cb) = ivars.state.borrow_mut().take() else {
        return;
    };
    // SAFETY: `results` is null or a live `NSArray<PHPickerResult *> *` on the main thread.
    let results =
        unsafe { results.as_ref().and_then(|o| downcast_ref::<NSArray>(o, class!(NSArray))) };
    let count = results.map_or(0, NSArray::count);
    let Some(results) = results.filter(|_| count > 0) else {
        deliver_now(&cb.slot, cb.id, Ok(DialogAnswer::Handles(None)));
        return;
    };
    let batch = PhotoBatch::new(cb.id, Arc::clone(&cb.slot), count);
    *cb.batch_slot.borrow_mut() = Some(Arc::clone(&batch));
    // SAFETY: `results` is a live `NSArray<PHPickerResult *> *` of length `count` on the
    // UIKit main thread.
    unsafe { start_loading_results(results, count, cb.filter, &batch) };
}

extern "C-unwind" fn photo_picker_did_dismiss(
    this: *mut AnyObject,
    _cmd: Sel,
    _controller: *mut AnyObject,
) {
    // SAFETY: `this` is a live `RuneIosPhotoPickerDelegate` on UIKit's main thread.
    if let Some(ivars) = unsafe { read_boxed_ivars::<PhotoPickerDelegateIvars>(this) } {
        ivars.finish_cancelled();
    }
}

fn photo_picker_delegate_class() -> &'static Class {
    static CLASS: OnceLock<&'static Class> = OnceLock::new();
    rune_subclass(&CLASS, c"RuneIosPhotoPickerDelegate", c"NSObject", |builder| {
        add_boxed_ivars_slot(builder);
        // SAFETY: method signatures match `PHPickerViewControllerDelegate`,
        // `UIAdaptivePresentationControllerDelegate`, and `NSObject.dealloc`.
        unsafe {
            add_method!(
                builder,
                sel!(picker:didFinishPicking:),
                c"v@:@@",
                photo_picker_did_finish_picking => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject)
            );
            add_method!(
                builder,
                sel!(presentationControllerDidDismiss:),
                c"v@:@",
                photo_picker_did_dismiss => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject)
            );
            add_method!(
                builder,
                sel!(dealloc),
                c"v@:",
                dealloc_boxed_ivars::<PhotoPickerDelegateIvars> => unsafe extern "C-unwind" fn(*mut AnyObject, Sel)
            );
        }
    })
}

fn new_photo_picker_delegate(state: PhotoCallbackState) -> Option<Retained<AnyObject>> {
    // SAFETY: `photo_picker_delegate_class` registers `IVARS_SLOT` and `dealloc_boxed_ivars`.
    unsafe {
        alloc_init_with_ivars(
            photo_picker_delegate_class(),
            PhotoPickerDelegateIvars {
                state: RefCell::new(Some(state)),
            },
        )
    }
}

fn deliver_now(slot: &Arc<WakeSlot>, id: u64, outcome: DialogOutcome) {
    if let Some(view) = slot.upgrade() {
        // SAFETY: main-thread UIKit callback with a strongly retained live `RuneView`.
        unsafe { deliver_file_dialog_answer(&view, id, outcome, Vec::new()) };
    }
}

/// Starts asynchronous file-representation copies for each `PHPickerResult` in `results`.
///
/// # Safety
/// Must be called on UIKit's main thread with a valid `NSArray<PHPickerResult *> *` of length
/// `count`.
unsafe fn start_loading_results(
    results: &NSArray,
    count: usize,
    filter: PhotoFilter,
    batch: &Arc<PhotoBatch>,
) {
    let ns_image = NSString::from_str("public.image");
    let ns_movie = NSString::from_str("public.movie");
    autoreleasepool(|| {
        for idx in 0..count {
            let Some(result) = results.object_at_index(idx) else {
                continue;
            };
            // SAFETY: `PHPickerResult.itemProvider` returns the asset's autoreleased `NSItemProvider *`.
            let provider_raw: *mut NSItemProvider =
                unsafe { msg_send![result.as_ptr(), itemProvider] };
            // SAFETY: retains the returned `NSItemProvider *` if non-null.
            let Some(provider) = (unsafe { Retained::retain_raw(provider_raw) }) else {
                batch.complete(
                    idx,
                    Err("iOS photo picker result had no item provider".into()),
                );
                continue;
            };
            let suggested = provider.suggested_name().map(|s| s.to_string_utf8());
            let has_image = provider.has_item_conforming_to_type_identifier(&ns_image);
            let has_movie = provider.has_item_conforming_to_type_identifier(&ns_movie);
            let first_registered = provider
                .registered_type_identifiers()
                .object_at_index(0)
                // SAFETY: `registeredTypeIdentifiers` holds `NSString *` entries.
                .and_then(|s| unsafe { read_nsstring_if_kind(&s) });
            let type_id = preferred_photo_type_identifier(
                filter,
                has_image,
                has_movie,
                first_registered.as_deref(),
            );
            let batch_ref = Arc::clone(batch);
            let completion = RcBlock::new(move |url: *mut NSURL, error: *mut NSError| {
                if batch_ref.is_cancelled() {
                    return;
                }
                let loaded = catch_unwind(AssertUnwindSafe(|| {
                    autoreleasepool(|| {
                        // SAFETY: Foundation guarantees `url` and `error` are null or valid
                        // Objective-C objects for the duration of this completion callback.
                        unsafe { copy_provider_result(idx, suggested.as_deref(), url, error) }
                    })
                }))
                .unwrap_or_else(|_| Err("iOS photo picker asset copy panicked".into()));
                batch_ref.complete(idx, loaded);
            });
            let ns_type = NSString::from_str(&type_id);
            // SAFETY: `completion` captures only `Send` state (`Arc<PhotoBatch>`, `usize`,
            // `Option<String>`); Foundation copies `completion` and invokes it on a background
            // queue with the temporary file representation (deleted once `completion` returns).
            let _progress = unsafe { provider.load_file_representation(&ns_type, &completion) };
        }
    });
}

/// Retains a presented `PHPickerViewController`, its weak-referenced delegate, and any in-flight
/// background copy batch until completion or `RuneView` teardown.
pub(super) struct ActivePhotoPicker {
    pub(super) id: u64,
    delegate: Retained<AnyObject>,
    picker: Retained<AnyObject>,
    batch_slot: Rc<RefCell<Option<Arc<PhotoBatch>>>>,
}

impl ActivePhotoPicker {
    /// Whether the picker is still awaiting user selection or finishing background asset copies.
    pub(super) fn is_pending(&self) -> bool {
        // SAFETY: `self.delegate` is a live `RuneIosPhotoPickerDelegate` on the main thread.
        let delegate_pending =
            unsafe { read_boxed_ivars::<PhotoPickerDelegateIvars>(self.delegate.as_ptr()) }
                .is_some_and(PhotoPickerDelegateIvars::is_pending);
        delegate_pending
            || self
                .batch_slot
                .borrow()
                .as_ref()
                .is_some_and(|batch| !batch.is_finished())
    }

    /// Disarms delegate callbacks, cancels any in-flight background copies (removing partial temp
    /// files), and dismisses the sheet if still presented.
    pub(super) fn dismiss_and_cleanup(self) {
        // SAFETY: `self.delegate` is a live `RuneIosPhotoPickerDelegate` on the main thread.
        if let Some(ivars) =
            unsafe { read_boxed_ivars::<PhotoPickerDelegateIvars>(self.delegate.as_ptr()) }
        {
            ivars.disarm();
        }
        let batch = self.batch_slot.borrow_mut().take();
        if let Some(batch) = batch {
            batch.cancel();
        }
        // SAFETY: main-thread UIKit dismissal of a live `PHPickerViewController`.
        unsafe {
            let _: () = msg_send![
                &*self.picker,
                dismissViewControllerAnimated: NO,
                completion: ptr::null::<AnyObject>()
            ];
        }
    }
}

/// Presents a native `PHPickerViewController` over `view`'s topmost view controller.
///
/// # Safety
/// Must be called on the UIKit main thread with a live `RuneView` without holding `RuneView`'s
/// `RefCell` borrow.
pub(super) unsafe fn present_photo_picker(
    view: &AnyObject,
    slot: Arc<WakeSlot>,
    req: IosPhotoPickRequest,
) -> Result<ActivePhotoPicker, DialogOutcome> {
    if !NSThread::is_main_thread() {
        return Err(error_outcome(
            "iOS photo picker must be presented on the main thread",
        ));
    }
    autoreleasepool(|| {
        // SAFETY: verified main thread; `view` is a live `RuneView` (`UIView`).
        let Some(presenter) = (unsafe { presenting_view_controller(view) }) else {
            return Err(error_outcome(
                "no iOS view controller available to present photo picker",
            ));
        };
        // SAFETY: `PHPickerConfiguration`, `PHPickerFilter`, and `PHPickerViewController` are
        // PhotosUI classes available since iOS 14.0 (Rune targets iOS 15.0+). Referencing
        // `PHPICKER_CONFIGURATION_CLASS` ensures Apple's linker keeps `PhotosUI` loaded.
        unsafe {
            let _ = std::hint::black_box(&raw const PHPICKER_CONFIGURATION_CLASS);
            let Some(cfg_cls) = lookup_class(c"PHPickerConfiguration") else {
                return Err(error_outcome("PHPickerConfiguration unavailable"));
            };
            let cfg_alloc: *mut AnyObject = msg_send![cfg_cls, alloc];
            let cfg_raw: *mut AnyObject = msg_send![cfg_alloc, init];
            let Some(config) = Retained::from_retained(cfg_raw) else {
                return Err(error_outcome("PHPickerConfiguration initialization failed"));
            };
            let _: () = msg_send![&*config, setSelectionLimit: req.selection_limit];
            let mode = phpicker_representation_mode(req.representation);
            let _: () = msg_send![&*config, setPreferredAssetRepresentationMode: mode];

            let filter: Option<Retained<AnyObject>> =
                lookup_class(c"PHPickerFilter").and_then(|filter_cls| match req.filter {
                    PhotoFilter::Images => {
                        let raw: *mut AnyObject = msg_send![filter_cls, imagesFilter];
                        Retained::retain_raw(raw)
                    }
                    PhotoFilter::Videos => {
                        let raw: *mut AnyObject = msg_send![filter_cls, videosFilter];
                        Retained::retain_raw(raw)
                    }
                    PhotoFilter::ImagesAndVideos => {
                        let img_raw: *mut AnyObject = msg_send![filter_cls, imagesFilter];
                        let vid_raw: *mut AnyObject = msg_send![filter_cls, videosFilter];
                        let img = Retained::retain_raw(img_raw);
                        let vid = Retained::retain_raw(vid_raw);
                        if let (Some(img), Some(vid)) = (img, vid) {
                            let arr = NSArray::from_ptrs(&[
                                img.as_ptr().cast_const(),
                                vid.as_ptr().cast_const(),
                            ]);
                            let raw: *mut AnyObject =
                                msg_send![filter_cls, anyFilterMatchingSubfilters: arr.as_ptr()];
                            Retained::retain_raw(raw)
                        } else {
                            None
                        }
                    }
                });
            if let Some(filter) = filter {
                let _: () = msg_send![&*config, setFilter: filter.as_ptr()];
            }

            let Some(picker_cls) = lookup_class(c"PHPickerViewController") else {
                return Err(error_outcome("PHPickerViewController unavailable"));
            };
            let picker_alloc: *mut AnyObject = msg_send![picker_cls, alloc];
            let picker_raw: *mut AnyObject =
                msg_send![picker_alloc, initWithConfiguration: config.as_ptr()];
            let Some(picker) = Retained::from_retained(picker_raw) else {
                return Err(error_outcome("PHPickerViewController initialization failed"));
            };

            let batch_slot = Rc::new(RefCell::new(None));
            let Some(delegate) = new_photo_picker_delegate(PhotoCallbackState {
                id: req.id,
                filter: req.filter,
                slot,
                batch_slot: Rc::clone(&batch_slot),
            }) else {
                return Err(error_outcome("PHPickerViewController delegate init failed"));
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
            Ok(ActivePhotoPicker {
                id: req.id,
                delegate,
                picker,
                batch_slot,
            })
        }
    })
}
