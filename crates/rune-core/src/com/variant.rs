//! RAII wrappers for COM `VARIANT` and `PROPVARIANT`.

#![allow(unsafe_code)]

use super::types::{BStr, SafeArray};
use super::{ComPtr, ComResult, Guid, HResult, IUnknown};
use core::mem::size_of;
use core::ptr;
use core::slice;
use rune_win32::Win32::Foundation::{SysStringLen, VARIANT_FALSE, VARIANT_TRUE};
use rune_win32::Win32::System::Com::{CoTaskMemAlloc, CoTaskMemFree};
use rune_win32::Win32::System::Com::StructuredStorage::{CALPWSTR, PROPVARIANT, PropVariantClear};
use rune_win32::Win32::System::Variant::{
    VARENUM, VARIANT, VT_ARRAY, VT_BOOL, VT_BSTR, VT_BYREF, VT_CLSID, VT_I4, VT_I8, VT_LPWSTR,
    VT_R8, VT_TYPEMASK, VT_UI4, VT_UI8, VT_UNKNOWN, VT_VECTOR, VariantClear, VariantInit,
};
use rune_win32::core::PWSTR;

/// Owning RAII wrapper around a Win32 OLE `VARIANT` (`VariantClear` on `Drop`).
#[repr(transparent)]
pub struct Variant(VARIANT);

impl Variant {
    /// Creates an empty (`VT_EMPTY`) variant via `VariantInit`.
    #[inline]
    pub fn empty() -> Self {
        let mut raw = VARIANT::default();
        // SAFETY: `raw` is a valid aligned `VARIANT` storage location.
        unsafe { VariantInit(&mut raw) };
        Self(raw)
    }

    /// Creates a `VT_I4` variant.
    #[inline]
    pub fn from_i32(value: i32) -> Self {
        let mut v = Self::empty();
        v.0.Anonymous.Anonymous.vt = VT_I4;
        v.0.Anonymous.Anonymous.Anonymous.lVal = value;
        v
    }

    /// Creates a `VT_R8` variant.
    #[inline]
    pub fn from_f64(value: f64) -> Self {
        let mut v = Self::empty();
        v.0.Anonymous.Anonymous.vt = VT_R8;
        v.0.Anonymous.Anonymous.Anonymous.dblVal = value;
        v
    }

    /// Creates a `VT_BOOL` variant (`VARIANT_TRUE` / `VARIANT_FALSE`).
    #[inline]
    pub fn from_bool(value: bool) -> Self {
        let mut v = Self::empty();
        v.0.Anonymous.Anonymous.vt = VT_BOOL;
        v.0.Anonymous.Anonymous.Anonymous.boolVal =
            if value { VARIANT_TRUE } else { VARIANT_FALSE };
        v
    }

    /// Creates a `VT_BSTR` variant taking ownership of `bstr`.
    #[inline]
    pub fn from_bstr(bstr: BStr) -> Self {
        let mut v = Self::empty();
        v.0.Anonymous.Anonymous.vt = VT_BSTR;
        v.0.Anonymous.Anonymous.Anonymous.bstrVal = bstr.into_raw();
        v
    }

    /// Allocates a `VT_BSTR` variant from a UTF-8 string slice.
    pub fn from_utf8(s: &str) -> ComResult<Self> {
        BStr::new(s).map(Self::from_bstr)
    }

    /// Creates a `VT_UNKNOWN` variant taking ownership of `unk`.
    #[inline]
    pub fn from_unknown(unk: ComPtr<IUnknown>) -> Self {
        let mut v = Self::empty();
        v.0.Anonymous.Anonymous.vt = VT_UNKNOWN;
        v.0.Anonymous.Anonymous.Anonymous.punkVal = unk.into_raw();
        v
    }

    /// Creates a `VT_ARRAY | elem_vt` variant after verifying `array`'s actual element `VARTYPE`
    /// via `SafeArrayGetVartype` (rejecting `VT_BYREF` / modifier flags or mismatched types before
    /// taking ownership so `array` is destroyed cleanly on error).
    pub fn from_safe_array(array: SafeArray, elem_vt: VARENUM) -> ComResult<Self> {
        const FORBIDDEN_FLAGS: VARENUM = VT_BYREF | VT_ARRAY | VT_VECTOR;
        if (elem_vt & FORBIDDEN_FLAGS) != 0 || (elem_vt & VT_TYPEMASK) == 0 {
            return Err(HResult::E_INVALIDARG);
        }
        let actual_vt = array.vartype()?;
        if (actual_vt & FORBIDDEN_FLAGS) != 0 || actual_vt != elem_vt {
            return Err(HResult::E_INVALIDARG);
        }
        let mut v = Self::empty();
        v.0.Anonymous.Anonymous.vt = VT_ARRAY | actual_vt;
        v.0.Anonymous.Anonymous.Anonymous.parray = array.into_raw();
        Ok(v)
    }

