//! Modified UTF-8 (JNI / CESU-8) encoding for Linux/Android thread names (`prctl(PR_GET_NAME)`).
//!
//! Linux `TASK_COMM_LEN` is 16 bytes (at most 15 UTF-8 bytes plus a trailing NUL). Because the
//! kernel truncates at byte 15 without regard to UTF-8 scalar boundaries, and because ART's
//! CheckJNI rejects 4-byte standard UTF-8 sequences (`0xF0..=0xF4`) in `JavaVMAttachArgs::name`,
//! this module trims any incomplete trailing scalar and encodes supplementary scalars
//! (`U+10000..=U+10FFFF`) as 6-byte CESU-8 surrogate pairs before NUL-terminating.

use std::ffi::c_char;

/// Maximum non-NUL bytes the Linux kernel stores in `task_struct::comm` (`TASK_COMM_LEN - 1`).
const MAX_COMM_BYTES: usize = 15;

/// Encodes a raw 16-byte `prctl(PR_GET_NAME)` buffer into `out` as a NUL-terminated Modified
/// UTF-8 C string suitable for `JavaVMAttachArgs::name`.
///
/// Returns `None` when the name is empty or contains no valid leading UTF-8 scalar.
pub(crate) fn encode_modified_utf8_thread_name(
    raw_comm: &[u8; 16],
    out: &mut [u8; 32],
) -> Option<*mut c_char> {
    let raw_len = raw_comm[..MAX_COMM_BYTES]
        .iter()
        .position(|&b| b == 0)
        .unwrap_or(MAX_COMM_BYTES);
    let raw = &raw_comm[..raw_len];

    let valid = match std::str::from_utf8(raw) {
        Ok(s) => s,
        Err(err) => std::str::from_utf8(&raw[..err.valid_up_to()]).unwrap_or(""),
    };
    if valid.is_empty() {
        return None;
    }

    let mut pos = 0usize;
    let mut utf8_buf = [0u8; 4];
    for ch in valid.chars() {
        let code = ch as u32;
        if code <= 0xFFFF {
            // `raw` stops before the first NUL byte, so `code` is in `0x0001..=0xFFFF`, where
            // standard UTF-8 and JNI Modified UTF-8 are byte-for-byte identical.
            let encoded = ch.encode_utf8(&mut utf8_buf).as_bytes();
            if pos + encoded.len() >= out.len() {
                break;
            }
            out[pos..pos + encoded.len()].copy_from_slice(encoded);
            pos += encoded.len();
        } else {
            // Supplementary scalar (`U+10000..=U+10FFFF`): encode its UTF-16 surrogate pair as
            // two 3-byte CESU-8 sequences (6 bytes total) so CheckJNI accepts it.
            if pos + 6 >= out.len() {
                break;
            }
            let adjusted = code - 0x1_0000;
            let high = 0xD800 + (adjusted >> 10);
            let low = 0xDC00 + (adjusted & 0x3FF);
            out[pos] = 0xE0 | ((high >> 12) as u8);
            out[pos + 1] = 0x80 | (((high >> 6) & 0x3F) as u8);
            out[pos + 2] = 0x80 | ((high & 0x3F) as u8);
            out[pos + 3] = 0xE0 | ((low >> 12) as u8);
            out[pos + 4] = 0x80 | (((low >> 6) & 0x3F) as u8);
            out[pos + 5] = 0x80 | ((low & 0x3F) as u8);
            pos += 6;
        }
    }

    if pos == 0 {
        return None;
    }
    out[pos] = 0;
    Some(out.as_mut_ptr().cast::<c_char>())
}
