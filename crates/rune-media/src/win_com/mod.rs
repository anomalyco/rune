//! First-party Windows COM vtables and `#[repr(C)]` ABI types for Media Foundation, WASAPI, and
//! D3D11 video processing, built directly over `rune_core::com`, `rune_gpu::win_com`, and
//! `windows-sys`.
//!
//! Keeps `rune-media` off the heavyweight `windows` and `windows-core` proc-macro crates while
//! preserving exact Win32/MSVC COM vtable layouts, compile-time `size_of`/`offset_of!` slot locks,
//! sound `!Sync` thread-safety on immediate/video contexts, and RAII resource lifecycles.

#![allow(
    unsafe_code,
    dead_code,
    non_snake_case,
    non_camel_case_types,
    non_upper_case_globals,
    clippy::missing_safety_doc,
    clippy::too_many_arguments,
    clippy::undocumented_unsafe_blocks,
    clippy::upper_case_acronyms
)]

use core::ffi::c_void;
use core::ptr;
use core::slice;
use core::sync::atomic::{AtomicPtr, AtomicU32, Ordering};
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use windows_sys::Win32::Foundation::{GetLastError, HANDLE};
use windows_sys::Win32::System::Com::{CoCreateFreeThreadedMarshaler, CoTaskMemFree};
use windows_sys::Win32::System::Threading::CreateEventW;
use windows_sys::core::PWSTR;

pub(crate) use rune_core::com::{
    ComInterface, ComPtr, ComResult, ComServer, Guid, HResult, IUnknownVtbl, PropVariant,
    base_from_slot, co_create, ffi_guard, iunknown_vtbl_for_slot,
};
pub(crate) use rune_gpu::win_com::{ComArg, ComUnknown, DxWrapper, hr_message, wide_nul};

/// `IID_IAgileObject` (`{94ea2b94-e9cc-49e0-c0ff-ee64ca8f5b90}`), advertised by `Send + Sync` COM
/// callback/stream servers so cross-apartment calls dispatch directly without proxy marshaling.
pub(crate) const IID_IAGILE_OBJECT: Guid =
    Guid::from_u128(0x94ea2b94_e9cc_49e0_c0ff_ee64ca8f5b90);

/// `IMarshal` IID delegated to the lazily aggregated free-threaded marshaler.
pub(crate) const IID_IMARSHAL: Guid = Guid::from_u128(0x00000003_0000_0000_c000_000000000046);

/// Extension of [`ComServer`] for COM objects that aggregate Windows' free-threaded marshaler
/// (matching `windows::core::implement` STA-to-MTA agility).
///
/// # Safety
/// - `Self` must satisfy [`ComServer`] and be safe to invoke concurrently from any apartment.
/// - `ftm_slot` must point to an `AtomicPtr<c_void>` initialized to null and released in `Drop`
///   via [`drop_ftm`].
pub(crate) unsafe trait AgileComServer: ComServer {
    fn ftm_slot(&self) -> &AtomicPtr<c_void>;
}

/// Releases a lazily aggregated free-threaded marshaler during `Drop` after refcount reaches 0.
///
/// Stabilizes `refs` to a non-dropping sentinel before invoking the FTM's non-delegating `Release`
/// so a re-entrant `AddRef`/`Release` on the controlling outer `IUnknown` cannot observe
/// `prev == 1` and double-free the enclosing COM object.
pub(crate) fn drop_ftm(ftm: &mut AtomicPtr<c_void>, refs: &AtomicU32) {
    let raw = *ftm.get_mut();
    if !raw.is_null() {
        *ftm.get_mut() = ptr::null_mut();
        refs.store(1 << 30, Ordering::Relaxed);
        let unk = unsafe { &*(*raw.cast::<*const IUnknownVtbl>()) };
        unsafe { (unk.Release)(raw) };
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
                let unk = unsafe { &*(*created.cast::<*const IUnknownVtbl>()) };
                unsafe { (unk.Release)(created) };
                ftm = existing;
            }
        }
    }
    let unk = unsafe { &*(*ftm.cast::<*const IUnknownVtbl>()) };
    unsafe { (unk.QueryInterface)(ftm, riid, ppv) }
}

/// Builds an [`IUnknownVtbl`] for vtable slot `SLOT` of an [`AgileComServer`], delegating
/// `IID_IMarshal` directly to the lazily aggregated free-threaded marshaler (without double
/// `AddRef`ing the outer object) and forwarding all other IIDs to [`iunknown_vtbl_for_slot`].
pub(crate) const fn agile_iunknown_vtbl_for_slot<T: AgileComServer, const SLOT: usize>()
-> IUnknownVtbl {
    let base_vtbl = iunknown_vtbl_for_slot::<T, SLOT>();

    unsafe extern "system" fn qi<T: AgileComServer, const SLOT: usize>(
        this: *mut c_void,
        riid: *const Guid,
        ppv: *mut *mut c_void,
    ) -> HResult {
        if ppv.is_null() {
            return HResult::E_POINTER;
        }
        if !this.is_null() && !riid.is_null() && unsafe { *riid } == IID_IMARSHAL {
            unsafe { ppv.write(ptr::null_mut()) };
            return ffi_guard(|| {
                let base = unsafe { base_from_slot::<T, SLOT>(this) };
                let slot = unsafe { (*base).ftm_slot() };
                unsafe { query_ftm(base.cast(), slot, riid, ppv) }.ok()
            });
        }
        unsafe { (iunknown_vtbl_for_slot::<T, SLOT>().QueryInterface)(this, riid, ppv) }
    }

    IUnknownVtbl {
        QueryInterface: qi::<T, SLOT>,
        AddRef: base_vtbl.AddRef,
        Release: base_vtbl.Release,
    }
}