    /// Adopts an owned raw `VARIANT` (which will be cleared on `Drop`).
    ///
    /// # Safety
    /// `raw` must be a valid initialized `VARIANT` owned by the caller.
    #[inline]
    pub unsafe fn from_raw(raw: VARIANT) -> Self {
        Self(raw)
    }

    /// Returns a shared reference to the underlying `VARIANT`.
    #[inline]
    pub fn as_raw(&self) -> &VARIANT {
        &self.0
    }

    /// Returns a const raw pointer to the underlying `VARIANT` for read-only Win32 calls.
    #[inline]
    pub fn as_raw_ptr(&self) -> *const VARIANT {
        &raw const self.0
    }

    /// Clears any current contents via `VariantClear` and returns a writable out-parameter pointer
    /// ready to be populated by a Win32/COM call.
    #[inline]
    pub fn out_ptr(&mut self) -> *mut VARIANT {
        self.clear();
        &raw mut self.0
    }

    /// Clears the active variant contents back to `VT_EMPTY`.
    #[inline]
    pub fn clear(&mut self) {
        // SAFETY: `self.0` is an owned initialized `VARIANT`.
        let _ = unsafe { VariantClear(&mut self.0) };
    }

    /// Returns a mutable reference to the underlying `VARIANT`.
    ///
    /// # Safety
    /// Because `VARIANT` is `Copy`, callers must neither copy out an owning payload (causing
    /// double-free on `Drop`) nor overwrite an active owning variant without clearing it first.
    #[inline]
    pub unsafe fn as_raw_mut(&mut self) -> &mut VARIANT {
        &mut self.0
    }

    /// Consumes this `Variant` and returns the raw `VARIANT` without calling `VariantClear`.
    #[inline]
    pub fn into_raw(self) -> VARIANT {
        let raw = self.0;
        core::mem::forget(self);
        raw
    }

    /// Returns the active `VARTYPE` tag (`vt`).
    #[inline]
    pub fn vt(&self) -> VARENUM {
        // SAFETY: Every valid `VARIANT` begins with `vt` in `Anonymous.Anonymous`.
        unsafe { self.0.Anonymous.Anonymous.vt }
    }
}

impl Default for Variant {
    #[inline]
    fn default() -> Self {
        Self::empty()
    }
}

impl Drop for Variant {
    #[inline]
    fn drop(&mut self) {
        self.clear();
    }
}

/// Owning RAII wrapper around a Win32 `PROPVARIANT` (`PropVariantClear` on `Drop`).
#[repr(transparent)]
pub struct PropVariant(PROPVARIANT);

impl PropVariant {
    /// Creates an empty (`VT_EMPTY`) `PROPVARIANT`.
    #[inline]
    pub fn empty() -> Self {
        Self(PROPVARIANT::default())
    }

    /// Allocates a `VT_LPWSTR` `PROPVARIANT` backed by `CoTaskMemAlloc` (freed by `PropVariantClear`).
    pub fn from_wide(s: &str) -> ComResult<Self> {
        let buf = alloc_wide_co_task(s)?;
        let mut pv = Self::empty();
        pv.0.Anonymous.Anonymous.vt = VT_LPWSTR;
        pv.0.Anonymous.Anonymous.Anonymous.pwszVal = buf;
        Ok(pv)
    }

