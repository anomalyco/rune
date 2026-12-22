//! Compact 8-byte reference-counted prehashed [`NodePath`].
//!
//! Replaces `Option<Rc<str>>` (`16 B` fat pointer) with a thin `Option<NonNull<PathHeader>>`
//! (`8 B` on 64-bit, `4 B` on 32-bit) pointing at a single `#[repr(C)]` heap allocation holding
//! `PathHeader` (`strong: Cell<usize>`, `len: u32`, `fx_hash: u32`) followed immediately by
//! `[u8; len]` UTF-8 bytes. Empty paths store `None` with zero heap allocation.

use std::alloc::{self, Layout};
use std::borrow::Borrow;
use std::cell::Cell;
use std::cmp::Ordering;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::ops::Deref;
use std::ptr::{self, NonNull};
use std::rc::Rc;

use super::pool::record_retired_path;

#[repr(C)]
struct PathHeader {
    strong: Cell<usize>,
    len: u32,
    fx_hash: u32,
}

#[inline]
fn path_layout(len: usize) -> Option<Layout> {
    let total = std::mem::size_of::<PathHeader>().checked_add(len)?;
    Layout::from_size_align(total, std::mem::align_of::<PathHeader>()).ok()
}

#[inline]
fn fx_hash_bytes(mut bytes: &[u8]) -> u32 {
    const K: u64 = 0x517c_c1b7_2722_0a95;
    let mut h = (bytes.len() as u64).wrapping_mul(K);
    while let Some((chunk, rest)) = bytes.split_first_chunk::<8>() {
        let word = u64::from_le_bytes(*chunk);
        h = (h.rotate_left(5) ^ word).wrapping_mul(K);
        bytes = rest;
    }
    if let Some((chunk, rest)) = bytes.split_first_chunk::<4>() {
        let word = u32::from_le_bytes(*chunk) as u64;
        h = (h.rotate_left(5) ^ word).wrapping_mul(K);
        bytes = rest;
    }
    for &b in bytes {
        h = (h.rotate_left(5) ^ (b as u64)).wrapping_mul(K);
    }
    ((h ^ (h >> 32)) as u32) | 1
}

/// Thin 8-byte reference-counted immutable node path, shared between `Node::path` and
/// `TreeState::path_ids` so each non-empty path string lives in a single heap allocation.
///
/// Empty paths (including `Node::moved_stub`) are stored as `None`, holding zero heap
/// allocations and zero reference counts.
#[repr(transparent)]
#[doc(hidden)] pub struct NodePath(Option<NonNull<PathHeader>>);

const _: () = assert!(std::mem::size_of::<NodePath>() == std::mem::size_of::<usize>());
#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<NodePath>() == 8);
#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<PathHeader>() == 16);

impl NodePath {
    /// Fixed heap header size (`16 B` on 64-bit, `12 B` on 32-bit) preceding the UTF-8 tail.
    #[doc(hidden)] pub const HEADER_BYTES: usize = std::mem::size_of::<PathHeader>();

