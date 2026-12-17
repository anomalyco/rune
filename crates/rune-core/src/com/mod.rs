//! Minimal first-party Windows COM, OLE, and WinRT primitives built directly on `rune-win32`.
//!
//! Keeps Rune crates off the heavyweight `windows` / `windows-core` proc-macro crates while
//! preserving exact Win32/MSVC COM vtable layout, COM identity semantics, atomic reference
//! counting, and unwind safety across `extern "system"` boundaries.

#![allow(unsafe_code)]

pub mod dwrite;
pub mod hresult;
pub mod ole;
pub mod server;
pub mod types;
pub mod variant;
pub mod winrt;

pub use hresult::{ComResult, Guid, HResult};
pub use server::{ComServer, base_from_slot, ffi_guard, ffi_guard_or, iunknown_vtbl_for_slot};
pub use types::{BStr, SafeArray};
pub use variant::{PropVariant, Variant};

use core::ffi::c_void;
use core::fmt;
use core::marker::PhantomData;
use core::mem::size_of;
use core::ptr::{self, NonNull};
use rune_win32::Win32::System::Com::{CLSCTX, CoCreateInstance};

/// Standard 3-slot COM `IUnknown` virtual method table.
#[repr(C)]
#[allow(non_snake_case)]
pub struct IUnknownVtbl {
    pub QueryInterface: unsafe extern "system" fn(
        this: *mut c_void,
        riid: *const Guid,
        ppv: *mut *mut c_void,
    ) -> HResult,
    pub AddRef: unsafe extern "system" fn(this: *mut c_void) -> u32,
    pub Release: unsafe extern "system" fn(this: *mut c_void) -> u32,
}

/// Standard 6-slot WinRT `IInspectable` virtual method table (`IUnknown` + 3 inspection slots).
#[repr(C)]
#[allow(non_snake_case)]
pub struct IInspectableVtbl {
    pub base: IUnknownVtbl,
    pub GetIids: unsafe extern "system" fn(
        this: *mut c_void,
        count: *mut u32,
        iids: *mut *mut Guid,
    ) -> HResult,
    pub GetRuntimeClassName:
        unsafe extern "system" fn(this: *mut c_void, name: *mut *mut c_void) -> HResult,
    pub GetTrustLevel: unsafe extern "system" fn(this: *mut c_void, level: *mut i32) -> HResult,
}

const _: () = {
    assert!(size_of::<IUnknownVtbl>() == 3 * size_of::<usize>());
    assert!(size_of::<IInspectableVtbl>() == 6 * size_of::<usize>());
};

/// Marker trait describing a COM or WinRT interface's vtable layout and IID.
///
/// # Safety
/// `Self::Vtbl` must be `#[repr(C)]` with `IUnknownVtbl` at byte offset 0 and every slot matching
/// the Windows ABI for `Self::IID`.
pub unsafe trait ComInterface: Sized {
    type Vtbl;
    const IID: Guid;
}

/// Marker type for `IUnknown`.
pub struct IUnknown;

// SAFETY: `IUnknownVtbl` is the canonical 3-slot `IUnknown` vtable for `IID_IUnknown`.
unsafe impl ComInterface for IUnknown {
    type Vtbl = IUnknownVtbl;
    const IID: Guid = Guid::from_u128(0x00000000_0000_0000_c000_000000000046);
}

/// Marker type for `IInspectable`.
pub struct IInspectable;

// SAFETY: `IInspectableVtbl` embeds `IUnknownVtbl` at offset 0 and matches `IID_IInspectable`.
unsafe impl ComInterface for IInspectable {
    type Vtbl = IInspectableVtbl;
    const IID: Guid = Guid::from_u128(0xaf86e2e0_b12d_4c6a_9c5a_d7aa65101e90);
}

/// Owning RAII smart pointer to a COM/WinRT interface (`AddRef` on `Clone`, `Release` on `Drop`).
#[repr(transparent)]
pub struct ComPtr<I: ComInterface> {
    ptr: NonNull<*const I::Vtbl>,
    _marker: PhantomData<I>,
}

