//! `UIDragItem` / `NSItemProvider` construction for outgoing iOS `UIDragInteraction` sessions.

#![allow(unsafe_code)]

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr::{self, NonNull};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use rune_objc::foundation::{
    NSData, NSItemProvider, NSItemProviderDataCompletion, NSItemProviderFileCompletion,
    NSItemProviderFileOptions, NSItemProviderRepresentationVisibility, NSProgress, NSString, NSURL,
};
use rune_objc::{
    AnyObject, CGFloat, CGPoint, CGRect, CGSize, NO, RcBlock, Retained, autoreleasepool,
    lookup_class, msg_send, sel,
};

use rune_transfer::drag_out::{DragOutStart, PromisedFile};

use crate::platform::ios::drag_drop::{self, DragOutPlan, UTI_URL, UTI_UTF8_PLAIN_TEXT};
use crate::platform::ios::host::objc::responds_to;

unsafe fn register_data_rep(provider: &NSItemProvider, uti: &str, bytes: Arc<[u8]>) {
    let ns_uti = NSString::from_str(uti);
    let handler = RcBlock::new(
        move |completion: NonNull<NSItemProviderDataCompletion>| -> *mut NSProgress {
            let caught = catch_unwind(AssertUnwindSafe(|| {
                autoreleasepool(|| {
                    let data = NSData::with_bytes(&bytes);
                    // SAFETY: Foundation guarantees `completion` is a valid callable block.
                    unsafe {
                        completion.as_ref().call((data.as_ptr(), ptr::null_mut()));
                    }
                });
            }));
            if caught.is_err() {
                rune_core::eprintln_lossy!("rune: iOS drag data provider panicked");
            }
            ptr::null_mut()
        },
    );
    // SAFETY: `handler` captures only `Send + Sync` `Arc<[u8]>`.
    unsafe {
        provider.register_data_representation(
            &ns_uti,
            NSItemProviderRepresentationVisibility::All,
            &handler,
        );
    }
}

unsafe fn register_promise_rep(
    provider: &NSItemProvider,
    uti: &str,
    promise: PromisedFile,
    cancelled: Arc<AtomicBool>,
) {
    let ns_uti = NSString::from_str(uti);
    let handler = RcBlock::new(
        move |completion: NonNull<NSItemProviderFileCompletion>| -> *mut NSProgress {
            let caught = catch_unwind(AssertUnwindSafe(|| {
                autoreleasepool(|| {
                    if cancelled.load(Ordering::Acquire) {
                        // SAFETY: Foundation guarantees `completion` is a valid callable block.
                        unsafe {
                            completion
                                .as_ref()
                                .call((ptr::null_mut(), NO, ptr::null_mut()));
                        }
                        return;
                    }
                    let fulfilled =
                        rune_transfer::drag_out::promise::create_staging_dir().and_then(|dir| {
                            let dest = dir.join(promise.name());
                            match promise.fulfill_to(&dest) {
                                Ok(()) => Ok(dest),
                                Err(err) => {
                                    drop(std::fs::remove_dir_all(&dir));
                                    Err(err)
                                }
                            }
                        });
                    match fulfilled {
                        Ok(dest) => {
                            let ns_path = NSString::from_str(&dest.to_string_lossy());
                            let url = NSURL::file_url_with_path(&ns_path);
                            let url_ptr = url.as_ref().map_or(ptr::null_mut(), |u| u.as_ptr());
                            // SAFETY: Foundation guarantees `completion` is a valid callable block,
                            // and `url` stays alive across the call when non-null.
                            unsafe {
                                completion
                                    .as_ref()
                                    .call((url_ptr, NO, ptr::null_mut()));
                            }
                        }
                        Err(_) => {
                            // SAFETY: Foundation guarantees `completion` is a valid callable block.
                            unsafe {
                                completion
                                    .as_ref()
                                    .call((ptr::null_mut(), NO, ptr::null_mut()));
                            }
                        }
                    }
                });
            }));
            if caught.is_err() {
                rune_core::eprintln_lossy!("rune: iOS promised file drag provider panicked");
            }
            ptr::null_mut()
        },
    );
    // SAFETY: `handler` captures only `Send` state (`PromisedFile`, `Arc<AtomicBool>`).
    unsafe {
        provider.register_file_representation(
            &ns_uti,
            NSItemProviderFileOptions::empty(),
            NSItemProviderRepresentationVisibility::All,
            &handler,
        );
    }
}

