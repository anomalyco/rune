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
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use block2::{Block, RcBlock};
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{AnyObject, Bool, NSObject};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, class, define_class, msg_send};
use objc2_foundation::{NSArray, NSString, NSURL};

use crate::file_dialog::{DialogAnswer, DialogOutcome, FileDialogError, FileHandle, PhotoFilter};
use crate::platform::main_queue;

use super::display_link::WakeSlot;
use super::files::presenting_view_controller;
use super::picker::{
    IosPhotoPickRequest, copy_to_temp_photo_handle, error_outcome, phpicker_representation_mode,
    preferred_photo_type_identifier, resolve_photo_file_name,
};
use super::view::deliver_file_dialog_answer;

#[link(name = "PhotosUI", kind = "framework")]
unsafe extern "C" {}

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
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.delivered = true;
        // Release any already-copied temporary files immediately.
        guard.slots.clear();
        guard.remaining = 0;
    }

    fn complete(self: &Arc<Self>, index: usize, item: Result<FileHandle, String>) {
        if self.is_cancelled() {
            drop(item);
            return;
        }
        let outcome = {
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
            let slots = std::mem::take(&mut guard.slots);
            finalize_slots(slots)
        };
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
            // SAFETY: balanced 1:1 with `startAccessingSecurityScopedResource` returning `YES`.
            unsafe {
                let _: () = msg_send![self.url, stopAccessingSecurityScopedResource];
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
    error: *mut AnyObject,
) -> Result<FileHandle, String> {
    if !error.is_null() {
        // SAFETY: `error` is a non-null `NSError *` valid for this callback invocation.
        let desc: Option<Retained<NSString>> = unsafe { msg_send![error, localizedDescription] };
        let msg = desc
            .map(|s| s.to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "iOS failed to load the selected photo".into());
        return Err(msg);
    }
    // SAFETY: `url` is null or a valid `NSURL *` for the duration of this completion callback.
    let Some(url_ref) = (unsafe { url.as_ref() }) else {
        return Err("iOS photo picker returned no file URL".into());
    };
    if !url_ref.isFileURL() {
        return Err("iOS photo picker returned a non-file URL".into());
    }
    // SAFETY: `startAccessingSecurityScopedResource` is safe on any file URL and returns `NO` when
    // no security scope is required.
    let active: Bool = unsafe { msg_send![url_ref, startAccessingSecurityScopedResource] };
    let _scope = ScopeStop {
        url: url_ref,
        active: active.as_bool(),
    };
    let Some(path_ns) = url_ref.path() else {
        return Err("iOS photo picker returned a URL with no filesystem path".into());
    };
    let path_str = path_ns.to_string();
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

#[derive(Default)]
struct PhotoPickerDelegateIvars {
    state: RefCell<Option<PhotoCallbackState>>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "RuneIosPhotoPickerDelegate"]
    #[ivars = PhotoPickerDelegateIvars]
    struct PhotoPickerDelegate;

    impl PhotoPickerDelegate {
        #[unsafe(method(picker:didFinishPicking:))]
        fn did_finish_picking(&self, picker: *mut AnyObject, results: *mut AnyObject) {
            // `PHPickerViewController` requires the delegate to dismiss it explicitly.
            if !picker.is_null() {
                // SAFETY: UIKit invokes `picker:didFinishPicking:` on the main thread with the
                // presented `PHPickerViewController *`.
                unsafe {
                    let _: () = msg_send![
                        picker,
                        dismissViewControllerAnimated: Bool::YES,
                        completion: None::<&Block<dyn Fn()>>
                    ];
                }
            }
            let Some(cb) = self.ivars().state.borrow_mut().take() else {
                return;
            };
            let count: usize = if results.is_null() {
                0
            } else {
                // SAFETY: `results` is a non-null `NSArray<PHPickerResult *> *` on the main thread.
                unsafe { msg_send![results, count] }
            };
            if count == 0 {
                deliver_now(&cb.slot, cb.id, Ok(DialogAnswer::Handles(None)));
                return;
            }
            let batch = PhotoBatch::new(cb.id, Arc::clone(&cb.slot), count);
            *cb.batch_slot.borrow_mut() = Some(Arc::clone(&batch));
            // SAFETY: `results` is a non-null `NSArray<PHPickerResult *> *` of length `count` on
            // the UIKit main thread.
            unsafe { start_loading_results(results, count, cb.filter, &batch) };
        }

        #[unsafe(method(presentationControllerDidDismiss:))]
        fn presentation_did_dismiss(&self, _controller: *mut AnyObject) {
            self.finish_cancelled();
        }
    }
);

impl PhotoPickerDelegate {
    fn new(mtm: MainThreadMarker, state: PhotoCallbackState) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(PhotoPickerDelegateIvars {
            state: RefCell::new(Some(state)),
        });
        // SAFETY: `NSObject`'s `init` initializes a freshly allocated instance on the main thread.
        unsafe { msg_send![super(this), init] }
    }

    fn is_pending(&self) -> bool {
        self.ivars().state.borrow().is_some()
    }

    fn disarm(&self) {
        drop(self.ivars().state.borrow_mut().take());
    }

    fn finish_cancelled(&self) {
        let Some(cb) = self.ivars().state.borrow_mut().take() else {
            return;
        };
        deliver_now(&cb.slot, cb.id, Ok(DialogAnswer::Handles(None)));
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
    results: *mut AnyObject,
    count: usize,
    filter: PhotoFilter,
    batch: &Arc<PhotoBatch>,
) {
    let ns_image = NSString::from_str("public.image");
    let ns_movie = NSString::from_str("public.movie");
    autoreleasepool(|_| {
        for idx in 0..count {
            // SAFETY: `idx < count` on the live `NSArray<PHPickerResult *> *`.
            let result: *mut AnyObject = unsafe { msg_send![results, objectAtIndex: idx] };
            if result.is_null() {
                batch.complete(idx, Err("iOS photo picker returned a null result".into()));
                continue;
            }
            // SAFETY: `PHPickerResult.itemProvider` returns the asset's `NSItemProvider *`.
            let provider: *mut AnyObject = unsafe { msg_send![result, itemProvider] };
            if provider.is_null() {
                batch.complete(
                    idx,
                    Err("iOS photo picker result had no item provider".into()),
                );
                continue;
            }
            // SAFETY: standard `NSItemProvider` metadata queries on the main thread.
            let (suggested, type_id) = unsafe {
                let suggested: Option<Retained<NSString>> = msg_send![provider, suggestedName];
                let has_image: Bool =
                    msg_send![provider, hasItemConformingToTypeIdentifier: &*ns_image];
                let has_movie: Bool =
                    msg_send![provider, hasItemConformingToTypeIdentifier: &*ns_movie];
                let reg: *mut AnyObject = msg_send![provider, registeredTypeIdentifiers];
                let first_registered = if reg.is_null() {
                    None
                } else {
                    let reg_count: usize = msg_send![reg, count];
                    if reg_count == 0 {
                        None
                    } else {
                        let first: *mut NSString = msg_send![reg, objectAtIndex: 0usize];
                        first.as_ref().map(ToString::to_string)
                    }
                };
                let type_id = preferred_photo_type_identifier(
                    filter,
                    has_image.as_bool(),
                    has_movie.as_bool(),
                    first_registered.as_deref(),
                );
                (suggested.map(|s| s.to_string()), type_id)
            };
            let batch_ref = Arc::clone(batch);
            let completion = RcBlock::new(move |url: *mut NSURL, error: *mut AnyObject| {
                if batch_ref.is_cancelled() {
                    return;
                }
                let loaded = catch_unwind(AssertUnwindSafe(|| {
                    autoreleasepool(|_| {
                        // SAFETY: Foundation guarantees `url` and `error` are null or valid
                        // Objective-C objects for the duration of this completion callback.
                        unsafe { copy_provider_result(idx, suggested.as_deref(), url, error) }
                    })
                }))
                .unwrap_or_else(|_| Err("iOS photo picker asset copy panicked".into()));
                batch_ref.complete(idx, loaded);
            });
            let ns_type = NSString::from_str(&type_id);
            // SAFETY: Foundation copies `completion` and invokes it on a background queue with
            // the temporary file representation (deleted once `completion` returns).
            let _progress: *mut AnyObject = unsafe {
                msg_send![
                    provider,
                    loadFileRepresentationForTypeIdentifier: &*ns_type,
                    completionHandler: &*completion
                ]
            };
        }
    });
}

/// Retains a presented `PHPickerViewController`, its weak-referenced delegate, and any in-flight
/// background copy batch until completion or `RuneView` teardown.
pub(super) struct ActivePhotoPicker {
    pub(super) id: u64,
    delegate: Retained<PhotoPickerDelegate>,
    picker: Retained<AnyObject>,
    batch_slot: Rc<RefCell<Option<Arc<PhotoBatch>>>>,
}

impl ActivePhotoPicker {
    /// Whether the picker is still awaiting user selection or finishing background asset copies.
    pub(super) fn is_pending(&self) -> bool {
        self.delegate.is_pending()
            || self
                .batch_slot
                .borrow()
                .as_ref()
                .is_some_and(|batch| !batch.is_finished())
    }

    /// Disarms delegate callbacks, cancels any in-flight background copies (removing partial temp
    /// files), and dismisses the sheet if still presented.
    pub(super) fn dismiss_and_cleanup(self) {
        self.delegate.disarm();
        if let Some(batch) = self.batch_slot.borrow_mut().take() {
            batch.cancel();
        }
        // SAFETY: main-thread UIKit dismissal of a live `PHPickerViewController`.
        unsafe {
            let _: () = msg_send![
                &*self.picker,
                dismissViewControllerAnimated: Bool::NO,
                completion: None::<&Block<dyn Fn()>>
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
    let Some(mtm) = MainThreadMarker::new() else {
        return Err(error_outcome(
            "iOS photo picker must be presented on the main thread",
        ));
    };
    autoreleasepool(|_| {
        // SAFETY: verified main thread; `view` is a live `RuneView` (`UIView`).
        let Some(presenter) = (unsafe { presenting_view_controller(view) }) else {
            return Err(error_outcome(
                "no iOS view controller available to present photo picker",
            ));
        };
        // SAFETY: `PHPickerConfiguration`, `PHPickerFilter`, and `PHPickerViewController` are
        // PhotosUI classes available since iOS 14.0 (Rune targets iOS 15.0+). Referencing them via
        // `class!` ensures Apple's linker preserves the `PhotosUI` framework load command.
        unsafe {
            let cfg_alloc: *mut AnyObject = msg_send![class!(PHPickerConfiguration), alloc];
            let cfg_raw: *mut AnyObject = msg_send![cfg_alloc, init];
            let Some(config) = Retained::from_raw(cfg_raw) else {
                return Err(error_outcome("PHPickerConfiguration initialization failed"));
            };
            let _: () = msg_send![&*config, setSelectionLimit: req.selection_limit];
            let mode = phpicker_representation_mode(req.representation);
            let _: () = msg_send![&*config, setPreferredAssetRepresentationMode: mode];

            let filter_cls = class!(PHPickerFilter);
            let filter: Option<Retained<AnyObject>> = match req.filter {
                PhotoFilter::Images => msg_send![filter_cls, imagesFilter],
                PhotoFilter::Videos => msg_send![filter_cls, videosFilter],
                PhotoFilter::ImagesAndVideos => {
                    let img: Option<Retained<AnyObject>> = msg_send![filter_cls, imagesFilter];
                    let vid: Option<Retained<AnyObject>> = msg_send![filter_cls, videosFilter];
                    if let (Some(img), Some(vid)) = (img, vid) {
                        let arr = NSArray::from_retained_slice(&[img, vid]);
                        msg_send![filter_cls, anyFilterMatchingSubfilters: &*arr]
                    } else {
                        None
                    }
                }
            };
            if let Some(filter) = filter {
                let _: () = msg_send![&*config, setFilter: &*filter];
            }

            let picker_alloc: *mut AnyObject = msg_send![class!(PHPickerViewController), alloc];
            let picker_raw: *mut AnyObject =
                msg_send![picker_alloc, initWithConfiguration: &*config];
            let Some(picker) = Retained::from_raw(picker_raw) else {
                return Err(error_outcome("PHPickerViewController initialization failed"));
            };

            let batch_slot = Rc::new(RefCell::new(None));
            let delegate = PhotoPickerDelegate::new(
                mtm,
                PhotoCallbackState {
                    id: req.id,
                    filter: req.filter,
                    slot,
                    batch_slot: Rc::clone(&batch_slot),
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
                completion: None::<&Block<dyn Fn()>>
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
