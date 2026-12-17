//! Shared first-party Windows COM and WinRT helpers and vtable definitions for `crates/rune`.
//!
//! Built directly on `rune_core::com` and `rune-win32` with zero `windows` / `windows-core` /
//! `windows-implement` dependencies.

#![allow(
    unsafe_code,
    dead_code,
    clippy::missing_safety_doc,
    clippy::undocumented_unsafe_blocks
)]

#[cfg(feature = "windows-system-material")]
#[doc(hidden)] pub mod composition;
#[cfg(feature = "windows-system-material")]
#[doc(hidden)] pub mod d2d_effect;
#[doc(hidden)] pub mod dmanip;
#[doc(hidden)] pub mod shell;
#[doc(hidden)] pub mod ui_settings;

use core::ffi::c_void;
use core::marker::PhantomData;
use core::mem::{offset_of, size_of};
use core::ptr;
use core::sync::atomic::{AtomicPtr, AtomicU32, Ordering};
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;

use rune_core::com::winrt::TypedEventHandlerVtbl;
use rune_core::com::{
    ComInterface, ComPtr, ComResult, ComServer, Guid, HResult, IUnknown, IUnknownVtbl,
    base_from_slot, ffi_guard, iunknown_vtbl_for_slot,
};
use rune_win32::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, COINIT_MULTITHREADED,
    CoCreateFreeThreadedMarshaler, CoInitializeEx, CoTaskMemFree, CoUninitialize, STGMEDIUM,
};
use rune_win32::Win32::System::Ole::ReleaseStgMedium;
use rune_win32::core::{PCWSTR, PWSTR};

/// `IAgileObject` marker IID signaling STA/MTA free-threaded agility.
#[doc(hidden)] pub const IID_IAGILE_OBJECT: Guid =
    Guid::from_u128(0x94ea2b94_e9cc_49e0_c0ff_ee64ca8f5b90);
/// `IMarshal` IID delegated to the lazily aggregated free-threaded marshaler.
#[doc(hidden)] pub const IID_IMARSHAL: Guid = Guid::from_u128(0x00000003_0000_0000_c000_000000000046);

/// `Windows.UI.Color` (`#[repr(C)]` 4-byte ARGB value type).
#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct WinColor {
    #[doc(hidden)] pub a: u8,
    #[doc(hidden)] pub r: u8,
    #[doc(hidden)] pub g: u8,
    #[doc(hidden)] pub b: u8,
}

const _: () = {
    assert!(size_of::<WinColor>() == 4);
    assert!(offset_of!(WinColor, a) == 0);
    assert!(offset_of!(WinColor, r) == 1);
    assert!(offset_of!(WinColor, g) == 2);
    assert!(offset_of!(WinColor, b) == 3);
};

/// Thread-bound `!Send + !Sync` RAII guard for `CoInitializeEx` / `CoUninitialize`.
///
/// - `S_OK | S_FALSE`: proceeds and balances with `CoUninitialize` on drop.
/// - `RPC_E_CHANGED_MODE`: proceeds without calling `CoUninitialize` on drop.
/// - Any other error: returns `Err(hr)`.
#[doc(hidden)] pub struct ComGuard {
    needs_uninit: bool,
    _not_send_sync: PhantomData<*const ()>,
}

impl ComGuard {
    fn enter(flags: i32) -> ComResult<Self> {
        // SAFETY: `CoInitializeEx` initializes COM on the calling thread; balanced in `Drop`
        // strictly when `hr.is_ok()` (`S_OK` or `S_FALSE`).
        let hr = HResult(unsafe { CoInitializeEx(ptr::null(), flags as u32) });
        if hr.is_ok() {
            Ok(Self { needs_uninit: true, _not_send_sync: PhantomData })
        } else if hr == HResult::RPC_E_CHANGED_MODE {
            Ok(Self { needs_uninit: false, _not_send_sync: PhantomData })
        } else {
            Err(hr)
        }
    }

    #[doc(hidden)] pub fn enter_sta() -> ComResult<Self> {
        Self::enter(COINIT_APARTMENTTHREADED)
    }

    #[doc(hidden)] pub fn enter_sta_no_dde() -> ComResult<Self> {
        Self::enter(COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE)
    }

    #[doc(hidden)] pub fn enter_mta() -> ComResult<Self> {
        Self::enter(COINIT_MULTITHREADED)
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.needs_uninit {
            // SAFETY: `ComGuard` is `!Send + !Sync`, so `CoUninitialize` runs on the exact thread
            // whose `CoInitializeEx` returned `S_OK` or `S_FALSE`.
            unsafe { CoUninitialize() };
        }
    }
}

/// Owning RAII wrapper for a `PWSTR` allocated by the COM task allocator (`CoTaskMemFree`).
#[doc(hidden)] pub struct CoTaskMemWide(PWSTR);

