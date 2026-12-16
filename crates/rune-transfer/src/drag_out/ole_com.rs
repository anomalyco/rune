//! Slim `#[repr(C)]` Windows COM vtables for OLE drag-out and shell drag-image interop.
//!
//! Pairs with [`rune_core::com::ole`] (`IDataObject`, `IEnumFORMATETC`, `ISequentialStream`,
//! `IStream`) so `rune-transfer` talks directly to OLE and Shell32 over `rune-win32` without
//! depending on the `windows` / `windows-core` proc-macro crates.

#![allow(unsafe_code)]

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::AtomicU32;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use rune_core::com::ole::{IDataObject, IStream};
use rune_core::com::{
    ComInterface, ComPtr, ComServer, Guid, HResult, IUnknown, IUnknownVtbl, ffi_guard_or,
    iunknown_vtbl_for_slot,
};
use rune_win32::Win32::Foundation::{HWND, POINT};
use rune_win32::Win32::System::Ole::DROPEFFECT;
use rune_win32::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
use rune_win32::Win32::UI::Shell::Common::ITEMIDLIST;
use rune_win32::Win32::UI::Shell::{SHCreateDataObject, SHDRAGIMAGE};
use rune_win32::core::BOOL;

/// `CLSID_DragDropHelper` (`{4657278a-411b-11d2-839a-00c04fd918d0}`).
pub(super) const CLSID_DRAG_DROP_HELPER: Guid =
    Guid::from_u128(0x4657278a_411b_11d2_839a_00c04fd918d0);

/// 5-slot `IDropSource` vtable (`IUnknown` + `QueryContinueDrag`, `GiveFeedback`).
#[repr(C)]
#[allow(non_snake_case)]
pub(super) struct IDropSourceVtbl {
    pub base: IUnknownVtbl,
    pub QueryContinueDrag: unsafe extern "system" fn(
        this: *mut c_void,
        fescapepressed: BOOL,
        grfkeystate: MODIFIERKEYS_FLAGS,
    ) -> HResult,
    pub GiveFeedback:
        unsafe extern "system" fn(this: *mut c_void, dweffect: DROPEFFECT) -> HResult,
}

/// Marker type for `IDropSource`.
pub(super) struct IDropSource;

// SAFETY: `IDropSourceVtbl` embeds `IUnknownVtbl` at offset 0 and matches `IID_IDropSource`.
unsafe impl ComInterface for IDropSource {
    type Vtbl = IDropSourceVtbl;
    const IID: Guid = Guid::from_u128(0x00000121_0000_0000_c000_000000000046);
}

/// 5-slot `IDragSourceHelper` vtable (`IUnknown` + `InitializeFromBitmap`, `InitializeFromWindow`).
#[repr(C)]
#[allow(non_snake_case)]
pub(super) struct IDragSourceHelperVtbl {
    pub base: IUnknownVtbl,
    pub InitializeFromBitmap: unsafe extern "system" fn(
        this: *mut c_void,
        pshdi: *const SHDRAGIMAGE,
        pdataobject: *mut c_void,
    ) -> HResult,
    pub InitializeFromWindow: unsafe extern "system" fn(
        this: *mut c_void,
        hwnd: HWND,
        ppt: *const POINT,
        pdataobject: *mut c_void,
    ) -> HResult,
}

/// Marker type for `IDragSourceHelper`.
pub(super) struct IDragSourceHelper;

// SAFETY: `IDragSourceHelperVtbl` embeds `IUnknownVtbl` at offset 0 and matches
// `IID_IDragSourceHelper`.
unsafe impl ComInterface for IDragSourceHelper {
    type Vtbl = IDragSourceHelperVtbl;
    const IID: Guid = Guid::from_u128(0xde5bf786_477a_11d2_839d_00c04fd918d0);
}

