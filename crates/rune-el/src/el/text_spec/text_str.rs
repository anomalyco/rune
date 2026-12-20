//! Zero-allocation string storage ([`TextStr`]) for `TextSpec::content`.
//!
//! Matches `String`'s stack size (`24` bytes on 64-bit, `12` bytes on 32-bit/`wasm32`), keeping
//! `TextSpec` at its locked 112-byte size while eliminating per-build heap allocations for
//! `'static` slices, shared `Rc<str>` handles, and short inline strings.

use std::borrow::{Borrow, Cow};
use std::cmp::Ordering;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::ops::Deref;
use std::rc::Rc;

use rune_core::wipe::wipe_bytes;

#[cfg(target_pointer_width = "64")]
#[doc(hidden)] pub const INLINE_CAP: usize = 22;
#[cfg(not(target_pointer_width = "64"))]
#[doc(hidden)] pub const INLINE_CAP: usize = 10;

/// Opaque inline UTF-8 storage carried by [`TextStr::Inline`].
///
/// Intentionally not `Copy` so `.secure()` zeroization never leaves implicit stack duplicates.
#[derive(Clone)]
pub struct InlineTextStr {
    len: u8,
    buf: [u8; INLINE_CAP],
}

impl InlineTextStr {
    #[inline]
    fn from_short(s: &str) -> Self {
        debug_assert!(s.len() <= INLINE_CAP);
        let mut buf = [0u8; INLINE_CAP];
        buf[..s.len()].copy_from_slice(s.as_bytes());
        Self { len: s.len() as u8, buf }
    }

    /// Borrows the inline UTF-8 bytes without re-validating UTF-8.
    #[inline]
    pub fn as_bytes(&self) -> &[u8] {
        &self.buf[..self.len()]
    }

    /// Returns the length of the inline string in UTF-8 bytes.
    #[inline]
    pub fn len(&self) -> usize {
        (self.len as usize).min(INLINE_CAP)
    }

    /// Returns `true` if the inline string has a byte length of zero.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Borrows the inline UTF-8 string slice.
    #[inline]
    pub fn as_str(&self) -> &str {
        std::str::from_utf8(self.as_bytes()).unwrap_or("")
    }

    #[inline]
    fn wipe(&mut self) {
        wipe_bytes(&mut self.buf);
        self.len = 0;
    }
}

impl fmt::Debug for InlineTextStr {
    #[inline]
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.as_str(), f)
    }
}

/// Compact string storage for `TextSpec::content`.
///
/// Exact same stack footprint as `String` (`24` bytes on 64-bit, `12` bytes on 32-bit/`wasm32`),
/// while avoiding heap allocation for `'static` slices ([`TextStr::Static`]), shared `Rc<str>`
/// handles ([`TextStr::Shared`]), and short strings up to 22 UTF-8 bytes on 64-bit (10 on 32-bit)
/// stored inline ([`TextStr::Inline`]).
pub enum TextStr {
    /// Zero-allocation `'static` string slice.
    Static(&'static str),
    /// Zero-allocation, O(1)-clone reference-counted string.
    ///
    /// Shared `Rc<str>` allocations are immutable and cannot be volatile-zeroized in place under
    /// `#![forbid(unsafe_code)]`; do not pass secret text as `Rc<str>` to `El::secure` (pass an
    /// owned `String` instead).
    Shared(Rc<str>),
    /// Exact-fit heap-owned string slice.
    Owned(Box<str>),
    /// Inline UTF-8 bytes for short strings (`len <= 22` on 64-bit, `<= 10` on 32-bit).
    Inline(InlineTextStr),
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<TextStr>() == 24);
#[cfg(target_pointer_width = "32")]
const _: () = assert!(std::mem::size_of::<TextStr>() == 12);

impl TextStr {
    /// Empty zero-allocation string.
    pub const EMPTY: Self = Self::Static("");

    /// Wraps a `'static` string slice with zero heap allocation regardless of length.
    #[inline]
    pub const fn from_static(s: &'static str) -> Self {
        Self::Static(s)
    }

