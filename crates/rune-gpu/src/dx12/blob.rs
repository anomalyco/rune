//! Safe byte-slice projection for raw `ID3DBlob` COM buffers.

#![allow(unsafe_code)]

/// Projects a raw `(ptr, len)` byte buffer into `&[u8]`, returning `&[]` when `len == 0`
/// or `ptr` is null so `core::slice::from_raw_parts` is never called with a null pointer.
///
/// # Safety
/// When `len > 0` and `!ptr.is_null()`, `ptr` must be valid for reads of `len` contiguous,
/// initialized bytes for lifetime `'a`, with `len <= isize::MAX as usize`.
#[inline]
pub(crate) unsafe fn raw_blob_bytes<'a>(ptr: *const u8, len: usize) -> &'a [u8] {
    if len == 0 || ptr.is_null() {
        &[]
    } else {
        // SAFETY: Caller guarantees `ptr` is non-null and valid for `len` initialized bytes for `'a`.
        unsafe { core::slice::from_raw_parts(ptr, len) }
    }
}

/// Borrows the contiguous bytes owned by `blob`, returning `&[]` if the buffer is empty
/// or reports a null pointer.
///
/// # Safety
/// `blob` must be a valid `ID3DBlob` COM object whose `GetBufferPointer()` exposes
/// `GetBufferSize()` readable, initialized bytes for the duration of `&blob` whenever
/// both are non-zero and non-null.
#[cfg(all(target_os = "windows", feature = "dx12-backend"))]
#[inline]
pub(crate) unsafe fn blob_bytes(blob: &crate::win_com::ID3DBlob) -> &[u8] {
    // SAFETY: `blob` is a live `ID3DBlob` COM interface; `raw_blob_bytes` returns `&[]` for
    // null or empty buffers and otherwise borrows the contiguous bytes exposed by `blob`.
    unsafe {
        let len = blob.GetBufferSize();
        let ptr = blob.GetBufferPointer().cast::<u8>().cast_const();
        raw_blob_bytes(ptr, len)
    }
}

#[cfg(test)]
#[path = "blob_tests.rs"]
mod tests;