/// 6-slot `IDragSourceHelper2` vtable (`IDragSourceHelper` + `SetFlags`).
#[repr(C)]
#[allow(non_snake_case)]
pub(super) struct IDragSourceHelper2Vtbl {
    pub base: IDragSourceHelperVtbl,
    pub SetFlags: unsafe extern "system" fn(this: *mut c_void, dwflags: u32) -> HResult,
}

/// Marker type for `IDragSourceHelper2`.
pub(super) struct IDragSourceHelper2;

// SAFETY: `IDragSourceHelper2Vtbl` embeds `IDragSourceHelperVtbl` (starting with `IUnknownVtbl`)
// at offset 0 and matches `IID_IDragSourceHelper2`.
unsafe impl ComInterface for IDragSourceHelper2 {
    type Vtbl = IDragSourceHelper2Vtbl;
    const IID: Guid = Guid::from_u128(0x83e07d0d_0c5f_4163_bf1a_60b274051e40);
}

/// 8-slot `IDataObjectAsyncCapability` vtable (`IUnknown` + 5 async transfer methods).
#[repr(C)]
#[allow(non_snake_case)]
pub(super) struct IDataObjectAsyncCapabilityVtbl {
    pub base: IUnknownVtbl,
    pub SetAsyncMode: unsafe extern "system" fn(this: *mut c_void, fdoopasync: BOOL) -> HResult,
    pub GetAsyncMode:
        unsafe extern "system" fn(this: *mut c_void, pfisopasync: *mut BOOL) -> HResult,
    pub StartOperation:
        unsafe extern "system" fn(this: *mut c_void, pbcreserved: *mut c_void) -> HResult,
    pub InOperation:
        unsafe extern "system" fn(this: *mut c_void, pfinasyncop: *mut BOOL) -> HResult,
    pub EndOperation: unsafe extern "system" fn(
        this: *mut c_void,
        hresult: HResult,
        pbcreserved: *mut c_void,
        dweffects: u32,
    ) -> HResult,
}

/// Marker type for `IDataObjectAsyncCapability`.
pub(super) struct IDataObjectAsyncCapability;

// SAFETY: `IDataObjectAsyncCapabilityVtbl` embeds `IUnknownVtbl` at offset 0 and matches
// `IID_IDataObjectAsyncCapability`.
unsafe impl ComInterface for IDataObjectAsyncCapability {
    type Vtbl = IDataObjectAsyncCapabilityVtbl;
    const IID: Guid = Guid::from_u128(0x3d8b0590_f691_11d2_8ea9_006097df5bd4);
}

const _: () = {
    const PTR: usize = size_of::<*const c_void>();
    assert!(size_of::<IDropSourceVtbl>() == 5 * PTR);
    assert!(size_of::<IDragSourceHelperVtbl>() == 5 * PTR);
    assert!(size_of::<IDragSourceHelper2Vtbl>() == 6 * PTR);
    assert!(size_of::<IDataObjectAsyncCapabilityVtbl>() == 8 * PTR);
};

/// Runs a COM callback across an `extern "system"` boundary while preserving non-`S_OK` `HRESULT`
/// status codes (such as `S_FALSE`, `DRAGDROP_S_*`, and `DATA_S_SAMEFORMATETC`), returning
/// `on_panic` if the callback unwinds.
#[inline]
pub(super) fn ffi_guard_hr(on_panic: HResult, f: impl FnOnce() -> HResult) -> HResult {
    let mut out = on_panic;
    let guard = ffi_guard_or(HResult::E_UNEXPECTED, || {
        out = f();
        Ok(())
    });
    if guard == HResult::S_OK { out } else { on_panic }
}