    /// Allocates a `VT_VECTOR | VT_LPWSTR` `PROPVARIANT` backed by `CoTaskMemAlloc` (freed by
    /// `PropVariantClear`), matching Win32's `InitPropVariantFromStringVector`.
    pub fn from_wide_vector(values: &[&str]) -> ComResult<Self> {
        let count = u32::try_from(values.len()).map_err(|_| HResult::E_INVALIDARG)?;
        let mut pv = Self::empty();
        pv.0.Anonymous.Anonymous.vt = VT_VECTOR | VT_LPWSTR;
        if count == 0 {
            pv.0.Anonymous.Anonymous.Anonymous.calpwstr = CALPWSTR {
                cElems: 0,
                pElems: ptr::null_mut(),
            };
            return Ok(pv);
        }
        let array_bytes = values
            .len()
            .checked_mul(size_of::<PWSTR>())
            .ok_or(HResult::E_OUTOFMEMORY)?;
        // SAFETY: Requesting `array_bytes` bytes for `values.len()` `PWSTR` pointers from the COM
        // task allocator (`PropVariantClear` frees the array and every element on drop).
        let elems = unsafe { CoTaskMemAlloc(array_bytes) }.cast::<PWSTR>();
        if elems.is_null() {
            return Err(HResult::E_OUTOFMEMORY);
        }
        for (i, s) in values.iter().enumerate() {
            match alloc_wide_co_task(s) {
                Ok(buf) => {
                    // SAFETY: `i < values.len()` and `elems` holds `values.len()` `PWSTR` slots.
                    unsafe { elems.add(i).write(buf) };
                }
                Err(err) => {
                    for prev in 0..i {
                        // SAFETY: Slots `0..i` hold `CoTaskMemAlloc` buffers initialized above.
                        unsafe { CoTaskMemFree(elems.add(prev).read().cast()) };
                    }
                    // SAFETY: `elems` was allocated by `CoTaskMemAlloc` above.
                    unsafe { CoTaskMemFree(elems.cast()) };
                    return Err(err);
                }
            }
        }
        pv.0.Anonymous.Anonymous.Anonymous.calpwstr = CALPWSTR {
            cElems: count,
            pElems: elems,
        };
        Ok(pv)
    }

    /// Allocates a `VT_CLSID` `PROPVARIANT` backed by `CoTaskMemAlloc`.
    pub fn from_clsid(guid: &Guid) -> ComResult<Self> {
        // SAFETY: Requesting space for one `GUID` from the COM task allocator.
        let buf = unsafe { CoTaskMemAlloc(size_of::<rune_win32::core::GUID>()) }
            .cast::<rune_win32::core::GUID>();
        if buf.is_null() {
            return Err(HResult::E_OUTOFMEMORY);
        }
        // SAFETY: `buf` is non-null and properly aligned for `GUID`.
        unsafe { buf.write(guid.to_sys()) };
        let mut pv = Self::empty();
        pv.0.Anonymous.Anonymous.vt = VT_CLSID;
        pv.0.Anonymous.Anonymous.Anonymous.puuid = buf;
        Ok(pv)
    }

    /// Creates a `VT_I8` `PROPVARIANT`.
    #[inline]
    pub fn from_i64(value: i64) -> Self {
        let mut pv = Self::empty();
        pv.0.Anonymous.Anonymous.vt = VT_I8;
        pv.0.Anonymous.Anonymous.Anonymous.hVal = value;
        pv
    }

    /// Reads an integer `PROPVARIANT` (`VT_I8`, `VT_I4`, `VT_UI4`, or `VT_UI8` fitting in `i64`).
    pub fn as_i64(&self) -> Option<i64> {
        // SAFETY: Each match arm reads only the union member corresponding to `vt`.
        unsafe {
            let inner = &self.0.Anonymous.Anonymous;
            match inner.vt {
                VT_I8 => Some(inner.Anonymous.hVal),
                VT_I4 => Some(i64::from(inner.Anonymous.lVal)),
                VT_UI4 => Some(i64::from(inner.Anonymous.ulVal)),
                VT_UI8 => i64::try_from(inner.Anonymous.uhVal).ok(),
                _ => None,
            }
        }
    }

    /// Reads a wide-string `PROPVARIANT` (`VT_LPWSTR`, `VT_BSTR`, or the first element of
    /// `VT_VECTOR | VT_LPWSTR` / `VT_VECTOR | VT_BSTR`) into a UTF-8 `String`.
    pub fn as_wide_string(&self) -> Option<String> {
        const VT_LPWSTR_VEC: VARENUM = VT_VECTOR | VT_LPWSTR;
        const VT_BSTR_VEC: VARENUM = VT_VECTOR | VT_BSTR;
        // SAFETY: Each match arm reads only the union member corresponding to `inner.vt`, checks
        // vector counts and pointers for null before dereferencing, and decodes only valid buffers.
        unsafe {
            let inner = &self.0.Anonymous.Anonymous;
            match inner.vt {
                VT_LPWSTR => Some(read_wide_nul(inner.Anonymous.pwszVal)),
                VT_LPWSTR_VEC => {
                    let vec = inner.Anonymous.calpwstr;
                    if vec.cElems == 0 || vec.pElems.is_null() {
                        return None;
                    }
                    Some(read_wide_nul(*vec.pElems))
                }
                VT_BSTR => Some(read_bstr(inner.Anonymous.bstrVal)),
                VT_BSTR_VEC => {
                    let vec = inner.Anonymous.cabstr;
                    if vec.cElems == 0 || vec.pElems.is_null() {
                        return None;
                    }
                    Some(read_bstr(*vec.pElems))
                }
                _ => None,
            }
        }
    }