    /// Zero-allocation, zero-refcount empty path for moved stubs and placeholder nodes.
    #[inline(always)]
    #[doc(hidden)] pub const fn empty() -> Self {
        Self(None)
    }

    #[inline]
    #[allow(unsafe_code)]
    fn alloc_non_empty(s: &str) -> NonNull<PathHeader> {
        debug_assert!(!s.is_empty());
        let len_u32 = u32::try_from(s.len()).expect("NodePath length exceeds u32::MAX");
        let layout = path_layout(s.len()).expect("NodePath allocation layout overflow");
        let fx_hash = fx_hash_bytes(s.as_bytes());
        // SAFETY: `s.len() > 0`, so `layout.size() >= HEADER_BYTES + 1 > 0`.
        let raw = unsafe { alloc::alloc(layout) };
        let Some(raw) = NonNull::new(raw) else {
            alloc::handle_alloc_error(layout);
        };
        let header = raw.cast::<PathHeader>();
        // SAFETY: `raw` is freshly allocated with `PathHeader` alignment and `HEADER_BYTES + s.len()`
        // writable bytes. Write the header and copy the UTF-8 tail from `raw` (full provenance).
        unsafe {
            header.as_ptr().write(PathHeader {
                strong: Cell::new(1),
                len: len_u32,
                fx_hash,
            });
            let tail = raw.as_ptr().add(Self::HEADER_BYTES);
            ptr::copy_nonoverlapping(s.as_ptr(), tail, s.len());
        }
        header
    }

    #[cfg_attr(not(target_arch = "wasm32"), inline(always))]
    #[allow(unsafe_code)]
    #[doc(hidden)] pub fn as_str(&self) -> &str {
        let Some(ptr) = self.0 else {
            return "";
        };
        // SAFETY: `ptr` owns a live `PathHeader` allocation for `&self` with `len` initialized
        // UTF-8 bytes immediately after the header. Derive the tail pointer directly from the raw
        // allocation pointer (never `&PathHeader`) to preserve strict provenance.
        unsafe {
            let len = (*ptr.as_ptr()).len as usize;
            let data = ptr.cast::<u8>().as_ptr().add(Self::HEADER_BYTES);
            std::str::from_utf8_unchecked(std::slice::from_raw_parts(data, len))
        }
    }

    #[inline]
    #[doc(hidden)] pub fn to_rc(&self) -> Rc<str> {
        Rc::from(self.as_str())
    }

    #[inline(always)]
    #[allow(unsafe_code)]
    #[doc(hidden)] pub fn strong_count(&self) -> usize {
        let Some(ptr) = self.0 else {
            return 0;
        };
        // SAFETY: `ptr` is a live `PathHeader` allocation owned by `&self`.
        unsafe { (*ptr.as_ptr()).strong.get() }
    }

    /// Precomputed 32-bit FxHash of the path bytes (`0` when empty, non-zero when non-empty).
    #[inline(always)]
    #[allow(unsafe_code)]
    #[allow(dead_code)]
    #[doc(hidden)] pub fn fx_hash(&self) -> u32 {
        let Some(ptr) = self.0 else {
            return 0;
        };
        // SAFETY: `ptr` is a live `PathHeader` allocation owned by `&self`.
        unsafe { (*ptr.as_ptr()).fx_hash }
    }

    #[inline(always)]
    #[doc(hidden)] pub fn ptr_addr(&self) -> Option<usize> {
        self.0.map(|ptr| ptr.addr().get())
    }
}

impl Clone for NodePath {
    #[inline]
    #[allow(unsafe_code)]
    fn clone(&self) -> Self {
        let Some(ptr) = self.0 else {
            return Self(None);
        };
        // SAFETY: `ptr` is a live `PathHeader` allocation owned by `&self`.
        let strong = unsafe { (*ptr.as_ptr()).strong.get() };
        if strong == usize::MAX {
            std::process::abort();
        }
        // SAFETY: `ptr` is a live `PathHeader` allocation owned by `&self` and `strong < usize::MAX`.
        unsafe {
            (*ptr.as_ptr()).strong.set(strong + 1);
        }
        Self(Some(ptr))
    }
}

impl Drop for NodePath {
    #[inline]
    fn drop(&mut self) {
        if self.0.is_some() {
            self.drop_heap();
        }
    }
}

impl NodePath {
    /// Outlined slow path for dropping a non-empty heap-allocated [`NodePath`].
    ///
    /// Kept out of line so container `drop_in_place` glue only emits the `Option` tag check
    /// instead of duplicating refcount updates, deallocation, and retired-path tracking.
    #[cold]
    #[inline(never)]
    #[allow(unsafe_code)]
    fn drop_heap(&mut self) {
        let Some(ptr) = self.0.take() else {
            return;
        };
        // SAFETY: `ptr` is a live `PathHeader` allocation owned by this `NodePath`.
        let strong = unsafe { (*ptr.as_ptr()).strong.get() };
        if strong == 1 {
            // SAFETY: `ptr` is a live `PathHeader` allocation whose `len` is immutable after init.
            let len = unsafe { (*ptr.as_ptr()).len as usize };
            let layout = path_layout(len).expect("NodePath deallocation layout");
            // SAFETY: `strong == 1` means this was the final strong owner, and `layout` matches
            // `alloc_non_empty` identically.
            unsafe {
                alloc::dealloc(ptr.cast::<u8>().as_ptr(), layout);
            }
            return;
        }
        // SAFETY: `ptr` is a live `PathHeader` allocation owned by this `NodePath` and `strong > 1`.
        unsafe {
            (*ptr.as_ptr()).strong.set(strong - 1);
        }
        // Surviving rebuilds hold >= 3 strong refs (`path_ids` + old + new); removals hold 1.
        // Only a drop from 2 -> 1 indicates a node just unmounted while still in `path_ids`.
        // The sibling owner keeps `ptr` live (`strong == 1`) while we copy only bytes + address.
        if strong == 2 {
            // SAFETY: `strong` is now 1 (held by the remaining owner), and `record_retired_path`
            // only copies bytes + address without touching any `NodePath`.
            let s = unsafe {
                let len = (*ptr.as_ptr()).len as usize;
                let data = ptr.cast::<u8>().as_ptr().add(Self::HEADER_BYTES);
                std::str::from_utf8_unchecked(std::slice::from_raw_parts(data, len))
            };
            record_retired_path(s, ptr.addr().get());
        }
    }
}