/// Calls `SHCreateDataObject` to build a shell-owned `IDataObject` for an optional parent folder
/// PIDL and child PIDL slice.
///
/// # Safety
/// COM/OLE must be initialized on the calling thread. If non-null, `parent` and every pointer in
/// `children` must reference a valid `ITEMIDLIST`.
pub(super) unsafe fn create_shell_data_object(
    parent: *const ITEMIDLIST,
    children: &[*const ITEMIDLIST],
) -> Option<ComPtr<IDataObject>> {
    let count = u32::try_from(children.len()).ok()?;
    let apidl = if children.is_empty() { ptr::null() } else { children.as_ptr() };
    let iid = IDataObject::IID.to_sys();
    let mut out: *mut c_void = ptr::null_mut();
    // SAFETY: Caller guarantees COM/OLE is initialized and `parent`/`apidl` are valid for `count`.
    let hr = HResult(unsafe {
        SHCreateDataObject(parent, count, apidl, ptr::null_mut(), &iid, &mut out)
    });
    hr.ok().ok()?;
    // SAFETY: `SHCreateDataObject` succeeded and transferred one owned `IDataObject` reference.
    unsafe { ComPtr::from_raw(out) }
}

struct StagingState {
    dir: Option<PathBuf>,
    retired_dirs: Vec<PathBuf>,
    open_streams: usize,
    cleanup_pending: bool,
}

/// Shared lifecycle state for a promised-file staging directory and its live `IStream` handles.
///
/// Tracks the active staging path, previously retired paths waiting on deletion retry, active
/// stream count, and deferred-cleanup flag behind a single mutex so `EndOperation` and
/// `PromiseDataObject::drop` never race with stream creation, never delete sibling staged files
/// while another stream is open, never overwrite or lose a retired directory when a newer one is
/// installed, and never leak the directory when the data object is released before its `STGMEDIUM`.
pub(super) struct PromiseStaging {
    state: Mutex<StagingState>,
}

/// RAII guard holding one active stream count against a [`PromiseStaging`] directory.
pub(super) struct StreamLease {
    staging: Arc<PromiseStaging>,
}

impl Drop for StreamLease {
    fn drop(&mut self) {
        self.staging.release_stream();
    }
}

impl PromiseStaging {
    /// Creates an empty staging-directory tracker with no directory and no open streams.
    pub(super) fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(StagingState {
                dir: None,
                retired_dirs: Vec::new(),
                open_streams: 0,
                cleanup_pending: false,
            }),
        })
    }

    /// Increments the active stream count before staging or opening a file, returning a lease that
    /// decrements it on drop and runs any deferred cleanup once the count reaches zero.
    pub(super) fn begin_stream(self: &Arc<Self>) -> StreamLease {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.open_streams =
            state.open_streams.checked_add(1).expect("open promise stream count overflow");
        drop(state);
        StreamLease { staging: Arc::clone(self) }
    }

    /// Returns the existing staging directory, or calls `create` outside the lock and stores the
    /// winning directory (removing or retiring any losing concurrent directory).
    pub(super) fn ensure_dir(
        &self,
        create: impl FnOnce() -> std::io::Result<PathBuf>,
    ) -> std::io::Result<PathBuf> {
        let existing = self.state.lock().unwrap_or_else(|e| e.into_inner()).dir.clone();
        if let Some(dir) = existing {
            return Ok(dir);
        }
        let fresh = create()?;
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = state.dir.as_ref() {
            let winner = existing.clone();
            drop(state);
            self.remove_dirs_or_retire(vec![fresh]);
            return Ok(winner);
        }
        state.dir = Some(fresh.clone());
        Ok(fresh)
    }

    /// Removes the active staging directory and any retired directories outside the lock when no
    /// streams are open; otherwise marks cleanup pending so the final [`StreamLease`] removes them
    /// once all streams close.
    pub(super) fn request_cleanup(&self) {
        let dirs = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if state.open_streams > 0 {
                state.cleanup_pending = true;
                Vec::new()
            } else {
                state.cleanup_pending = false;
                let mut dirs = std::mem::take(&mut state.retired_dirs);
                if let Some(dir) = state.dir.take() {
                    dirs.push(dir);
                }
                dirs
            }
        };
        self.remove_dirs_or_retire(dirs);
    }

    fn release_stream(&self) {
        let dirs = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            state.open_streams = state.open_streams.saturating_sub(1);
            if state.open_streams == 0 {
                let mut dirs = std::mem::take(&mut state.retired_dirs);
                if state.cleanup_pending {
                    state.cleanup_pending = false;
                    if let Some(dir) = state.dir.take() {
                        dirs.push(dir);
                    }
                }
                dirs
            } else {
                Vec::new()
            }
        };
        self.remove_dirs_or_retire(dirs);
    }

    fn remove_dirs_or_retire(&self, dirs: Vec<PathBuf>) {
        if dirs.is_empty() {
            return;
        }
        let mut failed = Vec::new();
        for dir in dirs {
            if let Err(err) = std::fs::remove_dir_all(&dir)
                && err.kind() != std::io::ErrorKind::NotFound
            {
                failed.push(dir);
            }
        }
        if !failed.is_empty() {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            state.retired_dirs.extend(failed);
        }
    }
}