/// Opt-in marker trait for free-threaded / agile COM or WinRT interfaces safe to send and share
/// across threads without COM marshaling.
///
/// # Safety
/// Every COM object implementing `Self` must allow concurrent `AddRef`, `Release`, and interface
/// calls from any thread or apartment (e.g. Direct3D / DXGI / `IAgileObject` interfaces). Never
/// implement this for STA-affine interfaces such as Shell, OLE, UIA, or DirectComposition objects.
pub unsafe trait FreeThreaded: ComInterface {}

// SAFETY: `I: FreeThreaded` explicitly guarantees apartment-independent thread safety.
unsafe impl<I: FreeThreaded> Send for ComPtr<I> {}
// SAFETY: `I: FreeThreaded` explicitly guarantees apartment-independent thread safety.
unsafe impl<I: FreeThreaded> Sync for ComPtr<I> {}

impl<I: ComInterface> ComPtr<I> {
    /// Adopts an already-owned raw COM interface pointer without calling `AddRef`.
    ///
    /// # Safety
    /// If non-null, `raw` must point to a valid COM interface whose vtable matches `I::Vtbl` and
    /// whose caller transfers one owned reference count to this `ComPtr`.
    #[inline]
    pub unsafe fn from_raw(raw: *mut c_void) -> Option<Self> {
        NonNull::new(raw.cast::<*const I::Vtbl>()).map(|ptr| Self {
            ptr,
            _marker: PhantomData,
        })
    }

    /// Wraps a borrowed raw COM interface pointer by calling `AddRef`.
    ///
    /// # Safety
    /// If non-null, `raw` must point to a live COM interface whose vtable matches `I::Vtbl`.
    #[inline]
    pub unsafe fn from_raw_add_ref(raw: *mut c_void) -> Option<Self> {
        let ptr = NonNull::new(raw.cast::<*const I::Vtbl>())?;
        // SAFETY: Caller guarantees `raw` is a live COM pointer whose vtable starts with `IUnknownVtbl`.
        let unk = unsafe { &*(*ptr.as_ptr()).cast::<IUnknownVtbl>() };
        // SAFETY: `unk.AddRef` is slot 1 of `IUnknownVtbl` and `raw` is non-null and live.
        unsafe { (unk.AddRef)(raw) };
        Some(Self {
            ptr,
            _marker: PhantomData,
        })
    }

    /// Borrows a raw non-owning COM pointer slot without calling `AddRef` or `Release`.
    ///
    /// # Safety
    /// If `*raw` is non-null, it must remain a valid `I` interface pointer for `'a`.
    #[inline]
    pub unsafe fn from_raw_borrowed(raw: &*mut c_void) -> Option<&Self> {
        if raw.is_null() {
            None
        } else {
            // SAFETY: `ComPtr<I>` is `#[repr(transparent)]` over `NonNull<*const I::Vtbl>` and
            // `*raw` is non-null and valid for `'a`.
            Some(unsafe { &*(raw as *const *mut c_void).cast::<Self>() })
        }
    }

    /// Returns the underlying raw COM interface pointer without transferring ownership.
    #[inline]
    pub fn as_raw(&self) -> *mut c_void {
        self.ptr.as_ptr().cast()
    }

    /// Consumes this `ComPtr` and transfers its reference count to the caller without releasing.
    #[inline]
    pub fn into_raw(self) -> *mut c_void {
        let p = self.as_raw();
        core::mem::forget(self);
        p
    }

    /// Returns a reference to the interface's virtual method table.
    #[inline]
    pub fn vtbl(&self) -> &I::Vtbl {
        // SAFETY: `self.ptr` points to a valid COM object whose first field is `*const I::Vtbl`.
        unsafe { &**self.ptr.as_ptr() }
    }