impl Default for NodePath {
    #[inline(always)]
    fn default() -> Self {
        Self::empty()
    }
}

impl Deref for NodePath {
    type Target = str;

    #[inline(always)]
    fn deref(&self) -> &str {
        self.as_str()
    }
}

impl AsRef<str> for NodePath {
    #[inline(always)]
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl Borrow<str> for NodePath {
    #[inline(always)]
    fn borrow(&self) -> &str {
        self.as_str()
    }
}

impl PartialEq for NodePath {
    #[cfg_attr(not(target_arch = "wasm32"), inline(always))]
    #[allow(unsafe_code)]
    fn eq(&self, other: &Self) -> bool {
        if self.0 == other.0 {
            return true;
        }
        let (Some(a), Some(b)) = (self.0, other.0) else {
            return false;
        };
        // SAFETY: both pointers are live `PathHeader` allocations for `&self`/`&other`.
        unsafe {
            let (ap, bp) = (a.as_ptr(), b.as_ptr());
            if (*ap).len != (*bp).len || (*ap).fx_hash != (*bp).fx_hash {
                return false;
            }
        }
        self.as_str() == other.as_str()
    }
}

impl Eq for NodePath {}

impl PartialOrd for NodePath {
    #[inline(always)]
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for NodePath {
    #[inline(always)]
    fn cmp(&self, other: &Self) -> Ordering {
        self.as_str().cmp(other.as_str())
    }
}

impl Hash for NodePath {
    #[inline(always)]
    fn hash<H: Hasher>(&self, state: &mut H) {
        // Must hash identically to `str::hash` to satisfy the `Borrow<str>` contract for every
        // `Hasher` implementation.
        self.as_str().hash(state);
    }
}

impl From<&str> for NodePath {
    #[inline]
    fn from(s: &str) -> Self {
        if s.is_empty() {
            Self(None)
        } else {
            Self(Some(Self::alloc_non_empty(s)))
        }
    }
}

impl From<String> for NodePath {
    #[inline]
    fn from(s: String) -> Self {
        Self::from(s.as_str())
    }
}

impl From<Rc<str>> for NodePath {
    #[inline]
    fn from(rc: Rc<str>) -> Self {
        Self::from(rc.as_ref())
    }
}

impl From<NodePath> for String {
    #[inline]
    fn from(p: NodePath) -> Self {
        p.as_str().to_owned()
    }
}

impl PartialEq<str> for NodePath {
    #[inline(always)]
    fn eq(&self, other: &str) -> bool {
        self.as_str() == other
    }
}

impl PartialEq<&str> for NodePath {
    #[inline(always)]
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == *other
    }
}

impl PartialEq<String> for NodePath {
    #[inline(always)]
    fn eq(&self, other: &String) -> bool {
        self.as_str() == other.as_str()
    }
}

impl PartialEq<NodePath> for &str {
    #[inline(always)]
    fn eq(&self, other: &NodePath) -> bool {
        *self == other.as_str()
    }
}

impl PartialEq<NodePath> for String {
    #[inline(always)]
    fn eq(&self, other: &NodePath) -> bool {
        self.as_str() == other.as_str()
    }
}

impl fmt::Display for NodePath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl fmt::Debug for NodePath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.as_str(), f)
    }
}
