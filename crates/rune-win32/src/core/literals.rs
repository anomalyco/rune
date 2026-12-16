//! Compile-time NUL-terminated UTF-8 (`s!`) and UTF-16 (`w!`) string literal
//! macros matching `windows_sys::core::{s, w}`.

/// A literal UTF-8 string with a trailing NUL terminator (`*const u8`).
#[macro_export]
macro_rules! s {
    ($s:literal) => {
        ::core::concat!($s, '\0').as_ptr()
    };
}

/// A literal UTF-16 wide string with a trailing NUL terminator (`*const u16`).
#[macro_export]
macro_rules! w {
    ($s:literal) => {{
        const INPUT: &[u8] = $s.as_bytes();
        const OUTPUT_LEN: usize = $crate::core::utf16_len(INPUT) + 1;
        const OUTPUT: &[u16; OUTPUT_LEN] = &{
            let mut buf = [0u16; OUTPUT_LEN];
            let mut src = 0usize;
            let mut dst = 0usize;
            while let Some((cp, next)) = $crate::core::next_utf8(INPUT, src) {
                src = next;
                if cp <= 0xffff {
                    buf[dst] = cp as u16;
                    dst += 1;
                } else {
                    let adj = cp - 0x1_0000;
                    buf[dst] = (0xd800 + (adj >> 10)) as u16;
                    buf[dst + 1] = (0xdc00 + (adj & 0x3ff)) as u16;
                    dst += 2;
                }
            }
            buf
        };
        OUTPUT.as_ptr()
    }};
}

pub use crate::s;
pub use crate::w;

#[doc(hidden)]
pub const fn next_utf8(bytes: &[u8], pos: usize) -> Option<(u32, usize)> {
    if pos >= bytes.len() {
        return None;
    }
    let b0 = bytes[pos];
    if b0 < 0x80 {
        Some((b0 as u32, pos + 1))
    } else if b0 < 0xe0 && pos + 1 < bytes.len() {
        let cp = (((b0 & 0x1f) as u32) << 6) | ((bytes[pos + 1] & 0x3f) as u32);
        Some((cp, pos + 2))
    } else if b0 < 0xf0 && pos + 2 < bytes.len() {
        let cp = (((b0 & 0x0f) as u32) << 12)
            | (((bytes[pos + 1] & 0x3f) as u32) << 6)
            | ((bytes[pos + 2] & 0x3f) as u32);
        Some((cp, pos + 3))
    } else if pos + 3 < bytes.len() {
        let cp = (((b0 & 0x07) as u32) << 18)
            | (((bytes[pos + 1] & 0x3f) as u32) << 12)
            | (((bytes[pos + 2] & 0x3f) as u32) << 6)
            | ((bytes[pos + 3] & 0x3f) as u32);
        Some((cp, pos + 4))
    } else {
        None
    }
}

#[doc(hidden)]
pub const fn utf16_len(bytes: &[u8]) -> usize {
    let mut pos = 0usize;
    let mut len = 0usize;
    while let Some((cp, next)) = next_utf8(bytes, pos) {
        pos = next;
        len += if cp <= 0xffff { 1 } else { 2 };
    }
    len
}
