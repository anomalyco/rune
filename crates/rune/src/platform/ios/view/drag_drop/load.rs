//! Asynchronous `NSItemProvider` loading for iOS `UIDropInteraction`.

#![allow(unsafe_code)]

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use rune_objc::foundation::{NSArray, NSData, NSError, NSItemProvider, NSString, NSURL};
use rune_objc::{AnyObject, RcBlock, Retained, autoreleasepool, msg_send};

use rune_transfer::drag_out::{DragOperation, DragOperations};

use crate::platform::ios::display_link::WakeSlot;
use crate::platform::ios::drag_drop::{
    self, DropCommit, DropItemKind, DropItemPlan, LoadedDropItem, MAX_DROP_FILE_BYTES,
    MAX_DROP_IMAGE_BYTES, MAX_DROP_ITEMS, MAX_DROP_TOTAL_BYTES, UTI_URL,
};
use crate::platform::main_queue;

use super::super::deliver_ios_drop;

struct BatchState {
    slots: Vec<Option<LoadedDropItem>>,
    remaining: usize,
    delivered: bool,
    temp_dir: Option<PathBuf>,
}

/// Coordinates concurrent background `NSItemProvider` loads for one `UIDropInteraction` drop
/// while enforcing a shared byte budget, preserving item order, and supporting teardown
/// cancellation.
pub(super) struct DropBatch {
    slot: Arc<WakeSlot>,
    at: (f32, f32),
    allowed: DragOperations,
    operation: Option<DragOperation>,
    cancelled: AtomicBool,
    remaining_budget: Mutex<u64>,
    state: Mutex<BatchState>,
}

impl DropBatch {
    fn new(slot: Arc<WakeSlot>, commit: DropCommit, count: usize) -> Arc<Self> {
        let mut slots = Vec::with_capacity(count);
        slots.resize_with(count, || None);
        Arc::new(Self {
            slot,
            at: commit.at,
            allowed: commit.allowed,
            operation: commit.operation,
            cancelled: AtomicBool::new(false),
            remaining_budget: Mutex::new(MAX_DROP_TOTAL_BYTES),
            state: Mutex::new(BatchState {
                slots,
                remaining: count,
                delivered: false,
                temp_dir: None,
            }),
        })
    }

    pub(super) fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire) || !self.slot.is_alive()
    }

    pub(super) fn is_finished(&self) -> bool {
        if self.cancelled.load(Ordering::Acquire) {
            return true;
        }
        let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.delivered
    }

    pub(super) fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
        let stale_dir = {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.delivered = true;
            guard.remaining = 0;
            guard.slots.clear();
            guard.temp_dir.take()
        };
        if let Some(dir) = stale_dir {
            drop(std::fs::remove_dir_all(dir));
        }
    }

    fn ensure_temp_dir(&self) -> std::io::Result<PathBuf> {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(dir) = &guard.temp_dir {
            return Ok(dir.clone());
        }
        let dir = drag_drop::create_drop_temp_dir()?;
        guard.temp_dir = Some(dir.clone());
        Ok(dir)
    }

    fn stage_file(&self, src_path: &Path, file_name: &str) -> std::io::Result<PathBuf> {
        let dir = self.ensure_temp_dir()?;
        let mut budget = self.remaining_budget.lock().unwrap_or_else(|e| e.into_inner());
        drag_drop::stage_dropped_file_capped(
            src_path,
            &dir,
            file_name,
            MAX_DROP_FILE_BYTES,
            &mut budget,
        )
    }

    fn stage_image_bytes(&self, bytes: &[u8], file_name: &str) -> std::io::Result<PathBuf> {
        let dir = self.ensure_temp_dir()?;
        let mut budget = self.remaining_budget.lock().unwrap_or_else(|e| e.into_inner());
        drag_drop::stage_dropped_bytes_capped(
            bytes,
            &dir,
            file_name,
            MAX_DROP_IMAGE_BYTES,
            &mut budget,
        )
    }

    fn decode_url_bytes(&self, bytes: &[u8]) -> Option<String> {
        let mut budget = self.remaining_budget.lock().unwrap_or_else(|e| e.into_inner());
        drag_drop::decode_dropped_url_bytes_capped(bytes, &mut budget)
    }

    fn decode_text_bytes(&self, bytes: &[u8]) -> Option<String> {
        let mut budget = self.remaining_budget.lock().unwrap_or_else(|e| e.into_inner());
        drag_drop::decode_dropped_text_bytes_capped(bytes, &mut budget)
    }

    fn complete(self: &Arc<Self>, index: usize, item: Option<LoadedDropItem>) {
        if self.is_cancelled() {
            return;
        }
        let (slots, temp_dir) = {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if guard.delivered || index >= guard.slots.len() || guard.slots[index].is_some() {
                return;
            }
            guard.slots[index] = item;
            guard.remaining = guard.remaining.saturating_sub(1);
            if guard.remaining > 0 {
                return;
            }
            guard.delivered = true;
            (std::mem::take(&mut guard.slots), guard.temp_dir.clone())
        };
        let assembled = drag_drop::assemble_loaded_drop(slots);
        if assembled.paths.is_empty()
            && let Some(dir) = temp_dir
        {
            drop(std::fs::remove_dir_all(dir));
        }
        if self.is_cancelled() {
            if let Some(dir) = self.state.lock().unwrap_or_else(|e| e.into_inner()).temp_dir.take() {
                drop(std::fs::remove_dir_all(dir));
            }
            return;
        }
        let slot = Arc::clone(&self.slot);
        let at = self.at;
        let allowed = self.allowed;
        let operation = self.operation;
        main_queue::on_main(move || {
            if let Some(view) = slot.upgrade() {
                // SAFETY: running on UIKit's main queue with a strongly retained live `RuneView`.
                unsafe {
                    deliver_ios_drop(&view, assembled.paths, assembled.text, at, allowed, operation);
                }
            }
        });
    }
}

