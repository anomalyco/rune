//! Compact inline-or-shared key for [`super::TextHighlight`].
//!
//! Stores UTF-8 keys up to `INLINE_CAP` bytes (`22` on 64-bit, `10` on 32-bit/`wasm32`) directly
//! inline with zero heap allocation, spilling longer keys to an `Arc<str>` so cloning a
//! [`super::TextHighlight`] never allocates on the heap (inline clones copy the small inline
//! buffer; spilled clones bump the refcount without copying key bytes) and keeps it `Send + Sync`.
//! Both `HighlightKey` and `Option<HighlightKey>` match `String` / `Option<String>` in size
//! (`24 B` on 64-bit, `12 B` on 32-bit/`wasm32`).

#![forbid(unsafe_code)]

use std::borrow::{Borrow, Cow};
use std::cmp::Ordering;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::ops::Deref;
use std::sync::Arc;

#[cfg(target_pointer_width = "64")]
const INLINE_CAP: usize = 22;
#[cfg(not(target_pointer_width = "64"))]
const INLINE_CAP: usize = 10;

#[derive(Clone)]
enum Repr {
    Inline { len: u8, buf: [u8; INLINE_CAP] },
    Shared(Arc<str>),
}

/// Compact key string for [`super::TextHighlight`].
///
/// Keys up to `22` UTF-8 bytes on 64-bit targets (`10` on 32-bit/`wasm32`) are stored inline with
/// zero heap allocation; longer keys share a single `Arc<str>` allocation. Cloning never allocates
/// on the heap: inline clones copy the small inline buffer, and spilled clones bump the refcount
/// without copying key bytes.
#[derive(Clone)]
pub struct HighlightKey(Repr);

const fn assert_send_sync<T: Send + Sync>() {}
const _: () = {
    assert!(size_of::<HighlightKey>() == size_of::<String>());
    assert!(size_of::<Option<HighlightKey>>() == size_of::<Option<String>>());
    assert_send_sync::<HighlightKey>();
};

impl HighlightKey {
    /// Creates a [`HighlightKey`] from `s`, storing it inline when it fits in inline capacity.
    #[inline]
    pub fn new(s: &str) -> Self {
        let len = s.len();
        if len <= INLINE_CAP {
            let mut buf = [0u8; INLINE_CAP];
            buf[..len].copy_from_slice(s.as_bytes());
            Self(Repr::Inline {
                len: len as u8,
                buf,
            })
        } else {
            Self(Repr::Shared(Arc::from(s)))
        }
    }

    /// Borrows this key as a `&str`.
    #[inline]
    pub fn as_str(&self) -> &str {
        match &self.0 {
            Repr::Inline { len, buf } => {
                std::str::from_utf8(&buf[..usize::from(*len).min(INLINE_CAP)]).unwrap_or_default()
            }
            Repr::Shared(s) => s,
        }
    }

    /// Heap payload bytes referenced by this key (`0` when inline, `len()` when stored in
    /// `Arc<str>`).
    #[inline]
    pub fn heap_bytes(&self) -> usize {
        match &self.0 {
            Repr::Inline { .. } => 0,
            Repr::Shared(s) => s.len(),
        }
    }

    #[cfg(test)]
    fn is_inline(&self) -> bool {
        matches!(self.0, Repr::Inline { .. })
    }

    #[cfg(test)]
    fn shared_arc(&self) -> Option<&Arc<str>> {
        match &self.0 {
            Repr::Inline { .. } => None,
            Repr::Shared(s) => Some(s),
        }
    }
}

impl Default for HighlightKey {
    #[inline]
    fn default() -> Self {
        Self(Repr::Inline {
            len: 0,
            buf: [0u8; INLINE_CAP],
        })
    }
}

impl Deref for HighlightKey {
    type Target = str;

    #[inline]
    fn deref(&self) -> &str {
        self.as_str()
    }
}

impl Borrow<str> for HighlightKey {
    #[inline]
    fn borrow(&self) -> &str {
        self.as_str()
    }
}

impl AsRef<str> for HighlightKey {
    #[inline]
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl fmt::Debug for HighlightKey {
    #[inline]
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.as_str(), f)
    }
}

impl fmt::Display for HighlightKey {
    #[inline]
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self.as_str(), f)
    }
}

impl PartialEq for HighlightKey {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        if let (Repr::Shared(a), Repr::Shared(b)) = (&self.0, &other.0)
            && Arc::ptr_eq(a, b)
        {
            return true;
        }
        self.as_str() == other.as_str()
    }
}

impl Eq for HighlightKey {}

impl PartialOrd for HighlightKey {
    #[inline]
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for HighlightKey {
    #[inline]
    fn cmp(&self, other: &Self) -> Ordering {
        self.as_str().cmp(other.as_str())
    }
}

impl Hash for HighlightKey {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.as_str().hash(state);
    }
}

impl PartialEq<str> for HighlightKey {
    #[inline]
    fn eq(&self, other: &str) -> bool {
        self.as_str() == other
    }
}

impl PartialEq<&str> for HighlightKey {
    #[inline]
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == *other
    }
}

impl PartialEq<String> for HighlightKey {
    #[inline]
    fn eq(&self, other: &String) -> bool {
        self.as_str() == other.as_str()
    }
}

impl From<&str> for HighlightKey {
    #[inline]
    fn from(s: &str) -> Self {
        Self::new(s)
    }
}

impl From<String> for HighlightKey {
    #[inline]
    fn from(s: String) -> Self {
        if s.len() <= INLINE_CAP {
            Self::new(&s)
        } else {
            Self(Repr::Shared(Arc::from(s)))
        }
    }
}

impl From<&String> for HighlightKey {
    #[inline]
    fn from(s: &String) -> Self {
        Self::new(s.as_str())
    }
}

impl From<Cow<'_, str>> for HighlightKey {
    #[inline]
    fn from(s: Cow<'_, str>) -> Self {
        match s {
            Cow::Borrowed(b) => Self::new(b),
            Cow::Owned(o) => Self::from(o),
        }
    }
}

impl From<Box<str>> for HighlightKey {
    #[inline]
    fn from(s: Box<str>) -> Self {
        if s.len() <= INLINE_CAP {
            Self::new(&s)
        } else {
            Self(Repr::Shared(Arc::from(s)))
        }
    }
}

impl From<Arc<str>> for HighlightKey {
    #[inline]
    fn from(s: Arc<str>) -> Self {
        if s.len() <= INLINE_CAP {
            Self::new(&s)
        } else {
            Self(Repr::Shared(s))
        }
    }
}

impl From<&Arc<str>> for HighlightKey {
    #[inline]
    fn from(s: &Arc<str>) -> Self {
        if s.len() <= INLINE_CAP {
            Self::new(s)
        } else {
            Self(Repr::Shared(Arc::clone(s)))
        }
    }
}

#[cfg(test)]
#[path = "highlight_key_tests.rs"]
mod tests;
