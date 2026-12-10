//! Zero-allocation key trait ([`IntoMemoKey`]) and internal cache key types ([`DigestKey`],
//! [`EntryKey`]) for [`memo`](super::memo), [`region`](super::region), and
//! [`cached`](super::cached).

use std::borrow::Cow;
use std::rc::Rc;
use std::sync::Arc;

/// A key identifying an [`El::key`](crate::El::key), [`memo`](super::memo), or
/// [`region`](super::region) subtree without allocating on cache hits.
///
/// On a cache hit, Rune looks up the entry through [`memo_key_str`](Self::memo_key_str) and
/// reuses the cached `Rc<str>` key in O(1) with zero heap allocations.
/// [`into_rc_str`](Self::into_rc_str) is only called on a cache miss (or outside a view build).
pub trait IntoMemoKey {
    /// Borrows the key for cache lookup without allocating.
    fn memo_key_str(&self) -> &str;
    /// Converts the key into a shared `Rc<str>` on a cache miss.
    fn into_rc_str(self) -> Rc<str>;
}

impl IntoMemoKey for &str {
    #[inline]
    fn memo_key_str(&self) -> &str {
        self
    }

    #[inline]
    fn into_rc_str(self) -> Rc<str> {
        Rc::from(self)
    }
}

impl IntoMemoKey for &mut str {
    #[inline]
    fn memo_key_str(&self) -> &str {
        self
    }

    #[inline]
    fn into_rc_str(self) -> Rc<str> {
        let s: &str = self;
        Rc::from(s)
    }
}

impl IntoMemoKey for String {
    #[inline]
    fn memo_key_str(&self) -> &str {
        self
    }

    #[inline]
    fn into_rc_str(self) -> Rc<str> {
        Rc::from(self)
    }
}

impl IntoMemoKey for &String {
    #[inline]
    fn memo_key_str(&self) -> &str {
        self
    }

    #[inline]
    fn into_rc_str(self) -> Rc<str> {
        Rc::from(self.as_str())
    }
}

impl IntoMemoKey for Cow<'_, str> {
    #[inline]
    fn memo_key_str(&self) -> &str {
        self
    }

    #[inline]
    fn into_rc_str(self) -> Rc<str> {
        Rc::from(self)
    }
}

impl IntoMemoKey for &Cow<'_, str> {
    #[inline]
    fn memo_key_str(&self) -> &str {
        self
    }

    #[inline]
    fn into_rc_str(self) -> Rc<str> {
        let s: &str = self;
        Rc::from(s)
    }
}

impl IntoMemoKey for Rc<str> {
    #[inline]
    fn memo_key_str(&self) -> &str {
        self
    }

    #[inline]
    fn into_rc_str(self) -> Rc<str> {
        self
    }
}

impl IntoMemoKey for &Rc<str> {
    #[inline]
    fn memo_key_str(&self) -> &str {
        self
    }

    #[inline]
    fn into_rc_str(self) -> Rc<str> {
        Rc::clone(self)
    }
}

impl IntoMemoKey for Arc<str> {
    #[inline]
    fn memo_key_str(&self) -> &str {
        self
    }

    #[inline]
    fn into_rc_str(self) -> Rc<str> {
        let s: &str = &self;
        Rc::from(s)
    }
}

impl IntoMemoKey for &Arc<str> {
    #[inline]
    fn memo_key_str(&self) -> &str {
        self
    }

    #[inline]
    fn into_rc_str(self) -> Rc<str> {
        let s: &str = self;
        Rc::from(s)
    }
}

impl IntoMemoKey for Box<str> {
    #[inline]
    fn memo_key_str(&self) -> &str {
        self
    }

    #[inline]
    fn into_rc_str(self) -> Rc<str> {
        Rc::from(self)
    }
}

/// Type-erased one-shot key slot so `memo_inner` / `region_inner` / `prepare_step` stay
/// non-generic while deferring [`IntoMemoKey::into_rc_str`] until a cache miss.
pub(super) trait MemoKeySlot {
    fn as_str(&self) -> &str;
    fn take_rc(&mut self) -> Rc<str>;
}

impl<K: IntoMemoKey> MemoKeySlot for Option<K> {
    #[inline]
    fn as_str(&self) -> &str {
        self.as_ref().expect("memo key taken once").memo_key_str()
    }

    #[inline]
    fn take_rc(&mut self) -> Rc<str> {
        self.take().expect("memo key taken once").into_rc_str()
    }
}

/// Numeric key for a pure-data [`cached`](super::cached) entry in `MemoCache::digest_entries`,
/// eliminating `core::fmt` string formatting on cache lookups.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct DigestKey {
    /// `0` at root, else a domain-tagged 64-bit `FxHash` of the enclosing named memo path,
    /// parent `DigestKey`, or `RetainedRegion` id. Combined with the 128-bit `PairHasher`
    /// `(h1, h2)` digest, `virtual_row`, and per-scope `occ`, cross-scope collisions are
    /// negligible in practice while avoiding heap string keys.
    pub(super) scope: u64,
    pub(super) virtual_row: u64,
    pub(super) h1: u64,
    pub(super) h2: u64,
    pub(super) occ: u32,
}

/// Identifies an entry in either `MemoCache::entries` (named `memo` / `region`) or
/// `MemoCache::digest_entries` (numeric `cached`).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) enum EntryKey {
    Named(Rc<str>),
    Digest(DigestKey),
}

impl EntryKey {
    #[inline]
    pub(super) fn sort_len(&self) -> usize {
        match self {
            Self::Named(id) => id.len(),
            Self::Digest(_) => 0,
        }
    }
}
