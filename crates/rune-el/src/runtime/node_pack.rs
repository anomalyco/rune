//! Compact representations for [`super::Node`] fields: thin 8-byte prehashed paths,
//! 4-byte optional parent indices, and boxed per-text-node layout state.

use std::fmt;
use std::hash::{Hash, Hasher};
use std::rc::Rc;


#[doc(hidden)] pub mod path;
mod pool;
#[doc(hidden)] pub use pool::{NODES_GAUGE, RetiredPathBatch};
pub use path::NodePath;
#[cfg(target_pointer_width = "64")]
const NODE_KEY_INLINE_CAP: usize = 15;
#[cfg(not(target_pointer_width = "64"))]
const NODE_KEY_INLINE_CAP: usize = 7;

const NODE_KEY_TAG_INLINE: u8 = 0x80;
const NODE_KEY_TAG_NONE: u8 = 0xFF;

#[cfg(target_endian = "little")]
#[repr(C)]
#[derive(Clone, Copy)]
struct SharedKeyRaw {
    ptr: *const u8,
    len: usize,
}

#[cfg(target_endian = "little")]
#[repr(C)]
#[derive(Clone, Copy)]
struct InlineKeyRaw {
    buf: [u8; NODE_KEY_INLINE_CAP],
    tag: u8,
}

#[cfg(target_endian = "big")]
#[repr(C)]
#[derive(Clone, Copy)]
struct SharedKeyRaw {
    len: usize,
    ptr: *const u8,
}

#[cfg(target_endian = "big")]
#[repr(C)]
#[derive(Clone, Copy)]
struct InlineKeyRaw {
    tag: u8,
    buf: [u8; NODE_KEY_INLINE_CAP],
}

#[repr(C)]
union NodeKeyRepr {
    shared: SharedKeyRaw,
    inline: InlineKeyRaw,
}

/// Compact optional node key (`16 B` on 64-bit, `8 B` on 32-bit/`wasm32` — exact same size and
/// alignment as `Option<Rc<str>>`).
///
/// Stores `None`, short UTF-8 keys up to [`NODE_KEY_INLINE_CAP`] bytes inline with zero heap
/// allocations, and longer or pre-shared keys as a reference-counted `Rc<str>` without copying.
/// Discriminates inline vs shared via the MSB byte of `len: usize` (always `< 0x80` for valid
/// Rust slices, whose byte length is `<= isize::MAX`), never reading pointer bytes as integers.
#[doc(hidden)] pub struct NodeKey {
    repr: NodeKeyRepr,
}

const _: () = assert!(std::mem::size_of::<NodeKey>() == std::mem::size_of::<Option<Rc<str>>>());
const _: () = assert!(std::mem::align_of::<NodeKey>() == std::mem::align_of::<Option<Rc<str>>>());

impl NodeKey {
    /// Maximum UTF-8 byte length stored inline without heap allocation (`15` on 64-bit, `7` on 32-bit).
    #[cfg(any(debug_assertions, any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub const INLINE_CAP: usize = NODE_KEY_INLINE_CAP;