impl CoTaskMemWide {
    /// # Safety
    /// If non-null, `raw` must be a `CoTaskMemAlloc`-allocated NUL-terminated UTF-16 string owned
    /// exclusively by this guard.
    #[doc(hidden)] pub unsafe fn from_raw(raw: PWSTR) -> Self {
        Self(raw)
    }

    #[doc(hidden)] pub fn as_wide(&self) -> &[u16] {
        // SAFETY: `self.0` is valid and NUL-terminated for `&self` when non-null.
        unsafe { wide_from_raw(self.0) }
    }

    #[doc(hidden)] pub fn to_os_string(&self) -> OsString {
        OsString::from_wide(self.as_wide())
    }
}

impl Drop for CoTaskMemWide {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` is an owned COM task-allocator pointer.
            unsafe { CoTaskMemFree(self.0.cast()) };
        }
    }
}

/// Owning RAII wrapper for an OLE `STGMEDIUM` (`ReleaseStgMedium` on drop).
#[doc(hidden)] pub struct OleMediumGuard(#[doc(hidden)] pub STGMEDIUM);

impl Drop for OleMediumGuard {
    fn drop(&mut self) {
        // SAFETY: `self.0` was populated by `IDataObject::GetData` and is released once here.
        unsafe { ReleaseStgMedium(&mut self.0) };
    }
}

/// Reads a registry value as `u32`, accepting `REG_DWORD` and 8-byte `REG_QWORD` values that fit
/// losslessly in `u32` (matching `windows-registry`'s `Key::get_u32`).
#[doc(hidden)] pub fn read_u32_lossless(key: &rune_core::win_reg::RegKey, name: &str) -> Option<u32> {
    if let Ok(v) = key.get_u32(name) {
        return Some(v);
    }
    let val = key.get_value(name).ok()?;
    if val.ty() == rune_win32::Win32::System::Registry::REG_QWORD {
        let bytes: [u8; 8] = val.as_bytes().try_into().ok()?;
        return u32::try_from(u64::from_le_bytes(bytes)).ok();
    }
    None
}

/// # Safety
/// If non-null, `ptr` must point to a NUL-terminated UTF-16 string readable for `'a`.
#[doc(hidden)] pub unsafe fn wide_from_raw<'a>(ptr: PCWSTR) -> &'a [u16] {
    if ptr.is_null() {
        return &[];
    }
    let mut len = 0usize;
    // SAFETY: Caller guarantees `ptr` is NUL-terminated UTF-16.
    unsafe {
        while *ptr.add(len) != 0 {
            len += 1;
        }
        core::slice::from_raw_parts(ptr, len)
    }
}

/// Checks `hr.is_ok()` and adopts `raw` as an owned `ComPtr<I>`, returning `E_POINTER` on null.
///
/// # Safety
/// When `hr.is_ok()` and `raw` is non-null, `raw` must be a freshly owned COM pointer matching `I`.
#[inline]
#[doc(hidden)] pub unsafe fn take_out_ptr<I: ComInterface>(
    hr: HResult,
    raw: *mut c_void,
) -> ComResult<ComPtr<I>> {
    hr.ok()?;
    // SAFETY: Caller guarantees `raw` is an owned `I` pointer on success.
    unsafe { ComPtr::from_raw(raw) }.ok_or(HResult::E_POINTER)
}

// ── Agile FTM-backed WinRT TypedEventHandler ──────────────────────────────────────────────────────

unsafe trait AgileComServer: ComServer {
    fn ftm_slot(&self) -> &AtomicPtr<c_void>;
}

fn drop_ftm(ftm: &mut AtomicPtr<c_void>, refs: &AtomicU32) {
    let raw = *ftm.get_mut();
    if !raw.is_null() {
        *ftm.get_mut() = ptr::null_mut();
        // Stabilize `refs` above 1 so a re-entrant AddRef/Release from the FTM cannot double-free.
        refs.store(1 << 30, Ordering::Relaxed);
        // SAFETY: `raw` is the owned non-delegating `IUnknown` returned by `CoCreateFreeThreadedMarshaler`.
        unsafe {
            let unk = &*(*raw.cast::<*const IUnknownVtbl>());
            (unk.Release)(raw);
        }
    }
}

unsafe fn query_ftm(
    outer: *mut c_void,
    slot: &AtomicPtr<c_void>,
    riid: *const Guid,
    ppv: *mut *mut c_void,
) -> HResult {
    let mut ftm = slot.load(Ordering::Acquire);
    if ftm.is_null() {
        let mut created = ptr::null_mut();
        // SAFETY: `outer` is the live canonical slot-0 controlling `IUnknown`.
        let hr = HResult(unsafe { CoCreateFreeThreadedMarshaler(outer, &mut created) });
        if hr.is_err() {
            return hr;
        }
        if created.is_null() {
            return HResult::E_OUTOFMEMORY;
        }
        match slot.compare_exchange(ptr::null_mut(), created, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => ftm = created,
            Err(existing) => {
                // SAFETY: `created` lost the race and is uniquely owned here.
                unsafe {
                    let unk = &*(*created.cast::<*const IUnknownVtbl>());
                    (unk.Release)(created);
                }
                ftm = existing;
            }
        }
    }
    // SAFETY: `ftm` is the cached non-delegating FTM `IUnknown`; its QI delegates `AddRef` to `outer` once.
    unsafe {
        let unk = &*(*ftm.cast::<*const IUnknownVtbl>());
        (unk.QueryInterface)(ftm, riid, ppv)
    }
}