struct ScopeStop<'a> {
    url: &'a NSURL,
    active: bool,
}

impl Drop for ScopeStop<'_> {
    fn drop(&mut self) {
        if self.active {
            // SAFETY: paired 1:1 with `startAccessingSecurityScopedResource` returning `true`.
            unsafe {
                self.url.stop_accessing_security_scoped_resource();
            }
        }
    }
}

/// Copies a provider's ephemeral `NSURL` into `batch`'s scoped temp directory under strict
/// per-file and per-batch byte caps.
unsafe fn copy_provider_file(
    batch: &DropBatch,
    index: usize,
    suggested: Option<&str>,
    fallback_ext: Option<&str>,
    url: *mut NSURL,
    error: *mut NSError,
) -> Option<PathBuf> {
    if !error.is_null() {
        return None;
    }
    // SAFETY: Foundation guarantees `url` is null or a live `NSURL *` during the completion block.
    let url_ref = unsafe { url.as_ref() }?;
    if !url_ref.is_file_url() {
        return None;
    }
    // SAFETY: balanced 1:1 by `ScopeStop::drop`.
    let active = unsafe { url_ref.start_accessing_security_scoped_resource() };
    let _scope = ScopeStop {
        url: url_ref,
        active,
    };
    let path_ns = url_ref.path()?;
    let path_str = path_ns.to_string_utf8();
    if path_str.is_empty() {
        return None;
    }
    let src_path = Path::new(&path_str);
    let url_name = src_path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned());
    let file_name =
        drag_drop::sanitize_drop_file_name(index, suggested, url_name.as_deref(), fallback_ext);
    batch.stage_file(src_path, &file_name).ok()
}

/// Reads an immutable bounded byte slice from a completion callback's `NSData *`.
unsafe fn read_bounded_data<R>(
    data: *mut NSData,
    error: *mut NSError,
    max_bytes: usize,
    f: impl FnOnce(&[u8]) -> Option<R>,
) -> Option<R> {
    if !error.is_null() {
        return None;
    }
    // SAFETY: Foundation guarantees `data` is null or a live, immutable `NSData *` for this
    // completion block invocation.
    let bytes = unsafe {
        let data_ref = data.as_ref()?;
        if data_ref.is_empty() || data_ref.len() > max_bytes {
            return None;
        }
        data_ref.as_bytes()
    };
    f(bytes)
}

