//! Compact 24-byte small-string-optimized row key for [`super::VirtualList`].

#![forbid(unsafe_code)]

use std::borrow::{Borrow, Cow};
use std::cmp::Ordering;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::ops::{Deref, DerefMut};
use std::rc::Rc;

use rune_core::HashSet;

/// Maximum UTF-8 byte length stored inline inside [`RowKey`] without heap allocation.
#[doc(hidden)] pub const INLINE_CAP: usize = 22;

#[derive(Clone)]
enum RowKeyRepr {
    Inline { len: u8, bytes: [u8; INLINE_CAP] },
    Spilled(Rc<str>),
}

/// Compact row-key string for [`super::VirtualList`].
///
/// Stores UTF-8 strings up to [`INLINE_CAP`] (22) bytes inline inside a 24-byte value with zero
/// heap allocations, spilling cleanly to a shared `Rc<str>` only when `len > INLINE_CAP` so
/// window snapshots, anchors, and focus/selection keys clone in O(1) without deep copies.
#[derive(Clone)]
#[doc(hidden)] pub struct RowKey(RowKeyRepr);

const _: () = assert!(size_of::<RowKey>() <= 24);

impl RowKey {
    /// Creates a [`RowKey`] from `s`, storing it inline when `s.len() <= INLINE_CAP`.
    #[inline]
    #[doc(hidden)] pub fn new(s: &str) -> Self {
        let len = s.len();
        if len <= INLINE_CAP {
            let mut bytes = [0u8; INLINE_CAP];
            bytes[..len].copy_from_slice(s.as_bytes());
            Self(RowKeyRepr::Inline { len: len as u8, bytes })
        } else {
            Self(RowKeyRepr::Spilled(Rc::from(s)))
        }
    }

    /// Creates a [`RowKey`] from an owned `String`, inlining short keys and sharing long keys
    /// behind `Rc<str>`.
    #[inline]
    #[doc(hidden)] pub fn from_string(s: String) -> Self {
        if s.len() <= INLINE_CAP {
            Self::new(&s)
        } else {
            Self(RowKeyRepr::Spilled(Rc::from(s)))
        }
    }

    /// Creates a [`RowKey`] from a [`Cow<'_, str>`], avoiding allocation for borrowed keys up to
    /// [`INLINE_CAP`] bytes.
    #[inline]
    #[doc(hidden)] pub fn from_cow(s: Cow<'_, str>) -> Self {
        match s {
            Cow::Borrowed(b) => Self::new(b),
            Cow::Owned(o) => Self::from_string(o),
        }
    }

    /// Borrows this key's UTF-8 bytes directly without re-running UTF-8 validation.
    #[inline]
    #[doc(hidden)] pub fn as_bytes(&self) -> &[u8] {
        match &self.0 {
            RowKeyRepr::Inline { len, bytes } => &bytes[..usize::from(*len).min(INLINE_CAP)],
            RowKeyRepr::Spilled(s) => s.as_bytes(),
        }
    }

    /// Compares this key's UTF-8 bytes against `other` using inline word-wise fixed-chunk loads
    /// for short keys (`<= 16` bytes), outlining `17..=INLINE_CAP` and spilled comparisons.
    #[cfg_attr(not(target_arch = "wasm32"), inline(always))]
    #[doc(hidden)] pub fn eq_str(&self, other: &str) -> bool {
        self.eq_bytes(other.as_bytes())
    }

    #[cfg_attr(not(target_arch = "wasm32"), inline(always))]
    fn eq_bytes(&self, b: &[u8]) -> bool {
        if let RowKeyRepr::Inline { len, bytes } = &self.0 {
            let n = usize::from(*len);
            if n != b.len() {
                return false;
            }
            if n <= 16 {
                return eq_bytes_short(&bytes[..n], b);
            }
        }
        self.eq_bytes_cold(b)
    }

    #[cold]
    #[inline(never)]
    fn eq_bytes_cold(&self, other: &[u8]) -> bool {
        self.as_bytes() == other
    }

    /// Borrows this key as a `&str`.
    #[inline]
    #[doc(hidden)] pub fn as_str(&self) -> &str {
        match &self.0 {
            RowKeyRepr::Inline { len, bytes } => {
                match std::str::from_utf8(&bytes[..usize::from(*len).min(INLINE_CAP)]) {
                    Ok(s) => s,
                    Err(_) => unreachable!("RowKey::Inline always stores valid UTF-8"),
                }
            }
            RowKeyRepr::Spilled(s) => s,
        }
    }

    /// Heap bytes of this key's `RcBox<str>` outside the inline 24-byte slot (`0` when inline,
    /// `2 * size_of::<usize>() + len()` when spilled).
    #[inline]
    #[doc(hidden)] pub fn heap_bytes(&self) -> usize {
        match &self.0 {
            RowKeyRepr::Inline { .. } => 0,
            RowKeyRepr::Spilled(s) => (2 * std::mem::size_of::<usize>()).saturating_add(s.len()),
        }
    }

    /// True when both keys are spilled and share the exact same `Rc<str>` allocation.
    #[inline]
    #[doc(hidden)] pub fn ptr_eq(&self, other: &Self) -> bool {
        matches!(
            (&self.0, &other.0),
            (RowKeyRepr::Spilled(a), RowKeyRepr::Spilled(b)) if Rc::ptr_eq(a, b)
        )
    }

    /// Heap pointer identity for spilled `Rc<str>` keys (`None` when inline), for deduplicating
    /// shared keys in retained-byte accounting.
    #[inline]
    #[doc(hidden)] pub fn spilled_addr(&self) -> Option<usize> {
        match &self.0 {
            RowKeyRepr::Inline { .. } => None,
            RowKeyRepr::Spilled(s) => Some(Rc::as_ptr(s).cast::<u8>().addr()),
        }
    }

    /// Returns `true` when this key is stored inline with zero heap allocation.
    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn is_inline(&self) -> bool {
        matches!(self.0, RowKeyRepr::Inline { .. })
    }

    /// Converts this key into an owned `String`.
    #[inline]
    #[doc(hidden)] pub fn into_string(self) -> String {
        self.as_str().to_owned()
    }
}