const fn agile_iunknown_vtbl<T: AgileComServer>() -> IUnknownVtbl {
    let base_vtbl = iunknown_vtbl_for_slot::<T, 0>();
    unsafe extern "system" fn qi<T: AgileComServer>(
        this: *mut c_void,
        riid: *const Guid,
        ppv: *mut *mut c_void,
    ) -> HResult {
        if ppv.is_null() {
            return HResult::E_POINTER;
        }
        // SAFETY: `riid` is non-null before read; `ppv` is zeroed before delegating.
        if !this.is_null() && !riid.is_null() && unsafe { *riid } == IID_IMARSHAL {
            unsafe { ppv.write(ptr::null_mut()) };
            return ffi_guard(|| {
                let base = unsafe { base_from_slot::<T, 0>(this) };
                let slot = unsafe { (*base).ftm_slot() };
                unsafe { query_ftm(base.cast(), slot, riid, ppv) }.ok()
            });
        }
        // SAFETY: Delegates `IUnknown`, `IAgileObject`, server IIDs, and null checks.
        unsafe { (iunknown_vtbl_for_slot::<T, 0>().QueryInterface)(this, riid, ppv) }
    }
    IUnknownVtbl { QueryInterface: qi::<T>, ..base_vtbl }
}

/// Agile 4-slot WinRT `TypedEventHandler` delegate supporting both `IAgileObject` and lazy
/// `CoCreateFreeThreadedMarshaler` `IMarshal`.
#[repr(C)]
#[doc(hidden)] pub struct AgileTypedEventHandler<F> {
    vtbl: *const TypedEventHandlerVtbl,
    refs: AtomicU32,
    ftm: AtomicPtr<c_void>,
    handler_iid: Guid,
    f: F,
}

impl<F> Drop for AgileTypedEventHandler<F> {
    fn drop(&mut self) {
        drop_ftm(&mut self.ftm, &self.refs);
    }
}

// SAFETY: `#[repr(C)]` with slot-0 vtable pointer, heap-allocated with refcount 1.
unsafe impl<F: Fn(*mut c_void, *mut c_void) -> ComResult<()> + Send + Sync + 'static> ComServer
    for AgileTypedEventHandler<F>
{
    fn ref_count(&self) -> &AtomicU32 {
        &self.refs
    }
    unsafe fn query_interface(this: *mut Self, iid: &Guid) -> Option<*mut c_void> {
        // SAFETY: `this` is a live `AgileTypedEventHandler<F>`.
        let handler_iid = unsafe { (*this).handler_iid };
        (*iid == handler_iid || *iid == IID_IAGILE_OBJECT).then(|| this.cast())
    }
}

// SAFETY: `F: Send + Sync + 'static` and `ftm` is initialized to null and released in `Drop`.
unsafe impl<F: Fn(*mut c_void, *mut c_void) -> ComResult<()> + Send + Sync + 'static> AgileComServer
    for AgileTypedEventHandler<F>
{
    fn ftm_slot(&self) -> &AtomicPtr<c_void> {
        &self.ftm
    }
}

impl<F: Fn(*mut c_void, *mut c_void) -> ComResult<()> + Send + Sync + 'static>
    AgileTypedEventHandler<F>
{
    const VTBL: TypedEventHandlerVtbl =
        TypedEventHandlerVtbl { base: agile_iunknown_vtbl::<Self>(), Invoke: Self::invoke };

    unsafe extern "system" fn invoke(
        this: *mut c_void,
        sender: *mut c_void,
        args: *mut c_void,
    ) -> HResult {
        if this.is_null() {
            return HResult::E_POINTER;
        }
        ffi_guard(|| {
            // SAFETY: `this` is slot 0 of a live `AgileTypedEventHandler<F>`.
            let base = unsafe { &*base_from_slot::<Self, 0>(this) };
            (base.f)(sender, args)
        })
    }

    /// # Safety
    /// `handler_iid` must be the exact IID of a 4-slot WinRT `TypedEventHandler` delegate.
    #[doc(hidden)] pub unsafe fn create(handler_iid: Guid, f: F) -> ComPtr<IUnknown> {
        let raw = Box::into_raw(Box::new(Self {
            vtbl: &Self::VTBL,
            refs: AtomicU32::new(1),
            ftm: AtomicPtr::new(ptr::null_mut()),
            handler_iid,
            f,
        }))
        .cast::<c_void>();
        // SAFETY: Non-null allocation starting with `TypedEventHandlerVtbl` and refcount 1.
        unsafe { ComPtr::from_raw(raw).unwrap_unchecked() }
    }
}