/// Starts asynchronous `NSItemProvider` loading for every supported `UIDragItem` in `session`.
///
/// Returns `None` if no supported items were present.
///
/// # Safety
/// Must be called on UIKit's main thread with a live `UIDropSession`.
pub(super) unsafe fn start_drop_batch(
    session: &AnyObject,
    slot: Arc<WakeSlot>,
    commit: DropCommit,
) -> Option<Arc<DropBatch>> {
    // SAFETY: `session` is a live `UIDropSession` on the main thread.
    let items_raw: *mut NSArray = unsafe { msg_send![session, items] };
    // SAFETY: retains the returned `NSArray *` if non-null.
    let items = unsafe { Retained::retain_raw(items_raw) }?;
    let count = items.count().min(MAX_DROP_ITEMS);
    if count == 0 {
        return None;
    }

    let mut work: Vec<(Retained<NSItemProvider>, DropItemPlan)> = Vec::with_capacity(count);
    for idx in 0..count {
        let Some(drag_item) = items.object_at_index(idx) else {
            continue;
        };
        // SAFETY: `UIDragItem.itemProvider` returns its autoreleased `NSItemProvider *`.
        let provider_raw: *mut NSItemProvider =
            unsafe { msg_send![drag_item.as_ptr(), itemProvider] };
        // SAFETY: retains the returned `NSItemProvider *` if non-null.
        let Some(provider) = (unsafe { Retained::retain_raw(provider_raw) }) else {
            continue;
        };
        if let Some(plan) = super::classify_item_provider(&provider) {
            work.push((provider, plan));
        }
    }
    if work.is_empty() {
        return None;
    }

    let batch = DropBatch::new(slot, commit, work.len());
    autoreleasepool(|| {
        for (idx, (provider, plan)) in work.into_iter().enumerate() {
            match plan.kind {
                DropItemKind::File { type_id, ext } => {
                    let batch_ref = Arc::clone(&batch);
                    let suggested = plan.suggested_name;
                    let completion = RcBlock::new(move |url: *mut NSURL, error: *mut NSError| {
                        if batch_ref.is_cancelled() {
                            return;
                        }
                        let loaded = catch_unwind(AssertUnwindSafe(|| {
                            autoreleasepool(|| {
                                // SAFETY: Foundation passes valid or null `url`/`error` pointers.
                                unsafe {
                                    copy_provider_file(
                                        &batch_ref,
                                        idx,
                                        suggested.as_deref(),
                                        ext,
                                        url,
                                        error,
                                    )
                                }
                            })
                        }))
                        .ok()
                        .flatten()
                        .map(LoadedDropItem::File);
                        batch_ref.complete(idx, loaded);
                    });
                    let ns_type = NSString::from_str(&type_id);
                    // SAFETY: `completion` captures only `Send` state; Foundation runs it off-main.
                    let progress = unsafe {
                        provider.load_file_representation(
                            &ns_type,
                            &completion,
                        )
                    };
                    drop(progress);
                }
                DropItemKind::Image { type_id, ext } => {
                    let batch_ref = Arc::clone(&batch);
                    let suggested = plan.suggested_name;
                    let fallback_provider = provider.clone();
                    let fallback_type = type_id.clone();
                    let completion = RcBlock::new(move |url: *mut NSURL, error: *mut NSError| {
                        if batch_ref.is_cancelled() {
                            return;
                        }
                        let file_loaded = catch_unwind(AssertUnwindSafe(|| {
                            autoreleasepool(|| {
                                // SAFETY: Foundation passes valid or null `url`/`error` pointers.
                                unsafe {
                                    copy_provider_file(
                                        &batch_ref,
                                        idx,
                                        suggested.as_deref(),
                                        Some(ext),
                                        url,
                                        error,
                                    )
                                }
                            })
                        }))
                        .ok()
                        .flatten();
                        if let Some(path) = file_loaded {
                            batch_ref.complete(idx, Some(LoadedDropItem::File(path)));
                            return;
                        }
                        let batch_fb = Arc::clone(&batch_ref);
                        let suggested_fb = suggested.clone();
                        let data_completion =
                            RcBlock::new(move |data: *mut NSData, data_err: *mut NSError| {
                                if batch_fb.is_cancelled() {
                                    return;
                                }
                                let loaded = catch_unwind(AssertUnwindSafe(|| {
                                    autoreleasepool(|| {
                                        // SAFETY: Foundation passes valid or null `data`/`data_err`.
                                        unsafe {
                                            read_bounded_data(
                                                data,
                                                data_err,
                                                MAX_DROP_IMAGE_BYTES,
                                                |bytes| {
                                                    let name = drag_drop::sanitize_drop_file_name(
                                                        idx,
                                                        suggested_fb.as_deref(),
                                                        None,
                                                        Some(ext),
                                                    );
                                                    batch_fb
                                                        .stage_image_bytes(bytes, &name)
                                                        .ok()
                                                        .map(LoadedDropItem::File)
                                                },
                                            )
                                        }
                                    })
                                }))
                                .ok()
                                .flatten();
                                batch_fb.complete(idx, loaded);
                            });
                        let ns_fb_type = NSString::from_str(&fallback_type);
                        // SAFETY: `NSItemProvider` is thread-safe and `data_completion` is `Send`.
                        let progress = unsafe {
                            fallback_provider
                                .load_data_representation(
                                    &ns_fb_type,
                                    &data_completion,
                                )
                        };
                        drop(progress);
                    });
                    let ns_type = NSString::from_str(&type_id);
                    // SAFETY: `completion` is copied by Foundation and run off the main thread.
                    let progress = unsafe {
                        provider.load_file_representation(
                            &ns_type,
                            &completion,
                        )
                    };
                    drop(progress);
                }
                DropItemKind::Url => {
                    let batch_ref = Arc::clone(&batch);
                    let completion = RcBlock::new(move |data: *mut NSData, error: *mut NSError| {
                        if batch_ref.is_cancelled() {
                            return;
                        }
                        let loaded = catch_unwind(AssertUnwindSafe(|| {
                            autoreleasepool(|| {
                                // SAFETY: Foundation passes valid or null `data`/`error` pointers.
                                unsafe {
                                    read_bounded_data(
                                        data,
                                        error,
                                        rune_transfer::clipboard::uri_list::MAX_URL_BYTES,
                                        |bytes| {
                                            batch_ref
                                                .decode_url_bytes(bytes)
                                                .map(LoadedDropItem::Text)
                                        },
                                    )
                                }
                            })
                        }))
                        .ok()
                        .flatten();
                        batch_ref.complete(idx, loaded);
                    });
                    let ns_type = NSString::from_str(UTI_URL);
                    // SAFETY: `completion` captures only `Send` state.
                    let progress = unsafe {
                        provider.load_data_representation(
                            &ns_type,
                            &completion,
                        )
                    };
                    drop(progress);
                }
                DropItemKind::Text { type_id } => {
                    let batch_ref = Arc::clone(&batch);
                    let completion = RcBlock::new(move |data: *mut NSData, error: *mut NSError| {
                        if batch_ref.is_cancelled() {
                            return;
                        }
                        let loaded = catch_unwind(AssertUnwindSafe(|| {
                            autoreleasepool(|| {
                                // SAFETY: Foundation passes valid or null `data`/`error` pointers.
                                unsafe {
                                    read_bounded_data(
                                        data,
                                        error,
                                        drag_drop::MAX_DROP_TEXT_BYTES,
                                        |bytes| {
                                            batch_ref
                                                .decode_text_bytes(bytes)
                                                .map(LoadedDropItem::Text)
                                        },
                                    )
                                }
                            })
                        }))
                        .ok()
                        .flatten();
                        batch_ref.complete(idx, loaded);
                    });
                    let ns_type = NSString::from_str(&type_id);
                    // SAFETY: `completion` captures only `Send` state.
                    let progress = unsafe {
                        provider.load_data_representation(
                            &ns_type,
                            &completion,
                        )
                    };
                    drop(progress);
                }
            }
        }
    });
    Some(batch)
}