impl Drop for PromiseStaging {
    fn drop(&mut self) {
        let state = self.state.get_mut().unwrap_or_else(|e| e.into_inner());
        if state.open_streams == 0 {
            for dir in state.retired_dirs.drain(..) {
                std::fs::remove_dir_all(&dir).ok();
            }
            if let Some(dir) = state.dir.take() {
                std::fs::remove_dir_all(&dir).ok();
            }
        }
    }
}

/// `IUnknown` `STGMEDIUM::pUnkForRelease` server owning an independent `IStream` reference
/// alongside its [`StreamLease`].
///
/// For `TYMED_ISTREAM`, `ReleaseStgMedium` calls `pstm->Release()` and then
/// `pUnkForRelease->Release()`, so callers must pass a distinct `AddRef`'d `ComPtr<IStream>` here
/// while leaving the original reference in `STGMEDIUM::u.pstm`. `ReleaseStgMedium` releases `pstm`
/// (`2 -> 1`) and then this object, whose fields drop in declaration order so `_stream` closes the
/// OS file handle (`1 -> 0`) strictly before `_lease` decrements `open_streams` and runs any
/// deferred staging-directory removal.
#[repr(C)]
pub(super) struct StreamMediumReleaseCom {
    vtbl: *const IUnknownVtbl,
    refs: AtomicU32,
    _stream: ComPtr<IStream>,
    _lease: StreamLease,
}

const _: () = {
    assert!(core::mem::offset_of!(StreamMediumReleaseCom, vtbl) == 0);
};

// SAFETY: `StreamMediumReleaseCom` is `#[repr(C)]` with its single `IUnknownVtbl` pointer at slot
// 0, allocated via `Box::into_raw` with initial refcount 1. `IUnknown::IID` is answered with the
// canonical slot-0 pointer by `iunknown_vtbl_for_slot`.
unsafe impl ComServer for StreamMediumReleaseCom {
    fn ref_count(&self) -> &AtomicU32 {
        &self.refs
    }

    unsafe fn query_interface(_this: *mut Self, _iid: &Guid) -> Option<*mut c_void> {
        None
    }
}

impl StreamMediumReleaseCom {
    const VTBL: IUnknownVtbl = iunknown_vtbl_for_slot::<Self, 0>();

    /// Allocates an owned `IUnknown` (refcount 1) that releases `stream` before dropping `lease`.
    pub(super) fn create(stream: ComPtr<IStream>, lease: StreamLease) -> ComPtr<IUnknown> {
        let raw = Box::into_raw(Box::new(Self {
            vtbl: &Self::VTBL,
            refs: AtomicU32::new(1),
            _stream: stream,
            _lease: lease,
        }))
        .cast::<c_void>();
        // SAFETY: `raw` is a non-null `StreamMediumReleaseCom` with `IUnknownVtbl` at offset 0
        // and initial refcount 1.
        unsafe { ComPtr::from_raw(raw).unwrap_unchecked() }
    }
}