    /// Absent key (`None`) with zero heap allocations.
    #[doc(hidden)] pub const NONE: Self = Self {
        repr: NodeKeyRepr {
            inline: InlineKeyRaw {
                buf: [0u8; NODE_KEY_INLINE_CAP],
                tag: NODE_KEY_TAG_NONE,
            },
        },
    };

    #[inline(always)]
    #[allow(unsafe_code)]
    fn tag(&self) -> u8 {
        // SAFETY: Both union variants initialize the tag byte: `InlineKeyRaw::tag` directly, and
        // `SharedKeyRaw::len` via its MSB byte (always `< 0x80` since slice lengths are
        // `<= isize::MAX`), never touching `SharedKeyRaw::ptr`.
        unsafe { self.repr.inline.tag }
    }

    #[inline(always)]
    #[allow(unsafe_code)]
    fn shared_raw_str(&self) -> Option<*const str> {
        if (self.tag() & NODE_KEY_TAG_INLINE) == 0 {
            // SAFETY: `tag < 0x80` implies `repr.shared` holds raw parts of a live `Rc<str>`.
            let raw = unsafe { self.repr.shared };
            Some(std::ptr::slice_from_raw_parts(raw.ptr, raw.len) as *const str)
        } else {
            None
        }
    }

    /// Creates a [`NodeKey`] from `s`, storing up to [`NODE_KEY_INLINE_CAP`] UTF-8 bytes inline
    /// with zero heap allocations and spilling longer keys to `Rc<str>`.
    #[inline]
    #[doc(hidden)] pub fn from_str(s: &str) -> Self {
        let len = s.len();
        if len <= NODE_KEY_INLINE_CAP {
            let mut buf = [0u8; NODE_KEY_INLINE_CAP];
            buf[..len].copy_from_slice(s.as_bytes());
            Self {
                repr: NodeKeyRepr {
                    inline: InlineKeyRaw {
                        buf,
                        tag: NODE_KEY_TAG_INLINE | (len as u8),
                    },
                },
            }
        } else {
            Self::from_rc(Rc::from(s))
        }
    }

    /// Wraps an existing `Rc<str>` in O(1) without copying, preserving pointer identity.
    #[inline]
    #[doc(hidden)] pub fn from_rc(rc: Rc<str>) -> Self {
        let len = rc.len();
        debug_assert!(len <= isize::MAX as usize);
        let ptr = Rc::into_raw(rc).cast::<u8>();
        Self {
            repr: NodeKeyRepr {
                shared: SharedKeyRaw { ptr, len },
            },
        }
    }

    #[inline(always)]
    #[doc(hidden)] pub fn is_none(&self) -> bool {
        self.tag() == NODE_KEY_TAG_NONE
    }

    #[inline(always)]
    #[doc(hidden)] pub fn is_some(&self) -> bool {
        self.tag() != NODE_KEY_TAG_NONE
    }

    #[cfg_attr(not(target_arch = "wasm32"), inline(always))]
    #[allow(unsafe_code)]
    #[doc(hidden)] pub fn as_deref(&self) -> Option<&str> {
        let tag = self.tag();
        if tag == NODE_KEY_TAG_NONE {
            None
        } else if (tag & NODE_KEY_TAG_INLINE) != 0 {
            let len = (tag & 0x7F) as usize;
            debug_assert!(len <= NODE_KEY_INLINE_CAP);
            // SAFETY: `tag == NODE_KEY_TAG_INLINE | len` with `len <= NODE_KEY_INLINE_CAP`;
            // `repr.inline.buf[..len]` was copied from valid UTF-8.
            unsafe {
                let bytes = self.repr.inline.buf.get_unchecked(..len);
                Some(std::str::from_utf8_unchecked(bytes))
            }
        } else {
            // SAFETY: `tag < 0x80` implies `repr.shared` owns a live `Rc<str>` whose UTF-8
            // bytes remain immutable for the lifetime of `&self`.
            unsafe {
                let raw = self.repr.shared;
                let bytes = std::slice::from_raw_parts(raw.ptr, raw.len);
                Some(std::str::from_utf8_unchecked(bytes))
            }
        }
    }

    /// Borrows the underlying slice only when backed by a heap `Rc<str>` (`None` for `NONE` / inline).
    #[cfg(debug_assertions)]
    #[inline(always)]
    #[allow(unsafe_code)]
    #[doc(hidden)] pub fn shared_str(&self) -> Option<&str> {
        if (self.tag() & NODE_KEY_TAG_INLINE) == 0 {
            // SAFETY: `tag < 0x80` implies `repr.shared` owns a live `Rc<str>` whose UTF-8
            // bytes remain immutable for the lifetime of `&self`.
            unsafe {
                let raw = self.repr.shared;
                let bytes = std::slice::from_raw_parts(raw.ptr, raw.len);
                Some(std::str::from_utf8_unchecked(bytes))
            }
        } else {
            None
        }
    }

    /// Consumes this key into an `Option<Rc<str>>`, moving the underlying `Rc<str>` zero-copy
    /// when shared or promoting an inline key.
    #[cfg(any(debug_assertions, any(test, feature = "test-helpers")))]
    #[inline]
    #[allow(unsafe_code)]
    #[doc(hidden)] pub fn into_rc(self) -> Option<Rc<str>> {
        if let Some(str_ptr) = self.shared_raw_str() {
            std::mem::forget(self);
            // SAFETY: `self` was forgotten, transferring ownership of its `Rc<str>` strong ref.
            Some(unsafe { Rc::from_raw(str_ptr) })
        } else {
            self.as_deref().map(Rc::from)
        }
    }

    /// Returns `Some((strong_count, slice))` when backed by a heap `Rc<str>`, or `None` for
    /// `NONE` / inline keys (which own zero heap bytes).
    #[inline]
    #[allow(unsafe_code)]
    #[doc(hidden)] pub fn shared_heap_info(&self) -> Option<(usize, &str)> {
        let str_ptr = self.shared_raw_str()?;
        // SAFETY: `str_ptr` came from `Rc::into_raw` and `self` owns a live strong ref for
        // `&self`; `ManuallyDrop` borrows without consuming that strong ref.
        let borrowed = std::mem::ManuallyDrop::new(unsafe { Rc::from_raw(str_ptr) });
        let strong = Rc::strong_count(&borrowed);
        // SAFETY: Same live `Rc<str>` raw slice as above.
        let raw = unsafe { self.repr.shared };
        // SAFETY: `raw.ptr..raw.ptr + raw.len` is valid immutable UTF-8 for `&self`.
        let s = unsafe { std::str::from_utf8_unchecked(std::slice::from_raw_parts(raw.ptr, raw.len)) };
        Some((strong, s))
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[allow(unsafe_code)]
    #[doc(hidden)] pub fn shared_rc(&self) -> Option<Rc<str>> {
        let str_ptr = self.shared_raw_str()?;
        // SAFETY: `str_ptr` came from `Rc::into_raw` and `self` owns a live strong ref.
        let borrowed = std::mem::ManuallyDrop::new(unsafe { Rc::from_raw(str_ptr) });
        Some(Rc::clone(&borrowed))
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline(always)]
    #[doc(hidden)] pub fn is_inline(&self) -> bool {
        let t = self.tag();
        t != NODE_KEY_TAG_NONE && (t & NODE_KEY_TAG_INLINE) != 0
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline(always)]
    #[doc(hidden)] pub fn is_shared(&self) -> bool {
        (self.tag() & NODE_KEY_TAG_INLINE) == 0
    }
}

