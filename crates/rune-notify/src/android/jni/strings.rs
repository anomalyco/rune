//! Java `String` conversion on [`Env`] via UTF-16.

use std::mem::size_of;
use std::ptr;

use rune_core::android_ffi::{jchar, jsize, jstring};

use super::{Env, LocalRef};

struct StringCharsGuard<'a> {
    env: Env<'a>,
    jstr: jstring,
    chars: *const jchar,
}

impl Drop for StringCharsGuard<'_> {
    fn drop(&mut self) {
        if let Some(release) = self.env.table.ReleaseStringChars {
            // SAFETY: `self.chars` is a non-null pointer returned by
            // `GetStringChars(self.env, self.jstr, null)` and not yet released;
            // `ReleaseStringChars` is safe even if a Java exception is pending.
            unsafe { release(self.env.as_ptr(), self.jstr, self.chars) };
        }
    }
}

impl<'a> Env<'a> {
    /// Encodes a Rust UTF-8 string into a Java `String` via UTF-16 (`NewString`).
    pub(in super::super) fn to_jstring(self, s: &str) -> Option<LocalRef<'a>> {
        let utf16: Vec<u16> = s.encode_utf16().collect();
        let len = jsize::try_from(utf16.len()).ok()?;
        let make = self.table.NewString?;
        // SAFETY: `self` is attached with no pending exception; `utf16.as_ptr()` is non-null,
        // `jchar`-aligned, and valid for `len` initialized UTF-16 code units (0 reads when empty);
        // `NewString` returns null or a fresh `jstring` local reference.
        unsafe { LocalRef::adopt_checked(self, make(self.as_ptr(), utf16.as_ptr(), len)) }
    }

    /// Decodes a Java `String` into a Rust `String` via UTF-16 (`GetStringChars`).
    ///
    /// # Safety
    /// `jstr` must refer to a live `java.lang.String` instance.
    pub(in super::super) unsafe fn read_jstring(self, jstr: &LocalRef<'a>) -> Option<String> {
        let get_len = self.table.GetStringLength?;
        // SAFETY: `self` is attached with no pending exception and caller guarantees `jstr` is a
        // live `java.lang.String` instance on this thread.
        let len = unsafe { get_len(self.as_ptr(), jstr.obj()) };
        if self.clear_exception() {
            return None;
        }
        if len == 0 {
            return Some(String::new());
        }
        let len = usize::try_from(len).ok()?;
        let byte_len = len.checked_mul(size_of::<jchar>())?;
        if byte_len > isize::MAX as usize {
            return None;
        }
        let get_chars = self.table.GetStringChars?;
        // SAFETY: `self` is attached with no pending exception and caller guarantees `jstr` is a
        // live `java.lang.String` instance on this thread.
        let chars = unsafe { get_chars(self.as_ptr(), jstr.obj(), ptr::null_mut()) };
        // Always clear any pending exception (e.g. `OutOfMemoryError`) even when `chars` is null,
        // and arm `StringCharsGuard` before checking `threw` so `ReleaseStringChars` always runs.
        let threw = self.clear_exception();
        if chars.is_null() {
            return None;
        }
        let guard = StringCharsGuard {
            env: self,
            jstr: jstr.obj(),
            chars,
        };
        if threw {
            return None;
        }
        // SAFETY: `GetStringChars` returned a non-null `jchar`-aligned pointer to `len`
        // initialized UTF-16 code units (`byte_len <= isize::MAX`) pinned until `guard` drops.
        let slice = unsafe { std::slice::from_raw_parts(guard.chars, len) };
        Some(String::from_utf16_lossy(slice))
    }
}
