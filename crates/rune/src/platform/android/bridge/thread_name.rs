//! Modified UTF-8 (JNI / CESU-8) encoding for Linux/Android thread names (`prctl(PR_GET_NAME)`).
//!
//! Delegates to [`rune_core::android_jni::encode_modified_utf8_thread_name`] so `rune` and
//! `rune-notify` share one canonical encoder.

use std::ffi::c_char;

/// Encodes a raw 16-byte `prctl(PR_GET_NAME)` buffer into `out` as a NUL-terminated Modified
/// UTF-8 C string suitable for `JavaVMAttachArgs::name`.
pub(crate) fn encode_modified_utf8_thread_name(
    raw_comm: &[u8; 16],
    out: &mut [u8; 32],
) -> Option<*mut c_char> {
    rune_core::android_jni::encode_modified_utf8_thread_name(raw_comm, out)
}