    /// Formats `args` directly into a compact [`TextStr`] without an intermediate `String`:
    /// literal `format_args!` slices stay [`TextStr::Static`], formatted outputs up to 22 UTF-8
    /// bytes on 64-bit (10 on 32-bit) write straight into [`TextStr::Inline`] on the stack with
    /// zero heap allocations, outputs up to 96 bytes reuse pooled exact-capacity buffers from
    /// `EL_POOL`, and only outputs above 96 bytes fall back to a heap `String`. Returns
    /// [`Self::EMPTY`] without panicking if a `Display` implementation returns `Err(fmt::Error)`.
    #[inline]
    pub fn from_args(args: fmt::Arguments<'_>) -> Self {
        if let Some(s) = args.as_str() {
            return if s.is_empty() { Self::EMPTY } else { Self::Static(s) };
        }
        Self::from_args_slow(args)
    }

    fn from_args_slow(args: fmt::Arguments<'_>) -> Self {
        struct Writer {
            stack: [u8; crate::el::pool::MAX_EXACT_STR_BUF_LEN],
            len: usize,
            overflow: Option<String>,
        }

        impl fmt::Write for Writer {
            #[inline]
            fn write_str(&mut self, s: &str) -> fmt::Result {
                if let Some(owned) = &mut self.overflow {
                    owned.push_str(s);
                    return Ok(());
                }
                let next = self.len.saturating_add(s.len());
                if next <= self.stack.len() {
                    self.stack[self.len..next].copy_from_slice(s.as_bytes());
                    self.len = next;
                    return Ok(());
                }
                let mut owned = String::with_capacity(next);
                if let Ok(prefix) = std::str::from_utf8(&self.stack[..self.len]) {
                    owned.push_str(prefix);
                }
                owned.push_str(s);
                self.overflow = Some(owned);
                Ok(())
            }
        }

        let mut w = Writer {
            stack: [0u8; crate::el::pool::MAX_EXACT_STR_BUF_LEN],
            len: 0,
            overflow: None,
        };
        if fmt::write(&mut w, args).is_err() {
            return Self::EMPTY;
        }
        if let Some(owned) = w.overflow {
            return if owned.is_empty() {
                Self::EMPTY
            } else {
                Self::Owned(owned.into_boxed_str())
            };
        }
        if w.len == 0 {
            Self::EMPTY
        } else if w.len <= INLINE_CAP {
            let mut buf = [0u8; INLINE_CAP];
            buf[..w.len].copy_from_slice(&w.stack[..w.len]);
            Self::Inline(InlineTextStr { len: w.len as u8, buf })
        } else {
            match std::str::from_utf8(&w.stack[..w.len]) {
                Ok(s) => Self::Owned(crate::el::pool::alloc_exact_boxed_str(s)),
                Err(_) => unreachable!("TextStr::from_args only appends valid UTF-8 &str slices"),
            }
        }
    }

    /// Wraps a shared `Rc<str>` with zero heap allocation and O(1) clones (`EMPTY` when empty).
    ///
    /// Because `Rc<str>` is shared and immutable (and cannot be volatile-zeroized in place under
    /// `#![forbid(unsafe_code)]`), do not pass secret text as `Rc<str>` to `El::secure`; pass an
    /// owned `String` instead.
    #[inline]
    pub fn from_shared(s: Rc<str>) -> Self {
        if s.is_empty() { Self::EMPTY } else { Self::Shared(s) }
    }

    /// Allocates a dedicated heap-owned copy (empty strings stay [`Self::EMPTY`]).
    #[inline]
    #[doc(hidden)] pub fn owned_from_str(s: &str) -> Self {
        if s.is_empty() { Self::EMPTY } else { Self::Owned(Box::from(s)) }
    }

    /// Borrows the underlying UTF-8 string slice.
    #[inline]
    pub fn as_str(&self) -> &str {
        match self {
            Self::Static(s) => s,
            Self::Shared(rc) => rc,
            Self::Owned(b) => b,
            Self::Inline(inline) => inline.as_str(),
        }
    }

    /// Borrows the underlying UTF-8 bytes without re-validating inline storage.
    #[inline]
    pub fn as_bytes(&self) -> &[u8] {
        match self {
            Self::Static(s) => s.as_bytes(),
            Self::Shared(rc) => rc.as_bytes(),
            Self::Owned(b) => b.as_bytes(),
            Self::Inline(inline) => inline.as_bytes(),
        }
    }

