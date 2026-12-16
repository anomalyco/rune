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
    /// Extracts an already-owned/shared `Rc<str>` without copying so [`El::key`](crate::El::key)
    /// preserves pointer identity; other key types return `Err(self)` so short keys are stored
    /// inline inside `ElKey` with zero heap allocations.
    #[doc(hidden)]
    #[inline]
    fn try_into_rc_str(self) -> Result<Rc<str>, Self>
    where
        Self: Sized,
    {
        Err(self)
    }
}

/// Implements [`IntoMemoKey`] for each `$ty`: `memo_key_str` derefs to `&str`, and
/// `into_rc_str` binds the key to `$key` and returns `$rc`.
macro_rules! into_memo_key {
    ($($ty:ty => |$key:ident| $rc:expr;)+) => {$(
        impl IntoMemoKey for $ty {
            #[inline]
            fn memo_key_str(&self) -> &str {
                self
            }

            #[inline]
            fn into_rc_str(self) -> Rc<str> {
                let $key: Self = self;
                $rc
            }
        }
    )+};
}

into_memo_key! {
    &str => |k| Rc::from(k);
    &mut str => |k| Rc::from(&*k);
    String => |k| Rc::from(k);
    &String => |k| Rc::from(k.as_str());
    Cow<'_, str> => |k| Rc::from(k);
    &Cow<'_, str> => |k| Rc::from(&**k);
    Arc<str> => |k| Rc::from(&*k);
    &Arc<str> => |k| Rc::from(&**k);
    Box<str> => |k| Rc::from(k);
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

    #[inline]
    fn try_into_rc_str(self) -> Result<Rc<str>, Self> {
        Ok(self)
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

    #[inline]
    fn try_into_rc_str(self) -> Result<Rc<str>, Self> {
        Ok(Rc::clone(self))
    }
}

/// Type-erased one-shot key slot so `memo_inner` / `region_inner` / `prepare_step` stay
/// non-generic while deferring [`IntoMemoKey::into_rc_str`] until a cache miss.
#[doc(hidden)] pub trait MemoKeySlot {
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
#[doc(hidden)] pub struct DigestKey {
    /// `0` at root, else a domain-tagged 64-bit `FxHash` of the enclosing named memo path,
    /// parent `DigestKey`, or `RetainedRegion` id. Combined with the 128-bit `PairHasher`
    /// `(h1, h2)` digest, `virtual_row`, and per-scope `occ`, cross-scope collisions are
    /// negligible in practice while avoiding heap string keys.
    #[doc(hidden)] pub scope: u64,
    pub virtual_row: u64,
    #[doc(hidden)] pub h1: u64,
    pub h2: u64,
    #[doc(hidden)] pub occ: u32,
}

/// Identifies an entry in either `MemoCache::entries` (named `memo` / `region`) or
/// `MemoCache::digest_entries` (numeric `cached`).
///
/// `Named` keys carry internal `\0`-prefixed scope segments for enclosing `RetainedRegion`s
/// (`\0r<id>/`), `virtual_rows` / `virtual_items` rows (`\0v<row>/`), and `cached()` scopes so
/// unprefixed named memos inside distinct virtual rows or tabs never collide; `public_memo_id`
/// strips those internal segments before exposing `ElementInfo::memo`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[doc(hidden)] pub enum EntryKey {
    Named(Rc<str>),
    Digest(DigestKey),
}

impl EntryKey {
    #[inline]
    #[doc(hidden)] pub fn sort_len(&self) -> usize {
        match self {
            Self::Named(id) => id.len(),
            Self::Digest(_) => 0,
        }
    }
}