    #[inline]
    fn unk_vtbl(&self) -> &IUnknownVtbl {
        // SAFETY: `ComInterface` guarantees `IUnknownVtbl` lives at byte offset 0 of `I::Vtbl`.
        unsafe { &*(self.vtbl() as *const I::Vtbl).cast::<IUnknownVtbl>() }
    }

    /// Queries the underlying COM object for interface `J`.
    pub fn query_interface<J: ComInterface>(&self) -> ComResult<ComPtr<J>> {
        let mut out = ptr::null_mut();
        // SAFETY: `self.as_raw()` is a valid COM object and `J::IID`/`out` are valid pointers.
        let hr = unsafe { (self.unk_vtbl().QueryInterface)(self.as_raw(), &J::IID, &mut out) };
        hr.ok()?;
        // SAFETY: `QueryInterface` succeeded and transferred one owned reference to `out`.
        unsafe { ComPtr::from_raw(out) }.ok_or(HResult::E_NOINTERFACE)
    }

    /// Alias for [`Self::query_interface`].
    #[inline]
    pub fn cast<J: ComInterface>(&self) -> ComResult<ComPtr<J>> {
        self.query_interface()
    }

    /// Zero-cost upcast when `I::Vtbl` embeds `J::Vtbl` at offset 0 (`AddRef` without `QueryInterface`).
    ///
    /// # Safety
    /// `I` must inherit directly from `J` (i.e. `J::Vtbl` must be the exact prefix of `I::Vtbl`).
    pub unsafe fn upcast<J: ComInterface>(&self) -> ComPtr<J> {
        // SAFETY: `self.as_raw()` is valid; incrementing its refcount yields a second owned handle
        // whose vtable begins with `J::Vtbl`.
        unsafe {
            (self.unk_vtbl().AddRef)(self.as_raw());
            ComPtr::from_raw(self.as_raw()).unwrap_unchecked()
        }
    }

    /// Returns `true` when two `ComPtr`s hold the exact same raw interface pointer address.
    #[inline]
    pub fn ptr_eq(&self, other: &Self) -> bool {
        self.ptr == other.ptr
    }
}

impl<I: ComInterface> Clone for ComPtr<I> {
    #[inline]
    fn clone(&self) -> Self {
        // SAFETY: `self` owns a live COM reference, so `AddRef` is valid.
        unsafe { (self.unk_vtbl().AddRef)(self.as_raw()) };
        Self {
            ptr: self.ptr,
            _marker: PhantomData,
        }
    }
}

impl<I: ComInterface> Drop for ComPtr<I> {
    #[inline]
    fn drop(&mut self) {
        // SAFETY: `self` owns one reference count on the COM object and releases it once here.
        unsafe { (self.unk_vtbl().Release)(self.as_raw()) };
    }
}

impl<I: ComInterface> fmt::Debug for ComPtr<I> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ComPtr({:p})", self.ptr.as_ptr())
    }
}

/// Instantiates a COM class by `clsid` via `CoCreateInstance` and returns interface `I`.
///
/// # Safety
/// COM must be initialized on the calling thread (or MTA active) and `clsid`/`I::IID` must be
/// valid for the requested activation context.
pub unsafe fn co_create<I: ComInterface>(clsid: &Guid, clsctx: CLSCTX) -> ComResult<ComPtr<I>> {
    let mut out = ptr::null_mut();
    let clsid_sys = clsid.to_sys();
    let iid_sys = I::IID.to_sys();
    // SAFETY: Pointers to `clsid_sys`, `iid_sys`, and `out` are valid for the duration of the call.
    let hr = unsafe { CoCreateInstance(&clsid_sys, ptr::null_mut(), clsctx, &iid_sys, &mut out) };
    HResult(hr).ok()?;
    // SAFETY: `CoCreateInstance` succeeded and transferred one owned reference to `out`.
    unsafe { ComPtr::from_raw(out) }.ok_or(HResult::E_NOINTERFACE)
}

#[cfg(test)]
mod tests;