    /// Returns the length of this string in UTF-8 bytes without re-validating inline storage.
    #[inline]
    pub fn len(&self) -> usize {
        match self {
            Self::Static(s) => s.len(),
            Self::Shared(rc) => rc.len(),
            Self::Owned(b) => b.len(),
            Self::Inline(inline) => inline.len(),
        }
    }

    /// Returns `true` if this string has a byte length of zero.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Heap byte capacity uniquely owned by this `TextStr` (`0` for `Static`, `Inline`, or shared
    /// `Rc<str>` with `strong_count > 1`).
    #[inline]
    pub fn capacity(&self) -> usize {
        match self {
            Self::Static(_) | Self::Inline(_) => 0,
            Self::Shared(rc) => if Rc::strong_count(rc) == 1 { rc.len() } else { 0 },
            Self::Owned(b) => b.len(),
        }
    }

    /// No-op: every heap-backed [`TextStr`] variant is already exact-fit.
    #[inline]
    pub fn shrink_to_fit(&mut self) {}

    /// Estimated heap bytes attributable to this `TextStr` (`0` for `Static`/`Inline`,
    /// `len / strong_count` for `Shared`, `len` for `Owned`).
    #[inline]
    pub fn heap_bytes(&self) -> usize {
        match self {
            Self::Static(_) | Self::Inline(_) => 0,
            Self::Shared(rc) => rc.len() / Rc::strong_count(rc),
            Self::Owned(b) => b.len(),
        }
    }

    /// Retained heap bytes deduplicating shared `Rc<str>` allocations through `seen`.
    #[inline]
    #[doc(hidden)] pub fn retained_bytes(&self, seen: &mut rune_core::HashSet<usize>) -> usize {
        match self {
            Self::Static(_) | Self::Inline(_) => 0,
            Self::Owned(b) => b.len(),
            Self::Shared(rc) => {
                let rc_hdr = 2 * std::mem::size_of::<usize>();
                if Rc::strong_count(rc) == 1 || seen.insert((Rc::as_ptr(rc) as *const u8).addr()) {
                    rc_hdr.saturating_add(rc.len())
                } else {
                    0
                }
            }
        }
    }

    /// Converts into an owned `String`, reusing the heap buffer zero-copy when [`Self::Owned`].
    #[inline]
    pub fn into_string(self) -> String {
        match self {
            Self::Static(s) => s.to_owned(),
            Self::Shared(rc) => rc.as_ref().to_owned(),
            Self::Owned(b) => String::from(b),
            Self::Inline(inline) => inline.as_str().to_owned(),
        }
    }

    /// Ensures non-empty content lives in a uniquely owned heap buffer so `.secure()` wiping
    /// zeroizes and releases a dedicated allocation. Wipes any `Inline` bytes in place before
    /// overwriting `*self` so no secret bytes survive in enum padding.
    #[doc(hidden)] pub fn materialize_owned(&mut self) {
        if matches!(self, Self::Owned(_)) {
            return;
        }
        let next = {
            let s = self.as_str();
            if s.is_empty() { Self::EMPTY } else { Self::Owned(Box::from(s)) }
        };
        if let Self::Inline(inline) = self {
            inline.wipe();
        }
        *self = next;
    }

    /// Volatile-zeroizes any uniquely owned buffer (wiping `Inline` bytes in place before
    /// overwriting `*self`) and resets to [`Self::EMPTY`].
    #[doc(hidden)] pub fn wipe(&mut self) {
        if let Self::Inline(inline) = self {
            inline.wipe();
        }
        if let Self::Owned(b) = std::mem::replace(self, Self::EMPTY) {
            drop(crate::edit::Wiped(String::from(b)));
        }
    }

    /// Whether this string is backed by a `'static` slice.
    #[inline]
    pub fn is_static(&self) -> bool { matches!(self, Self::Static(_)) }

    /// Whether this string is backed by a shared `Rc<str>`.
    #[inline]
    pub fn is_shared(&self) -> bool { matches!(self, Self::Shared(_)) }

    /// Whether this string is stored inline without a heap allocation.
    #[inline]
    pub fn is_inline(&self) -> bool { matches!(self, Self::Inline(_)) }

    /// Returns the underlying `Rc<str>` when [`Self::Shared`].
    #[inline]
    pub fn as_shared(&self) -> Option<&Rc<str>> {
        match self {
            Self::Shared(rc) => Some(rc),
            _ => None,
        }
    }
}