impl Default for RowKey {
    #[inline]
    fn default() -> Self {
        Self(RowKeyRepr::Inline { len: 0, bytes: [0u8; INLINE_CAP] })
    }
}

impl Deref for RowKey {
    type Target = str;

    #[inline]
    fn deref(&self) -> &str {
        self.as_str()
    }
}

impl AsRef<str> for RowKey {
    #[inline]
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl Borrow<str> for RowKey {
    #[inline]
    fn borrow(&self) -> &str {
        self.as_str()
    }
}

#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
fn eq_bytes_short(a: &[u8], b: &[u8]) -> bool {
    debug_assert_eq!(a.len(), b.len());
    let len = a.len();
    debug_assert!(len <= 16);
    if len >= 8 {
        return match (
            a.first_chunk::<8>(),
            b.first_chunk::<8>(),
            a.last_chunk::<8>(),
            b.last_chunk::<8>(),
        ) {
            (Some(a0), Some(b0), Some(a1), Some(b1)) => {
                u64::from_ne_bytes(*a0) == u64::from_ne_bytes(*b0)
                    && u64::from_ne_bytes(*a1) == u64::from_ne_bytes(*b1)
            }
            _ => false,
        };
    }
    if len >= 4 {
        return match (
            a.first_chunk::<4>(),
            b.first_chunk::<4>(),
            a.last_chunk::<4>(),
            b.last_chunk::<4>(),
        ) {
            (Some(a0), Some(b0), Some(a1), Some(b1)) => {
                u32::from_ne_bytes(*a0) == u32::from_ne_bytes(*b0)
                    && u32::from_ne_bytes(*a1) == u32::from_ne_bytes(*b1)
            }
            _ => false,
        };
    }
    match len {
        0 => true,
        1 => a[0] == b[0],
        2 => a[0] == b[0] && a[1] == b[1],
        3 => a[0] == b[0] && a[1] == b[1] && a[2] == b[2],
        _ => unreachable!(),
    }
}

impl PartialEq for RowKey {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        if let (RowKeyRepr::Spilled(a), RowKeyRepr::Spilled(b)) = (&self.0, &other.0)
            && Rc::ptr_eq(a, b)
        {
            return true;
        }
        self.eq_bytes(other.as_bytes())
    }
}

impl Eq for RowKey {}

impl PartialOrd for RowKey {
    #[inline]
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for RowKey {
    #[inline]
    fn cmp(&self, other: &Self) -> Ordering {
        self.as_bytes().cmp(other.as_bytes())
    }
}

impl Hash for RowKey {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.as_str().hash(state);
    }
}

impl PartialEq<str> for RowKey {
    #[inline]
    fn eq(&self, other: &str) -> bool {
        self.eq_str(other)
    }
}

impl PartialEq<&str> for RowKey {
    #[inline]
    fn eq(&self, other: &&str) -> bool {
        self.eq_str(other)
    }
}

impl PartialEq<String> for RowKey {
    #[inline]
    fn eq(&self, other: &String) -> bool {
        self.eq_str(other.as_str())
    }
}

impl PartialEq<Cow<'_, str>> for RowKey {
    #[inline]
    fn eq(&self, other: &Cow<'_, str>) -> bool {
        match other {
            Cow::Borrowed(s) => self.eq_str(s),
            Cow::Owned(s) => self.eq_str(s.as_str()),
        }
    }
}

