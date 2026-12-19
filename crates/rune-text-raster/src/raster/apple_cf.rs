//! Zero-copy `CFData` bridge keeping a `FontBlob` alive behind CoreFoundation's deallocator.

#![allow(unsafe_code)]

use std::ffi::c_void;
use std::sync::Arc;

use rune_objc::cf::CFAllocator;
use rune_objc::{CFAllocatorContext, CFData, CFIndex, CfRef};

use crate::fonts::blob::FontBlob as Blob;

/// Takes a count on the `Arc<Blob>` behind `info` for the allocator being made.
unsafe extern "C-unwind" fn retain_blob(info: *const c_void) -> *const c_void {
    // SAFETY: `info` is the pointer `Arc::into_raw` gave `font_data`, whose count is still
    // held while Core Foundation makes the allocator.
    unsafe { Arc::increment_strong_count(info.cast::<Blob>()) };
    info
}

/// Gives back the allocator's count on the `Arc<Blob>` behind `info`.
unsafe extern "C-unwind" fn release_blob(info: *const c_void) {
    // SAFETY: `info` is the pointer `retain_blob` took a count on for this allocator, and an
    // allocator releases its context once, when it is destroyed.
    unsafe { Arc::decrement_strong_count(info.cast::<Blob>()) };
}

/// Frees nothing: the bytes belong to the blob, which goes when the allocator does.
unsafe extern "C-unwind" fn leave_bytes(_bytes: *mut c_void, _info: *mut c_void) {}

/// `blob`'s bytes as a `CFData` that points at them where they are.
pub(super) fn font_data(blob: &Blob) -> Option<CfRef<CFData>> {
    let bytes: &[u8] = blob.as_ref();
    let length = CFIndex::try_from(bytes.len())
        .ok()
        .filter(|&length| length > 0)?;
    let info = Arc::into_raw(Arc::new(blob.clone()));
    let mut context = CFAllocatorContext {
        version: 0,
        info: info.cast_mut().cast(),
        retain: Some(retain_blob),
        release: Some(release_blob),
        copyDescription: None,
        allocate: None,
        reallocate: None,
        deallocate: Some(leave_bytes),
        preferredSize: None,
    };
    // SAFETY: the `CFData` points into `blob`'s bytes without copying them, so they must
    // outlive it. The deallocator given to it is an allocator whose context owns a clone of
    // the blob: Core Foundation takes a count on that clone when it makes the allocator
    // (`retain_blob`) and gives it back when the allocator is destroyed (`release_blob`), and
    // the `CFData` holds the allocator until it has let go of the bytes. A blob's bytes
    // neither move nor change while a clone of it lives, so they outlive the `CFData`,
    // whoever keeps it and on whichever thread it is released (a `Blob` is `Send` and
    // `Sync`). The count `Arc::into_raw` took is given back here, whether or not the
    // allocator was made; `context` is read during the call only.
    unsafe {
        let deallocator = CFAllocator::create(None, &mut context);
        drop(Arc::from_raw(info));
        let deallocator = deallocator?;
        CFData::from_bytes_no_copy(None, bytes.as_ptr(), length, Some(&deallocator))
    }
}