unsafe fn wrap_drag_item(
    provider: &NSItemProvider,
    preview_png: Option<&(Vec<u8>, Option<(f32, f32)>)>,
    bounds: [f32; 4],
) -> Option<Retained<AnyObject>> {
    let cls = lookup_class(c"UIDragItem")?;
    // SAFETY: `UIDragItem.alloc.initWithItemProvider:` returns a +1 owned `UIDragItem`.
    let item: Retained<AnyObject> = unsafe {
        let alloc: *mut AnyObject = msg_send![cls, alloc];
        let raw: *mut AnyObject = msg_send![alloc, initWithItemProvider: provider.as_ptr()];
        Retained::from_retained(raw)?
    };
    if let Some((png_bytes, display_size)) = preview_png {
        let png_arc: Arc<[u8]> = Arc::from(png_bytes.as_slice());
        let fallback_size = (bounds[2].max(1.0), bounds[3].max(1.0));
        let size = display_size.unwrap_or(fallback_size);
        let preview_block = RcBlock::new(move || -> *mut AnyObject {
            catch_unwind(AssertUnwindSafe(|| {
                let (Some(img_cls), Some(iv_cls), Some(preview_cls)) = (
                    lookup_class(c"UIImage"),
                    lookup_class(c"UIImageView"),
                    lookup_class(c"UIDragPreview"),
                ) else {
                    return ptr::null_mut();
                };
                let data = NSData::with_bytes(&png_arc);
                // SAFETY: UIKit invokes `previewProvider` on the main thread; all classes and
                // selectors match `UIImage` / `UIImageView` / `UIDragPreview`.
                unsafe {
                    let img_raw: *mut AnyObject = msg_send![img_cls, imageWithData: data.as_ptr()];
                    let Some(ui_img) = Retained::retain_raw(img_raw) else {
                        return ptr::null_mut();
                    };
                    let frame = CGRect {
                        origin: CGPoint { x: 0.0, y: 0.0 },
                        size: CGSize {
                            width: size.0.max(1.0) as CGFloat,
                            height: size.1.max(1.0) as CGFloat,
                        },
                    };
                    let iv_alloc: *mut AnyObject = msg_send![iv_cls, alloc];
                    let iv_raw: *mut AnyObject = msg_send![iv_alloc, initWithFrame: frame];
                    let Some(iv) = Retained::from_retained(iv_raw) else {
                        return ptr::null_mut();
                    };
                    let () = msg_send![&*iv, setImage: ui_img.as_ptr()];
                    let pv_alloc: *mut AnyObject = msg_send![preview_cls, alloc];
                    let pv_raw: *mut AnyObject = msg_send![pv_alloc, initWithView: iv.as_ptr()];
                    let Some(preview) = Retained::from_retained(pv_raw) else {
                        return ptr::null_mut();
                    };
                    Retained::autorelease(preview)
                }
            }))
            .unwrap_or(ptr::null_mut())
        });
        // SAFETY: `UIDragItem.setPreviewProvider:` copies the block on the main thread.
        unsafe {
            if responds_to(item.as_ptr(), sel!(setPreviewProvider:)) {
                let () = msg_send![&*item, setPreviewProvider: preview_block.as_ptr()];
            }
        }
    }
    Some(item)
}

/// Converts a Rune [`DragOutStart`] and its [`DragOutPlan`] into UIKit `UIDragItem` instances.
///
/// # Safety
/// Must be called on UIKit's main thread.
pub(super) unsafe fn build_drag_items(
    start: &DragOutStart,
    plan: &DragOutPlan,
    cancelled: &Arc<AtomicBool>,
) -> Vec<Retained<AnyObject>> {
    start.item.image_shown(None);
    let mut providers: Vec<Retained<NSItemProvider>> = Vec::new();

    for path in &plan.files {
        let ns_path = NSString::from_str(&path.to_string_lossy());
        let Some(file_url) = NSURL::file_url_with_path(&ns_path) else {
            continue;
        };
        if let Some(provider) = NSItemProvider::with_contents_of_url(Some(&file_url)) {
            providers.push(provider);
        }
    }

    let has_inline_payload = plan.png.is_some()
        || plan.url.is_some()
        || plan.text.is_some()
        || !plan.custom.is_empty();
    if has_inline_payload {
        let primary = match providers.first() {
            Some(p) => p.clone(),
            None => {
                let p = NSItemProvider::new();
                providers.push(p.clone());
                p
            }
        };
        // SAFETY: all representation registrations target `primary` on UIKit's main thread.
        unsafe {
            if let Some((ref url_str, ref title)) = plan.url {
                register_data_rep(&primary, UTI_URL, Arc::from(url_str.as_bytes()));
                if let Some(title) = title {
                    primary.set_suggested_name(Some(&NSString::from_str(title)));
                }
            }
            if let Some(ref png) = plan.png {
                register_data_rep(&primary, drag_drop::UTI_PNG, Arc::clone(png));
            }
            if let Some(ref text) = plan.text {
                register_data_rep(&primary, UTI_UTF8_PLAIN_TEXT, Arc::from(text.as_bytes()));
            }
            for (uti, bytes) in &plan.custom {
                register_data_rep(&primary, uti, Arc::clone(bytes));
            }
        }
    }

    for (promise, (name, uti)) in start.item.promises().iter().zip(&plan.promises) {
        let provider = NSItemProvider::new();
        provider.set_suggested_name(Some(&NSString::from_str(name)));
        // SAFETY: main-thread `NSItemProvider` file-promise registration.
        unsafe {
            register_promise_rep(&provider, uti, promise.clone(), Arc::clone(cancelled));
        }
        providers.push(provider);
    }

    let mut items = Vec::with_capacity(providers.len());
    for (i, provider) in providers.iter().enumerate() {
        let preview = if i == 0 {
            plan.preview_png.as_ref()
        } else {
            None
        };
        // SAFETY: main-thread `UIDragItem` allocation.
        if let Some(item) = unsafe { wrap_drag_item(provider, preview, start.bounds) } {
            items.push(item);
        }
    }
    items
}