/// Encodes a Windows `OsStr` as a NUL-terminated UTF-16 buffer for Win32 `PCWSTR` parameters.
pub(crate) fn wide_os_nul(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(core::iter::once(0)).collect()
}

/// Reads a COM-allocated NUL-terminated UTF-16 `PWSTR` into a UTF-8 `String` and frees it via
/// `CoTaskMemFree`. Returns an empty string for null pointers.
///
/// # Safety
/// If non-null, `raw` must point to a valid NUL-terminated UTF-16 string allocated by COM
/// (`CoTaskMemAlloc`) and owned uniquely by the caller.
pub(crate) unsafe fn pwstr_to_string_and_free(raw: PWSTR) -> String {
    if raw.is_null() {
        return String::new();
    }
    let mut len = 0usize;
    while unsafe { *raw.add(len) } != 0 {
        len += 1;
    }
    let text = String::from_utf16_lossy(unsafe { slice::from_raw_parts(raw, len) });
    unsafe { CoTaskMemFree(raw.cast()) };
    text
}

/// Maps a `std::io::Error` to an `HResult` using the same rule as `windows-result`: preserve the
/// raw Win32 error code when present, otherwise return `E_UNEXPECTED`.
#[inline]
pub(crate) fn io_error_to_hresult(err: std::io::Error) -> HResult {
    match err.raw_os_error() {
        Some(status) => HResult::from_win32(status as u32),
        None => HResult::E_UNEXPECTED,
    }
}

/// Creates an unnamed Win32 event handle, returning `GetLastError()` encoded as `HResult` on
/// failure. Caller takes ownership and must close the handle via `CloseHandle`.
pub(crate) fn create_event(manual_reset: bool, initial_state: bool) -> ComResult<HANDLE> {
    let handle = unsafe {
        CreateEventW(
            ptr::null(),
            i32::from(manual_reset),
            i32::from(initial_state),
            ptr::null(),
        )
    };
    if handle.is_null() {
        Err(HResult::from_win32(unsafe { GetLastError() }))
    } else {
        Ok(handle)
    }
}

/// Defines a `#[repr(transparent)]` Win32 enum wrapper with `Default`, `Copy`, `Eq`, `Debug`.
macro_rules! media_enum {
    ($(#[$meta:meta])* $vis:vis struct $name:ident(pub $ty:ty);) => {
        $(#[$meta])*
        #[repr(transparent)]
        #[derive(Clone, Copy, Default, Debug, PartialEq, Eq, Hash)]
        $vis struct $name(pub $ty);
    };
}

/// Defines a `#[repr(transparent)]` Win32 bitflags wrapper supporting `|` and `&`.
macro_rules! media_flags {
    ($(#[$meta:meta])* $vis:vis struct $name:ident(pub $ty:ty);) => {
        $(#[$meta])*
        #[repr(transparent)]
        #[derive(Clone, Copy, Default, Debug, PartialEq, Eq, Hash)]
        $vis struct $name(pub $ty);

        impl core::ops::BitOr for $name {
            type Output = Self;
            #[inline]
            fn bitor(self, rhs: Self) -> Self {
                Self(self.0 | rhs.0)
            }
        }
    };
}

/// Defines a `#[repr(transparent)]` COM interface wrapper over `ComPtr<Self>` implementing
/// `rune_gpu::win_com::DxWrapper` for uniform raw-pointer interop and `QueryInterface`.
macro_rules! media_interface {
    ($vis:vis struct $name:ident : FreeThreaded, vtbl = $vtbl:ty, iid = $iid:expr) => {
        media_interface!($vis struct $name, vtbl = $vtbl, iid = $iid);
        // SAFETY: Caller explicitly verified that this interface is free-threaded per Windows docs.
        unsafe impl rune_core::com::FreeThreaded for $name {}
    };
    ($vis:vis struct $name:ident, vtbl = $vtbl:ty, iid = $iid:expr) => {
        #[repr(transparent)]
        #[derive(Clone, Debug)]
        $vis struct $name(pub $crate::win_com::ComPtr<Self>);

        // SAFETY: `$vtbl` is `#[repr(C)]` with `IUnknownVtbl` at offset 0 and matches `$iid`.
        unsafe impl $crate::win_com::ComInterface for $name {
            type Vtbl = $vtbl;
            const IID: $crate::win_com::Guid = $crate::win_com::Guid::from_u128($iid);
        }

        // SAFETY: `$name` is `#[repr(transparent)]` over `ComPtr<Self>`.
        unsafe impl $crate::win_com::DxWrapper for $name {
            #[inline]
            fn from_com(ptr: $crate::win_com::ComPtr<Self>) -> Self {
                Self(ptr)
            }
            #[inline]
            fn as_com(&self) -> &$crate::win_com::ComPtr<Self> {
                &self.0
            }
            #[inline]
            fn into_com(self) -> $crate::win_com::ComPtr<Self> {
                self.0
            }
        }

        impl $name {
            #[inline]
            #[allow(dead_code)]
            pub(crate) fn vtbl(&self) -> &$vtbl {
                self.0.vtbl()
            }
        }
    };
}

pub(crate) mod d3d11_video;
pub(crate) mod mf;
pub(crate) mod wasapi;
