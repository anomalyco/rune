//! RAII wrappers for COM automation string and array types (`BSTR` and `SAFEARRAY`).
//!
//! `Variant` and `PropVariant` live in [`super::variant`] and are re-exported here for convenience.

#![allow(unsafe_code)]

pub use super::variant::{PropVariant, Variant};

use super::{ComPtr, ComResult, HResult, IUnknown};
use core::fmt;
use core::ptr::{self, NonNull};
use core::slice;
use windows_sys::Win32::Foundation::{SysAllocStringLen, SysFreeString, SysStringLen};
use windows_sys::core::BSTR;
use windows_sys::Win32::System::Com::{SAFEARRAY, SAFEARRAYBOUND};
use windows_sys::Win32::System::Ole::{
    SafeArrayAccessData, SafeArrayCreate, SafeArrayCreateVector, SafeArrayDestroy,
    SafeArrayGetLBound, SafeArrayGetUBound, SafeArrayGetVartype, SafeArrayPutElement,
    SafeArrayUnaccessData,
};
use windows_sys::Win32::System::Variant::{VARENUM, VT_I4, VT_R8, VT_UNKNOWN};

/// Owning RAII wrapper around a Win32 OLE `BSTR` (`SysAllocStringLen` / `SysFreeString`).
#[repr(transparent)]
pub struct BStr(BSTR);

// SAFETY: A `BSTR` is an immutable heap allocation freed via `SysFreeString` from any thread.
unsafe impl Send for BStr {}
// SAFETY: Shared references only read the immutable UTF-16 buffer.
unsafe impl Sync for BStr {}

impl BStr {
    /// Allocates a new `BSTR` from a UTF-8 string slice.
    pub fn new(s: &str) -> ComResult<Self> {
        let wide: Vec<u16> = s.encode_utf16().collect();
        Self::from_wide(&wide)
    }

    /// Allocates a new `BSTR` from a UTF-16 code unit slice.
    pub fn from_wide(wide: &[u16]) -> ComResult<Self> {
        let len = u32::try_from(wide.len()).map_err(|_| HResult::E_INVALIDARG)?;
        let src = if wide.is_empty() { ptr::null() } else { wide.as_ptr() };
        // SAFETY: `src` is either null (with `len == 0`) or points to `len` readable `u16`s.
        let raw = unsafe { SysAllocStringLen(src, len) };
        if raw.is_null() {
            return Err(HResult::E_OUTOFMEMORY);
        }
        Ok(Self(raw))
    }

    /// Takes ownership of a raw `BSTR` (null is permitted and represents an empty string).
    ///
    /// # Safety
    /// If non-null, `raw` must have been allocated by the OLE `SysAllocString*` family and not
    /// aliased for ownership elsewhere.
    #[inline]
    pub unsafe fn from_raw(raw: BSTR) -> Self {
        Self(raw)
    }

    /// Returns the raw `BSTR` handle without transferring ownership.
    #[inline]
    pub fn as_raw(&self) -> BSTR {
        self.0
    }

    /// Consumes this `BStr` and returns its raw `BSTR` handle without freeing it.
    #[inline]
    pub fn into_raw(self) -> BSTR {
        let raw = self.0;
        core::mem::forget(self);
        raw
    }

    /// Returns the length in UTF-16 code units.
    #[inline]
    pub fn len(&self) -> usize {
        if self.0.is_null() {
            0
        } else {
            // SAFETY: `self.0` is a valid non-null `BSTR`.
            unsafe { SysStringLen(self.0) as usize }
        }
    }

    /// Returns `true` when the `BSTR` has zero UTF-16 code units.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Returns the `BSTR` contents as a UTF-16 slice.
    #[inline]
    pub fn as_wide(&self) -> &[u16] {
        let len = self.len();
        if len == 0 {
            &[]
        } else {
            // SAFETY: `self.0` is non-null with at least `len` initialized UTF-16 code units.
            unsafe { slice::from_raw_parts(self.0, len) }
        }
    }

    /// Decodes the `BSTR` into a UTF-8 `String`, replacing unpaired surrogates.
    pub fn to_string_lossy(&self) -> String {
        String::from_utf16_lossy(self.as_wide())
    }

    /// Fallibly clones this `BSTR`, returning `None` if OLE string allocation fails.
    pub fn try_clone(&self) -> Option<Self> {
        if self.0.is_null() {
            return Some(Self::default());
        }
        Self::from_wide(self.as_wide()).ok()
    }
}

impl Default for BStr {
    #[inline]
    fn default() -> Self {
        Self(ptr::null_mut())
    }
}

impl Clone for BStr {
    fn clone(&self) -> Self {
        self.try_clone()
            .expect("BStr::clone: SysAllocStringLen failed")
    }
}

