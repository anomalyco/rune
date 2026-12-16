//! A COM object that owns a font's bytes, so DirectWrite reads them in place: an in-memory
//! font file reference holds it, and the last release drops the bytes.

#![allow(unsafe_code)]

use std::ffi::c_void;
use std::sync::atomic::AtomicU32;

use rune_core::com::{ComPtr, ComServer, Guid, IUnknown, IUnknownVtbl, iunknown_vtbl_for_slot};

use crate::fonts::blob::FontBlob as Blob;

#[repr(C)]
struct Owner {
    vtable: *const IUnknownVtbl,
    refs: AtomicU32,
    _blob: Blob,
}

// SAFETY: `Owner` is `#[repr(C)]` with its single `IUnknownVtbl` at slot 0, heap-allocated via
// `Box::into_raw` with initial refcount 1. Only `IUnknown::IID` (handled automatically) is offered.
unsafe impl ComServer for Owner {
    fn ref_count(&self) -> &AtomicU32 {
        &self.refs
    }

    unsafe fn query_interface(_this: *mut Self, _iid: &Guid) -> Option<*mut c_void> {
        None
    }
}

static VTABLE: IUnknownVtbl = iunknown_vtbl_for_slot::<Owner, 0>();

/// An `IUnknown` holding `blob` until DirectWrite and Rune both let it go.
pub(super) fn new(blob: Blob) -> ComPtr<IUnknown> {
    let raw = Box::into_raw(Box::new(Owner { vtable: &VTABLE, refs: AtomicU32::new(1), _blob: blob }))
        .cast::<c_void>();
    // SAFETY: `raw` is a non-null `Owner` starting with `IUnknownVtbl` and initial refcount 1.
    unsafe { ComPtr::from_raw(raw).unwrap_unchecked() }
}