impl PartialEq<RowKey> for str {
    #[inline]
    fn eq(&self, other: &RowKey) -> bool {
        other.eq_str(self)
    }
}

impl PartialEq<RowKey> for &str {
    #[inline]
    fn eq(&self, other: &RowKey) -> bool {
        other.eq_str(self)
    }
}

impl PartialEq<RowKey> for String {
    #[inline]
    fn eq(&self, other: &RowKey) -> bool {
        other.eq_str(self.as_str())
    }
}

impl PartialEq<RowKey> for Cow<'_, str> {
    #[inline]
    fn eq(&self, other: &RowKey) -> bool {
        match self {
            Cow::Borrowed(s) => other.eq_str(s),
            Cow::Owned(s) => other.eq_str(s.as_str()),
        }
    }
}

impl From<&str> for RowKey {
    #[inline]
    fn from(s: &str) -> Self {
        Self::new(s)
    }
}

impl From<String> for RowKey {
    #[inline]
    fn from(s: String) -> Self {
        Self::from_string(s)
    }
}

impl From<Box<str>> for RowKey {
    #[inline]
    fn from(s: Box<str>) -> Self {
        if s.len() <= INLINE_CAP {
            Self::new(&s)
        } else {
            Self(RowKeyRepr::Spilled(Rc::from(s)))
        }
    }
}

impl From<Rc<str>> for RowKey {
    #[inline]
    fn from(s: Rc<str>) -> Self {
        if s.len() <= INLINE_CAP {
            Self::new(&s)
        } else {
            Self(RowKeyRepr::Spilled(s))
        }
    }
}

impl From<Cow<'_, str>> for RowKey {
    #[inline]
    fn from(s: Cow<'_, str>) -> Self {
        Self::from_cow(s)
    }
}

impl From<RowKey> for String {
    #[inline]
    fn from(k: RowKey) -> Self {
        k.into_string()
    }
}

impl fmt::Debug for RowKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.as_str(), f)
    }
}

impl fmt::Display for RowKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self.as_str(), f)
    }
}

/// Set of inline [`RowKey`] values with ergonomic `insert(impl Into<RowKey>)` so callers holding
/// either [`RowKey`] or `String`/`&str` share compact inline storage.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct RowKeySet(HashSet<RowKey>);

impl RowKeySet {
    #[inline]
    #[doc(hidden)] pub fn insert(&mut self, key: impl Into<RowKey>) -> bool {
        self.0.insert(key.into())
    }


}

impl Deref for RowKeySet {
    type Target = HashSet<RowKey>;

    #[inline]
    fn deref(&self) -> &HashSet<RowKey> {
        &self.0
    }
}

impl DerefMut for RowKeySet {
    #[inline]
    fn deref_mut(&mut self) -> &mut HashSet<RowKey> {
        &mut self.0
    }
}

impl<'a> IntoIterator for &'a RowKeySet {
    type Item = &'a RowKey;
    type IntoIter = std::collections::hash_set::Iter<'a, RowKey>;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.0.iter()
    }
}

impl IntoIterator for RowKeySet {
    type Item = RowKey;
    type IntoIter = std::collections::hash_set::IntoIter<RowKey>;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.0.into_iter()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eq_str_and_eq_cover_short_inline_cold_and_spilled_lengths() {
        for len in [0usize, 1, 7, 8, 16, 17, INLINE_CAP, INLINE_CAP + 1, 64] {
            let s: String = (0..len).map(|i| (b'a' + (i % 26) as u8) as char).collect();
            let rk = RowKey::new(&s);
            assert_eq!(rk.is_inline(), len <= INLINE_CAP);
            assert!(rk.eq_str(&s));
            assert_eq!(rk, RowKey::new(&s));
            assert_eq!(rk, rk.clone());
            assert_eq!(rk.ptr_eq(&rk.clone()), len > INLINE_CAP);
            assert!(!rk.ptr_eq(&RowKey::new(&s)));

            let longer = format!("{s}!");
            assert!(!rk.eq_str(&longer));
            assert_ne!(rk, RowKey::new(&longer));
            if len > 0 {
                let shorter = &s[..len - 1];
                assert!(!rk.eq_str(shorter));
                assert_ne!(rk, RowKey::new(shorter));
                for pos in [0, len / 2, len - 1] {
                    let mut bytes = s.as_bytes().to_vec();
                    bytes[pos] ^= 0x01;
                    let diff = std::str::from_utf8(&bytes).unwrap();
                    assert!(!rk.eq_str(diff));
                    assert_ne!(rk, RowKey::new(diff));
                }
            }
        }
    }
}
