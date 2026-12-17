//! UTF-16 <-> UTF-8 offset conversions shared by every platform's IME bridge.
//!
//! Windows' `WM_IME_*` composition, UIKit's `UITextInput` and Android's `InputConnection` all
//! speak UTF-16 code units while Rune's model text is UTF-8 bytes on character boundaries, so
//! each bridge needs the same four conversions and the same snapping rule.
//!
//! Each bridge is compiled on its own target, so on a target without one (a macOS build has
//! neither UIKit's nor Android's) some of these conversions have no caller here.
#![cfg_attr(not(any(target_os = "windows", target_os = "ios", target_os = "android", test, feature = "test-hooks")), allow(dead_code))]

/// Counts UTF-16 code units in `s`.
#[inline]
#[doc(hidden)] pub fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

/// Converts a UTF-8 byte offset in `s` into its UTF-16 code-unit offset, snapping down to the
/// scalar's start when `byte` falls inside a multi-byte sequence and clamping at `s.len()`.
#[doc(hidden)] pub fn byte_to_utf16(s: &str, byte: usize) -> usize {
    s[..clamp_char_boundary(s, byte)].encode_utf16().count()
}

/// Converts a UTF-16 code-unit offset in `s` into a UTF-8 byte offset, rounding DOWN to the
/// start of any supplementary character whose surrogate pair would be split.
#[doc(hidden)] pub fn utf16_to_byte_floor(s: &str, utf16: usize) -> usize {
    let mut acc = 0usize;
    for (idx, ch) in s.char_indices() {
        let len16 = ch.len_utf16();
        if acc + len16 > utf16 {
            return idx;
        }
        acc += len16;
    }
    s.len()
}

/// Converts a UTF-16 code-unit offset in `s` into a UTF-8 byte offset, rounding UP to the
/// end of any supplementary character whose surrogate pair would be split.
#[doc(hidden)] pub fn utf16_to_byte_ceil(s: &str, utf16: usize) -> usize {
    let mut acc = 0usize;
    for (idx, ch) in s.char_indices() {
        if acc >= utf16 {
            return idx;
        }
        acc += ch.len_utf16();
    }
    s.len()
}

/// Clamps `byte` to `s.len()` and floors it to a UTF-8 character boundary.
#[inline]
#[doc(hidden)] pub fn clamp_char_boundary(s: &str, byte: usize) -> usize {
    s.floor_char_boundary(byte.min(s.len()))
}
