//! Zero-dependency inline-optimized immutable string (`<= 23` bytes inline, `Arc<str>` above).

use std::borrow::Borrow;
use std::cmp::Ordering;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::ops::Deref;
use std::sync::Arc;

/// Maximum UTF-8 byte length stored inline without heap allocation.
pub const INLINE_CAP: usize = 23;

#[derive(Clone)]
enum Repr {
    Inline { len: u8, buf: [u8; INLINE_CAP] },
    Heap(Arc<str>),
}

/// Immutable string storing up to 23 UTF-8 bytes inline with `O(1)` cloning via `Arc<str>`.
#[derive(Clone)]
pub struct SmolStr(Repr);

impl SmolStr {
    /// Creates a [`SmolStr`] from a string slice (inline when `text.len() <= 23`).
    #[inline]
    pub fn new(text: impl AsRef<str>) -> Self {
        let s = text.as_ref();
        if s.len() <= INLINE_CAP {
            Self::new_inline(s)
        } else {
            Self(Repr::Heap(Arc::from(s)))
        }
    }

    /// Creates an inline [`SmolStr`] in `const` contexts.
    ///
    /// # Panics
    /// Panics if `text.len() > 23`.
    #[inline]
    pub const fn new_inline(text: &str) -> Self {
        let bytes = text.as_bytes();
        assert!(bytes.len() <= INLINE_CAP, "SmolStr::new_inline exceeds 23-byte inline capacity");
        let mut buf = [0u8; INLINE_CAP];
        let mut i = 0;
        while i < bytes.len() {
            buf[i] = bytes[i];
            i += 1;
        }
        Self(Repr::Inline { len: bytes.len() as u8, buf })
    }

    /// Creates a [`SmolStr`] from a static string slice.
    #[inline]
    pub fn new_static(text: &'static str) -> Self {
        Self::new(text)
    }

    /// Borrows the underlying UTF-8 string slice.
    #[inline]
    pub fn as_str(&self) -> &str {
        match &self.0 {
            Repr::Inline { len, buf } => {
                std::str::from_utf8(&buf[..usize::from(*len)]).expect("SmolStr inline bytes are valid UTF-8")
            }
            Repr::Heap(arc) => arc.as_ref(),
        }
    }

    /// Returns the length in UTF-8 bytes.
    #[inline]
    pub fn len(&self) -> usize {
        match &self.0 {
            Repr::Inline { len, .. } => usize::from(*len),
            Repr::Heap(arc) => arc.len(),
        }
    }

    /// Returns `true` if the string is empty.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl Default for SmolStr {
    #[inline]
    fn default() -> Self {
        Self::new_inline("")
    }
}

impl Deref for SmolStr {
    type Target = str;

    #[inline]
    fn deref(&self) -> &str {
        self.as_str()
    }
}

impl AsRef<str> for SmolStr {
    #[inline]
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl Borrow<str> for SmolStr {
    #[inline]
    fn borrow(&self) -> &str {
        self.as_str()
    }
}

impl fmt::Debug for SmolStr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.as_str(), f)
    }
}

impl fmt::Display for SmolStr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self.as_str(), f)
    }
}

impl PartialEq for SmolStr {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.as_str() == other.as_str()
    }
}

impl Eq for SmolStr {}

impl PartialEq<str> for SmolStr {
    #[inline]
    fn eq(&self, other: &str) -> bool {
        self.as_str() == other
    }
}

impl PartialEq<&str> for SmolStr {
    #[inline]
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == *other
    }
}

impl PartialEq<String> for SmolStr {
    #[inline]
    fn eq(&self, other: &String) -> bool {
        self.as_str() == other.as_str()
    }
}

impl PartialOrd for SmolStr {
    #[inline]
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for SmolStr {
    #[inline]
    fn cmp(&self, other: &Self) -> Ordering {
        self.as_str().cmp(other.as_str())
    }
}

impl Hash for SmolStr {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.as_str().hash(state);
    }
}

impl From<&str> for SmolStr {
    #[inline]
    fn from(s: &str) -> Self {
        Self::new(s)
    }
}

impl From<String> for SmolStr {
    #[inline]
    fn from(s: String) -> Self {
        if s.len() <= INLINE_CAP {
            Self::new_inline(&s)
        } else {
            Self(Repr::Heap(Arc::from(s)))
        }
    }
}

impl From<Box<str>> for SmolStr {
    #[inline]
    fn from(s: Box<str>) -> Self {
        if s.len() <= INLINE_CAP {
            Self::new_inline(&s)
        } else {
            Self(Repr::Heap(Arc::from(s)))
        }
    }
}

impl From<Arc<str>> for SmolStr {
    #[inline]
    fn from(s: Arc<str>) -> Self {
        Self(Repr::Heap(s))
    }
}

impl From<SmolStr> for String {
    #[inline]
    fn from(s: SmolStr) -> Self {
        s.as_str().to_owned()
    }
}