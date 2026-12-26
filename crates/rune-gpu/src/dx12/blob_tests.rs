use core::ptr;

use super::raw_blob_bytes;

#[test]
fn raw_blob_bytes_handles_null_and_empty_without_ub() {
    // SAFETY: `raw_blob_bytes` must return `&[]` without dereferencing or calling
    // `slice::from_raw_parts` whenever `ptr.is_null()` or `len == 0`.
    unsafe {
        assert_eq!(raw_blob_bytes(ptr::null(), 0), &[]);
        assert_eq!(raw_blob_bytes(ptr::null(), 64), &[]);
        assert_eq!(raw_blob_bytes(ptr::dangling::<u8>(), 0), &[]);
    }

    let sample = b"DXBC\x01\x02\x03\x04";
    // SAFETY: `sample` is valid for `sample.len()` initialized bytes.
    unsafe {
        assert_eq!(raw_blob_bytes(sample.as_ptr(), 0), &[]);
        assert_eq!(raw_blob_bytes(sample.as_ptr(), sample.len()), sample);
    }
}