    /// Adopts an owned raw `PROPVARIANT` (cleared on `Drop`).
    ///
    /// # Safety
    /// `raw` must be a valid initialized `PROPVARIANT` owned by the caller.
    #[inline]
    pub unsafe fn from_raw(raw: PROPVARIANT) -> Self {
        Self(raw)
    }

    /// Returns a shared reference to the underlying `PROPVARIANT`.
    #[inline]
    pub fn as_raw(&self) -> &PROPVARIANT {
        &self.0
    }

    /// Returns a const raw pointer to the underlying `PROPVARIANT` for read-only Win32 calls.
    #[inline]
    pub fn as_raw_ptr(&self) -> *const PROPVARIANT {
        &raw const self.0
    }

    /// Clears any current contents via `PropVariantClear` and returns a writable out-parameter
    /// pointer ready to be populated by a Win32/COM call.
    #[inline]
    pub fn out_ptr(&mut self) -> *mut PROPVARIANT {
        self.clear();
        &raw mut self.0
    }

    /// Clears the active `PROPVARIANT` contents back to `VT_EMPTY`.
    #[inline]
    pub fn clear(&mut self) {
        // SAFETY: `self.0` is an owned initialized `PROPVARIANT`.
        let _ = unsafe { PropVariantClear(&mut self.0) };
    }

    /// Returns a mutable reference to the underlying `PROPVARIANT`.
    ///
    /// # Safety
    /// Because `PROPVARIANT` is `Copy`, callers must neither copy out an owning payload (causing
    /// double-free on `Drop`) nor overwrite an active owning `PROPVARIANT` without clearing first.
    #[inline]
    pub unsafe fn as_raw_mut(&mut self) -> &mut PROPVARIANT {
        &mut self.0
    }

    /// Consumes this `PropVariant` and returns the raw `PROPVARIANT` without clearing it.
    #[inline]
    pub fn into_raw(self) -> PROPVARIANT {
        let raw = self.0;
        core::mem::forget(self);
        raw
    }

    /// Returns the active `VARTYPE` tag (`vt`).
    #[inline]
    pub fn vt(&self) -> VARENUM {
        // SAFETY: Every valid `PROPVARIANT` begins with `vt` in `Anonymous.Anonymous`.
        unsafe { self.0.Anonymous.Anonymous.vt }
    }
}

impl Default for PropVariant {
    #[inline]
    fn default() -> Self {
        Self::empty()
    }
}

impl Drop for PropVariant {
    #[inline]
    fn drop(&mut self) {
        self.clear();
    }
}

fn alloc_wide_co_task(s: &str) -> ComResult<PWSTR> {
    let mut wide: Vec<u16> = s.encode_utf16().collect();
    wide.push(0);
    let bytes = wide
        .len()
        .checked_mul(size_of::<u16>())
        .ok_or(HResult::E_OUTOFMEMORY)?;
    // SAFETY: Requesting `bytes` bytes from the COM task allocator (`PropVariantClear` /
    // `CoTaskMemFree` frees it).
    let buf = unsafe { CoTaskMemAlloc(bytes) }.cast::<u16>();
    if buf.is_null() {
        return Err(HResult::E_OUTOFMEMORY);
    }
    // SAFETY: `buf` is non-null and holds at least `wide.len()` `u16` elements.
    unsafe { ptr::copy_nonoverlapping(wide.as_ptr(), buf, wide.len()) };
    Ok(buf)
}

/// Decodes a NUL-terminated UTF-16 string pointer into a UTF-8 `String` (null -> empty).
///
/// # Safety
/// `p` must be null or point to a valid NUL-terminated UTF-16 buffer.
unsafe fn read_wide_nul(p: *const u16) -> String {
    if p.is_null() {
        return String::new();
    }
    let mut len = 0usize;
    // SAFETY: Caller guarantees `p` is a valid NUL-terminated UTF-16 buffer.
    unsafe {
        while *p.add(len) != 0 {
            len += 1;
        }
        String::from_utf16_lossy(slice::from_raw_parts(p, len))
    }
}

/// Decodes a COM `BSTR` pointer into a UTF-8 `String` (null -> empty).
///
/// # Safety
/// `b` must be null or a valid COM `BSTR`.
unsafe fn read_bstr(b: *const u16) -> String {
    if b.is_null() {
        return String::new();
    }
    // SAFETY: Caller guarantees `b` is a valid non-null `BSTR`.
    let len = unsafe { SysStringLen(b) as usize };
    if len == 0 {
        return String::new();
    }
    // SAFETY: `b` is non-null with at least `len` initialized UTF-16 code units.
    String::from_utf16_lossy(unsafe { slice::from_raw_parts(b, len) })
}
