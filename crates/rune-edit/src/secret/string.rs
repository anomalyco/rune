use std::fmt;
use std::ops::Range;

use rune_core::zeroize::Zeroizing;

use super::{SecretString, ct_eq_bytes};
use crate::wipe;

/// A secret longer than `usize::MAX` bytes, outlined so the edit paths carry no panic formatting.
#[cold]
#[inline(never)]
#[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
fn capacity_overflow() -> ! {
    panic!("SecretString capacity overflow")
}

impl SecretString {
    /// Creates an empty secret with zero heap allocation.
    pub const fn empty() -> Self {
        Self { buf: String::new() }
    }

    /// Wraps `text` as a secret. Passing an owned `String` transfers ownership with zero copy;
    /// passing a `&str` allocates exact capacity once without intermediate reallocation.
    pub fn new(text: impl Into<String>) -> Self {
        Self { buf: text.into() }
    }

    /// Creates an empty secret with at least `capacity` bytes pre-allocated.
    pub fn with_capacity(capacity: usize) -> Self {
        Self { buf: String::with_capacity(capacity) }
    }

    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }

    /// UTF-8 byte length of the secret.
    pub fn len(&self) -> usize {
        self.buf.len()
    }

    /// Unicode scalar (`char`) count of the secret (for single-line bullet masking).
    pub fn char_count(&self) -> usize {
        if self.buf.is_ascii() { self.buf.len() } else { self.buf.chars().count() }
    }

    /// Allocated heap capacity in bytes (all of which is volatile-zeroed on clear/replace/drop).
    pub fn capacity(&self) -> usize {
        self.buf.capacity()
    }

    /// Grants short-lived read-only access to the plaintext inside `f` without cloning.
    #[inline]
    pub fn expose_secret<R>(&self, f: impl FnOnce(&str) -> R) -> R {
        f(&self.buf)
    }

    /// Constant-time-over-content equality against another [`SecretString`].
    pub fn ct_eq(&self, other: &Self) -> bool {
        ct_eq_bytes(self.buf.as_bytes(), other.buf.as_bytes())
    }

    /// Constant-time-over-content equality against a borrowed string slice.
    pub fn ct_eq_str(&self, other: &str) -> bool {
        ct_eq_bytes(self.buf.as_bytes(), other.as_bytes())
    }

    /// Wipes the full previous allocation and installs `next`.
    pub fn replace(&mut self, next: impl Into<String>) {
        let next = next.into();
        wipe(&mut self.buf);
        self.buf = next;
    }

    /// Wipes the full previous allocation and moves `src`'s buffer in with zero copy, leaving
    /// `src` empty (zero capacity).
    pub fn replace_from(&mut self, src: &mut String) {
        let next = std::mem::take(src);
        wipe(&mut self.buf);
        self.buf = next;
    }

    /// Replaces contents with `s`, reusing the wiped allocation in place when `s.len() <= capacity`
    /// or allocating an exact fresh buffer and wiping the old allocation before freeing it.
    pub fn replace_str(&mut self, s: &str) {
        if s.len() <= self.buf.capacity() {
            wipe(&mut self.buf);
            self.buf.push_str(s);
        } else {
            let mut next = String::with_capacity(s.len());
            next.push_str(s);
            wipe(&mut self.buf);
            self.buf = next;
        }
    }

    /// Replaces UTF-8 byte `range` with `replacement`. Allocates a fresh exact buffer and wipes
    /// the entire previous allocation before freeing it so neither growth reallocations nor
    /// trailing shrunk bytes ever leave plaintext in heap memory.
    ///
    /// # Panics
    /// Panics if `range` is out of bounds, inverted, or does not lie on UTF-8 char boundaries.
    #[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
    pub fn replace_range(&mut self, range: Range<usize>, replacement: &str) {
        assert!(
            range.start <= range.end && range.end <= self.buf.len(),
            "SecretString::replace_range out of bounds"
        );
        assert!(
            self.buf.is_char_boundary(range.start) && self.buf.is_char_boundary(range.end),
            "SecretString::replace_range not on UTF-8 char boundary"
        );
        if range.start == range.end && replacement.is_empty() {
            return;
        }
        if (self.buf.len() - (range.end - range.start)).checked_add(replacement.len()).is_none() {
            capacity_overflow();
        }
        // `concat` sizes its buffer to the exact sum up front, so it never reallocates.
        let next = [&self.buf[..range.start], replacement, &self.buf[range.end..]].concat();
        wipe(&mut self.buf);
        self.buf = next;
    }

    /// Appends `s`. When growth is required, copies into a newly allocated buffer and wipes the
    /// entire previous allocation before freeing it instead of calling `realloc`.
    #[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
    pub fn push_str(&mut self, s: &str) {
        if s.is_empty() {
            return;
        }
        let Some(needed) = self.buf.len().checked_add(s.len()) else {
            capacity_overflow();
        };
        if needed <= self.buf.capacity() {
            self.buf.push_str(s);
            return;
        }
        let cap = self.buf.capacity().saturating_mul(2).max(needed);
        let mut next = String::with_capacity(cap);
        next.push_str(&self.buf);
        next.push_str(s);
        wipe(&mut self.buf);
        self.buf = next;
    }

    /// Appends a single Unicode scalar, wiping the temporary stack UTF-8 encoding buffer even on
    /// unwind.
    #[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
    pub fn push(&mut self, ch: char) {
        let mut enc = Zeroizing::new([0u8; 4]);
        let s = ch.encode_utf8(enc.as_mut_slice());
        self.push_str(s);
    }

    /// Ensures room for at least `additional` more bytes without leaving un-wiped plaintext behind
    /// on reallocation.
    #[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
    pub fn reserve(&mut self, additional: usize) {
        let Some(needed) = self.buf.len().checked_add(additional) else {
            capacity_overflow();
        };
        if needed <= self.buf.capacity() {
            return;
        }
        let cap = self.buf.capacity().saturating_mul(2).max(needed);
        let mut next = String::with_capacity(cap);
        next.push_str(&self.buf);
        wipe(&mut self.buf);
        self.buf = next;
    }

    /// Shortens the secret to `new_len` bytes, wiping removed bytes from heap memory.
    ///
    /// # Panics
    /// Panics if `new_len` is not on a UTF-8 char boundary when `new_len < self.len()`.
    #[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
    pub fn truncate(&mut self, new_len: usize) {
        if new_len < self.buf.len() {
            self.replace_range(new_len..self.buf.len(), "");
        }
    }

    /// Volatile-zeroes the entire capacity and sets length to `0`, keeping the wiped allocation
    /// available for reuse.
    pub fn clear(&mut self) {
        wipe(&mut self.buf);
    }

    /// Volatile-zeroes the entire capacity and immediately frees the heap allocation.
    pub fn clear_and_shrink(&mut self) {
        wipe(&mut self.buf);
        self.buf = String::new();
    }

    /// Moves the secret out with zero copy, leaving [`SecretString::empty`] behind.
    pub fn take(&mut self) -> Self {
        Self { buf: std::mem::take(&mut self.buf) }
    }

    pub(super) fn into_inner(mut self) -> String {
        std::mem::take(&mut self.buf)
    }
}

impl From<String> for SecretString {
    fn from(buf: String) -> Self {
        Self { buf }
    }
}

impl From<&str> for SecretString {
    fn from(s: &str) -> Self {
        let mut buf = String::with_capacity(s.len());
        buf.push_str(s);
        Self { buf }
    }
}

impl PartialEq for SecretString {
    fn eq(&self, other: &Self) -> bool {
        self.ct_eq(other)
    }
}

impl Eq for SecretString {}

impl fmt::Debug for SecretString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(***)")
    }
}

impl Drop for SecretString {
    fn drop(&mut self) {
        wipe(&mut self.buf);
    }
}