impl Default for TextStr {
    #[inline]
    fn default() -> Self { Self::EMPTY }
}

impl Clone for TextStr {
    #[inline]
    fn clone(&self) -> Self {
        match self {
            Self::Static(s) => Self::Static(s),
            Self::Shared(rc) => Self::Shared(Rc::clone(rc)),
            Self::Owned(b) => Self::Owned(crate::el::pool::alloc_exact_boxed_str(b)),
            Self::Inline(inline) => Self::Inline(inline.clone()),
        }
    }
}

impl Deref for TextStr {
    type Target = str;
    #[inline(always)]
    fn deref(&self) -> &str { self.as_str() }
}

impl AsRef<str> for TextStr {
    #[inline(always)]
    fn as_ref(&self) -> &str { self.as_str() }
}

impl AsRef<[u8]> for TextStr {
    #[inline(always)]
    fn as_ref(&self) -> &[u8] { self.as_bytes() }
}

impl Borrow<str> for TextStr {
    #[inline(always)]
    fn borrow(&self) -> &str { self.as_str() }
}

impl PartialEq for TextStr {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Inline(a), Self::Inline(b)) => {
                debug_assert!(a.buf[a.len()..].iter().all(|&x| x == 0));
                debug_assert!(b.buf[b.len()..].iter().all(|&x| x == 0));
                a.len == b.len && a.buf == b.buf
            }
            (Self::Shared(a), Self::Shared(b)) if Rc::ptr_eq(a, b) => true,
            (Self::Static(a), Self::Static(b)) if std::ptr::eq(*a, *b) => true,
            _ => self.as_bytes() == other.as_bytes(),
        }
    }
}

impl Eq for TextStr {}

impl PartialOrd for TextStr {
    #[inline]
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> { Some(self.cmp(other)) }
}

impl Ord for TextStr {
    #[inline]
    fn cmp(&self, other: &Self) -> Ordering { self.as_bytes().cmp(other.as_bytes()) }
}

impl Hash for TextStr {
    // Delegate to `str::hash` (not `[u8]::hash`) so `Borrow<str>` stays valid across all `Hasher`s.
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) { self.as_str().hash(state); }
}

impl fmt::Display for TextStr {
    #[inline]
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str(self.as_str()) }
}

impl fmt::Debug for TextStr {
    #[inline]
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { fmt::Debug::fmt(self.as_str(), f) }
}

impl PartialEq<str> for TextStr {
    #[inline]
    fn eq(&self, other: &str) -> bool { self.as_bytes() == other.as_bytes() }
}
impl PartialEq<&str> for TextStr {
    #[inline]
    fn eq(&self, other: &&str) -> bool { self.as_bytes() == other.as_bytes() }
}
impl PartialEq<TextStr> for str {
    #[inline]
    fn eq(&self, other: &TextStr) -> bool { self.as_bytes() == other.as_bytes() }
}
impl PartialEq<TextStr> for &str {
    #[inline]
    fn eq(&self, other: &TextStr) -> bool { self.as_bytes() == other.as_bytes() }
}
impl PartialEq<String> for TextStr {
    #[inline]
    fn eq(&self, other: &String) -> bool { self.as_bytes() == other.as_bytes() }
}
impl PartialEq<TextStr> for String {
    #[inline]
    fn eq(&self, other: &TextStr) -> bool { self.as_bytes() == other.as_bytes() }
}
impl PartialEq<Cow<'_, str>> for TextStr {
    #[inline]
    fn eq(&self, other: &Cow<'_, str>) -> bool { self.as_bytes() == other.as_bytes() }
}
impl PartialEq<TextStr> for Cow<'_, str> {
    #[inline]
    fn eq(&self, other: &TextStr) -> bool { self.as_bytes() == other.as_bytes() }
}
impl PartialEq<Rc<str>> for TextStr {
    #[inline]
    fn eq(&self, other: &Rc<str>) -> bool {
        match self {
            Self::Shared(rc) if Rc::ptr_eq(rc, other) => true,
            _ => self.as_bytes() == other.as_bytes(),
        }
    }
}
impl PartialEq<TextStr> for Rc<str> {
    #[inline]
    fn eq(&self, other: &TextStr) -> bool { other == self }
}