impl Drop for BStr {
    #[inline]
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` is an owned non-null `BSTR`.
            unsafe { SysFreeString(self.0) };
        }
    }
}

impl PartialEq for BStr {
    fn eq(&self, other: &Self) -> bool {
        self.as_wide() == other.as_wide()
    }
}

impl Eq for BStr {}

impl fmt::Display for BStr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_string_lossy())
    }
}

impl fmt::Debug for BStr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&self.to_string_lossy(), f)
    }
}

/// Owning RAII wrapper around a Win32 OLE `SAFEARRAY` (`SafeArrayDestroy` on `Drop`).
#[repr(transparent)]
pub struct SafeArray(NonNull<SAFEARRAY>);

impl SafeArray {
    /// Creates a 1-dimensional `SAFEARRAY` with lower bound 0 and `len` elements of type `vt`.
    pub fn create_vector(vt: VARENUM, len: u32) -> ComResult<Self> {
        // SAFETY: `SafeArrayCreateVector` validates `vt` and allocates a new vector.
        let raw = unsafe { SafeArrayCreateVector(vt, 0, len) };
        NonNull::new(raw).map(Self).ok_or(HResult::E_OUTOFMEMORY)
    }

    /// Creates a multi-dimensional `SAFEARRAY` via `SafeArrayCreate`.
    pub fn create(vt: VARENUM, bounds: &[SAFEARRAYBOUND]) -> ComResult<Self> {
        let dims = u32::try_from(bounds.len()).map_err(|_| HResult::E_INVALIDARG)?;
        // SAFETY: `bounds.as_ptr()` points to `dims` readable `SAFEARRAYBOUND` entries.
        let raw = unsafe { SafeArrayCreate(vt, dims, bounds.as_ptr()) };
        NonNull::new(raw).map(Self).ok_or(HResult::E_OUTOFMEMORY)
    }

    /// Builds a 1D `VT_I4` `SAFEARRAY` copied from `values`.
    pub fn from_i32_slice(values: &[i32]) -> ComResult<Self> {
        Self::from_pod_slice(VT_I4, values)
    }

    /// Builds a 1D `VT_R8` `SAFEARRAY` copied from `values`.
    pub fn from_f64_slice(values: &[f64]) -> ComResult<Self> {
        Self::from_pod_slice(VT_R8, values)
    }

    fn from_pod_slice<T: Copy>(vt: VARENUM, values: &[T]) -> ComResult<Self> {
        let len = u32::try_from(values.len()).map_err(|_| HResult::E_INVALIDARG)?;
        let arr = Self::create_vector(vt, len)?;
        if !values.is_empty() {
            let mut data = ptr::null_mut();
            // SAFETY: `arr` is a valid `SAFEARRAY`; `data` receives the locked element buffer.
            HResult(unsafe { SafeArrayAccessData(arr.as_raw(), &mut data) }).ok()?;
            // SAFETY: `data` has space for `values.len()` elements of `T` matching `vt`.
            unsafe { ptr::copy_nonoverlapping(values.as_ptr(), data.cast::<T>(), values.len()) };
            // SAFETY: Balances the `SafeArrayAccessData` lock above.
            HResult(unsafe { SafeArrayUnaccessData(arr.as_raw()) }).ok()?;
        }
        Ok(arr)
    }

    /// Builds a 1D `VT_UNKNOWN` `SAFEARRAY`; `SafeArrayPutElement` `AddRef`s each element.
    pub fn from_unknown_slice(values: &[ComPtr<IUnknown>]) -> ComResult<Self> {
        let len = u32::try_from(values.len()).map_err(|_| HResult::E_INVALIDARG)?;
        let arr = Self::create_vector(VT_UNKNOWN, len)?;
        for (idx, item) in values.iter().enumerate() {
            let i = i32::try_from(idx).map_err(|_| HResult::E_INVALIDARG)?;
            // SAFETY: For `VT_UNKNOWN`, `SafeArrayPutElement` takes the interface pointer directly
            // and calls `AddRef` on it.
            let hr = unsafe { SafeArrayPutElement(arr.as_raw(), &i, item.as_raw()) };
            HResult(hr).ok()?;
        }
        Ok(arr)
    }

    /// Adopts an owned raw `SAFEARRAY` pointer.
    ///
    /// # Safety
    /// If non-null, `raw` must be an owned `SAFEARRAY` eligible for `SafeArrayDestroy`.
    #[inline]
    pub unsafe fn from_raw(raw: *mut SAFEARRAY) -> Option<Self> {
        NonNull::new(raw).map(Self)
    }

    /// Returns the raw `SAFEARRAY` pointer without transferring ownership.
    #[inline]
    pub fn as_raw(&self) -> *mut SAFEARRAY {
        self.0.as_ptr()
    }

    /// Consumes this `SafeArray` and returns its raw pointer without destroying it.
    #[inline]
    pub fn into_raw(self) -> *mut SAFEARRAY {
        let raw = self.0.as_ptr();
        core::mem::forget(self);
        raw
    }

    /// Queries the OLE element `VARTYPE` stored in this `SAFEARRAY` via `SafeArrayGetVartype`.
    pub fn vartype(&self) -> ComResult<VARENUM> {
        let mut vt: VARENUM = 0;
        // SAFETY: `self.as_raw()` is a live `SAFEARRAY` and `vt` is a valid output pointer.
        HResult(unsafe { SafeArrayGetVartype(self.as_raw(), &mut vt) }).ok()?;
        Ok(vt)
    }

    /// Returns the number of elements in dimension 1 of this `SAFEARRAY`.
    pub fn len_1d(&self) -> ComResult<usize> {
        let (mut lb, mut ub) = (0i32, -1i32);
        // SAFETY: `self.as_raw()` is a live `SAFEARRAY` and output pointers are valid.
        HResult(unsafe { SafeArrayGetLBound(self.as_raw(), 1, &mut lb) }).ok()?;
        // SAFETY: `self.as_raw()` is a live `SAFEARRAY` and output pointers are valid.
        HResult(unsafe { SafeArrayGetUBound(self.as_raw(), 1, &mut ub) }).ok()?;
        if ub < lb {
            Ok(0)
        } else {
            Ok((i64::from(ub) - i64::from(lb) + 1) as usize)
        }
    }
}

impl Drop for SafeArray {
    #[inline]
    fn drop(&mut self) {
        // SAFETY: `self.0` is an owned `SAFEARRAY`.
        let _ = unsafe { SafeArrayDestroy(self.0.as_ptr()) };
    }
}