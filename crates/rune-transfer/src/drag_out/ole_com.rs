//! Slim `#[repr(C)]` Windows COM vtables for OLE drag-out and shell drag-image interop.
//!
//! Pairs with [`rune_core::com::ole`] (`IDataObject`, `IEnumFORMATETC`, `ISequentialStream`,
//! `IStream`) so `rune-transfer` talks directly to OLE and Shell32 over `windows-sys` without
//! depending on the `windows` / `windows-core` proc-macro crates.

#![allow(unsafe_code)]

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use rune_core::com::ole::IDataObject;
use rune_core::com::{ComInterface, ComPtr, Guid, HResult, IUnknownVtbl, ffi_guard_or};
use windows_sys::Win32::Foundation::{HWND, POINT};
use windows_sys::Win32::System::Ole::DROPEFFECT;
use windows_sys::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
use windows_sys::Win32::UI::Shell::Common::ITEMIDLIST;
use windows_sys::Win32::UI::Shell::{SHCreateDataObject, SHDRAGIMAGE};
use windows_sys::core::BOOL;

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