impl From<&str> for TextStr {
    #[inline]
    fn from(s: &str) -> Self {
        if s.is_empty() {
            Self::EMPTY
        } else if s.len() <= INLINE_CAP {
            Self::Inline(InlineTextStr::from_short(s))
        } else {
            Self::Owned(crate::el::pool::alloc_exact_boxed_str(s))
        }
    }
}
impl From<&mut str> for TextStr {
    #[inline]
    fn from(s: &mut str) -> Self { Self::from(&*s) }
}
impl From<String> for TextStr {
    fn from(s: String) -> Self {
        if s.is_empty() {
            if s.capacity() > 0 {
                drop(crate::edit::Wiped(s));
            }
            Self::EMPTY
        } else if s.len() <= INLINE_CAP {
            let inline = Self::Inline(InlineTextStr::from_short(s.as_str()));
            if s.capacity() > 0 {
                drop(crate::edit::Wiped(s));
            }
            inline
        } else if s.capacity() > s.len() {
            let boxed = crate::el::pool::alloc_exact_boxed_str(s.as_str());
            drop(crate::edit::Wiped(s));
            Self::Owned(boxed)
        } else {
            Self::Owned(s.into_boxed_str())
        }
    }
}
impl From<&String> for TextStr {
    #[inline]
    fn from(s: &String) -> Self { Self::from(s.as_str()) }
}
impl From<Box<str>> for TextStr {
    #[inline]
    fn from(s: Box<str>) -> Self { if s.is_empty() { Self::EMPTY } else { Self::Owned(s) } }
}
impl From<Rc<str>> for TextStr {
    #[inline]
    fn from(s: Rc<str>) -> Self { Self::from_shared(s) }
}
impl From<&Rc<str>> for TextStr {
    #[inline]
    fn from(s: &Rc<str>) -> Self { Self::from_shared(Rc::clone(s)) }
}
impl From<Cow<'_, str>> for TextStr {
    #[inline]
    fn from(s: Cow<'_, str>) -> Self {
        match s {
            Cow::Borrowed(b) => Self::from(b),
            Cow::Owned(o) => Self::from(o),
        }
    }
}
impl From<char> for TextStr {
    #[inline]
    fn from(c: char) -> Self {
        let mut buf = [0u8; 4];
        Self::Inline(InlineTextStr::from_short(c.encode_utf8(&mut buf)))
    }
}
impl From<fmt::Arguments<'_>> for TextStr {
    #[inline]
    fn from(args: fmt::Arguments<'_>) -> Self { Self::from_args(args) }
}
impl From<TextStr> for String {
    #[inline]
    fn from(s: TextStr) -> Self { s.into_string() }
}

/// Types that convert into [`TextStr`] for [`text`](crate::text()), [`rich`](crate::rich),
/// [`rich_shared`](crate::rich_shared), and [`El::set_content`](crate::El::set_content).
///
/// Short `&str` slices and `String`s (`<= 22` UTF-8 bytes on 64-bit, `<= 10` on 32-bit), `Rc<str>`, `&Rc<str>`,
/// `TextStr::Static`, and `char` convert without allocating on the heap.
pub trait IntoTextStr {
    /// Converts `self` into a compact [`TextStr`].
    fn into_text_str(self) -> TextStr;
}