impl Default for NodeKey {
    #[inline(always)]
    fn default() -> Self {
        Self::NONE
    }
}

impl Clone for NodeKey {
    #[inline]
    #[allow(unsafe_code)]
    fn clone(&self) -> Self {
        if let Some(str_ptr) = self.shared_raw_str() {
            Self::clone_shared(str_ptr)
        } else {
            // SAFETY: Non-shared variants (`NONE` / inline) are plain copyable bytes.
            Self { repr: NodeKeyRepr { inline: unsafe { self.repr.inline } } }
        }
    }
}

impl Drop for NodeKey {
    #[inline]
    fn drop(&mut self) {
        if let Some(str_ptr) = self.shared_raw_str() {
            Self::drop_shared(str_ptr);
        }
    }
}

#[allow(unsafe_code)]
impl NodeKey {
    /// Outlined slow path for cloning a heap-backed `Rc<str>` [`NodeKey`].
    #[cold]
    #[inline(never)]
    fn clone_shared(str_ptr: *const str) -> Self {
        // SAFETY: `str_ptr` came from `Rc::into_raw` and `self` owns a live strong ref;
        // `ManuallyDrop` borrows it to clone a new strong reference cleanly.
        let borrowed = std::mem::ManuallyDrop::new(unsafe { Rc::from_raw(str_ptr) });
        Self::from_rc(Rc::clone(&borrowed))
    }

    /// Outlined slow path for dropping a heap-backed `Rc<str>` [`NodeKey`].
    #[cold]
    #[inline(never)]
    fn drop_shared(str_ptr: *const str) {
        // SAFETY: `str_ptr` was created by `Rc::into_raw` and `self` owns this strong ref,
        // released exactly once here.
        drop(unsafe { Rc::from_raw(str_ptr) });
    }
}

impl PartialEq for NodeKey {
    #[inline]
    #[allow(unsafe_code)]
    fn eq(&self, other: &Self) -> bool {
        let ta = self.tag();
        let tb = other.tag();
        if ta == NODE_KEY_TAG_NONE && tb == NODE_KEY_TAG_NONE {
            return true;
        }
        if ta == NODE_KEY_TAG_NONE || tb == NODE_KEY_TAG_NONE {
            return false;
        }
        if (ta & NODE_KEY_TAG_INLINE) == 0 && (tb & NODE_KEY_TAG_INLINE) == 0 {
            // SAFETY: Both tags `< 0x80`, so both `repr.shared` fields are active.
            let (a, b) = unsafe { (self.repr.shared, other.repr.shared) };
            if std::ptr::eq(a.ptr, b.ptr) && a.len == b.len {
                return true;
            }
        }
        self.as_deref() == other.as_deref()
    }
}

impl Eq for NodeKey {}

impl Hash for NodeKey {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.as_deref().hash(state);
    }
}

impl fmt::Debug for NodeKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.as_deref().fmt(f)
    }
}

/// Compact 4-byte optional parent index into `TreeState::nodes` (`u32::MAX` = root / `None`).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[doc(hidden)] pub struct ParentIdx(u32);

impl ParentIdx {
    #[doc(hidden)] pub const NONE: Self = Self(u32::MAX);

    #[inline(always)]
    #[doc(hidden)] pub fn from_option(parent: Option<usize>) -> Self {
        match parent {
            Some(i) => {
                assert!(i < u32::MAX as usize, "node parent index exceeds u32::MAX - 1");
                Self(i as u32)
            }
            None => Self::NONE,
        }
    }

    #[inline(always)]
    #[doc(hidden)] pub const fn get(self) -> Option<usize> {
        if self.0 == u32::MAX { None } else { Some(self.0 as usize) }
    }
}

impl Default for ParentIdx {
    #[inline(always)]
    fn default() -> Self {
        Self::NONE
    }
}