impl IntoTextStr for TextStr {
    #[inline]
    fn into_text_str(self) -> TextStr { self }
}
impl IntoTextStr for &TextStr {
    #[inline]
    fn into_text_str(self) -> TextStr { self.clone() }
}
impl IntoTextStr for &str {
    #[inline]
    fn into_text_str(self) -> TextStr { TextStr::from(self) }
}
impl IntoTextStr for &mut str {
    #[inline]
    fn into_text_str(self) -> TextStr { TextStr::from(&*self) }
}
impl IntoTextStr for String {
    #[inline]
    fn into_text_str(self) -> TextStr { TextStr::from(self) }
}
impl IntoTextStr for &String {
    #[inline]
    fn into_text_str(self) -> TextStr { TextStr::from(self.as_str()) }
}
impl IntoTextStr for Box<str> {
    #[inline]
    fn into_text_str(self) -> TextStr { TextStr::from(self) }
}
impl IntoTextStr for Rc<str> {
    #[inline]
    fn into_text_str(self) -> TextStr { TextStr::from_shared(self) }
}
impl IntoTextStr for &Rc<str> {
    #[inline]
    fn into_text_str(self) -> TextStr { TextStr::from_shared(Rc::clone(self)) }
}
impl IntoTextStr for Cow<'_, str> {
    #[inline]
    fn into_text_str(self) -> TextStr { TextStr::from(self) }
}
impl IntoTextStr for char {
    #[inline]
    fn into_text_str(self) -> TextStr { TextStr::from(self) }
}
impl IntoTextStr for fmt::Arguments<'_> {
    #[inline]
    fn into_text_str(self) -> TextStr { TextStr::from_args(self) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_zero_padded(s: &TextStr) {
        if let TextStr::Inline(inline) = s {
            assert!(
                inline.buf[inline.len()..].iter().all(|&b| b == 0),
                "InlineTextStr trailing bytes must be zero for len={}",
                inline.len()
            );
        }
    }

    #[test]
    fn inline_text_str_zero_padding_and_eq() {
        const ALPHA: &str = "abcdefghijklmnopqrstuvwxyz012345";

        let empty_inline = TextStr::Inline(InlineTextStr::from_short(""));
        assert_zero_padded(&empty_inline);
        assert_eq!(empty_inline, TextStr::EMPTY);
        assert_eq!(empty_inline, TextStr::Inline(InlineTextStr::from_short("")));

        for len in 1..=32usize {
            let slice = &ALPHA[..len];
            let from_ref = TextStr::from(slice);
            let from_owned = TextStr::from(String::from(slice));
            let from_fmt = TextStr::from_args(format_args!("{slice}"));
            let mid = len / 2;
            let from_split = TextStr::from_args(format_args!("{}{}", &slice[..mid], &slice[mid..]));
            let cloned = from_ref.clone();
            assert_eq!(from_ref.is_inline(), len <= INLINE_CAP);
            assert_eq!(from_fmt.is_inline(), len <= INLINE_CAP);
            assert_eq!(from_split.is_inline(), len <= INLINE_CAP);

            for candidate in [&from_ref, &from_owned, &from_fmt, &from_split, &cloned] {
                assert_zero_padded(candidate);
                assert_eq!(*candidate, from_ref);
                assert_eq!(*candidate, TextStr::from_static(slice));
                assert_eq!(*candidate, TextStr::owned_from_str(slice));
                assert_eq!(*candidate, TextStr::from_shared(Rc::from(slice)));
            }

            let shorter = TextStr::from(&ALPHA[..len - 1]);
            assert_ne!(from_ref, shorter);

            let mut bytes = slice.as_bytes().to_vec();
            for pos in [0, len / 2, len - 1] {
                bytes[pos] = if bytes[pos] == b'Z' { b'Y' } else { b'Z' };
                let diff = TextStr::from(std::str::from_utf8(&bytes).unwrap());
                assert_zero_padded(&diff);
                assert_ne!(from_ref, diff);
                bytes[pos] = slice.as_bytes()[pos];
            }
        }

        for ch in ['a', 'é', '中', '🦀'] {
            let s = TextStr::from(ch);
            assert!(s.is_inline());
            assert_zero_padded(&s);
        }

        let mut wiped = InlineTextStr::from_short(&ALPHA[..INLINE_CAP]);
        wiped.wipe();
        assert_eq!(wiped.len(), 0);
        assert!(wiped.buf.iter().all(|&b| b == 0));
        assert_eq!(TextStr::Inline(wiped), empty_inline);
    }
}
