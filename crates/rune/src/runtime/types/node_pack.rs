//! Compact representations for [`super::Node`] fields: reference-counted shared paths,
//! 4-byte optional parent indices, and boxed per-text-node layout state.

use std::borrow::Borrow;
use std::cmp::Ordering;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::ops::Deref;
use std::rc::Rc;

use crate::el::TextSpec;

mod pool;
use pool::{alloc_extra_box, record_retired_path, recycle_extra_box};

/// Reference-counted immutable node path (`16 B` inline), shared between `Node::path` and
/// `TreeState::path_ids` so each non-empty path string lives in a single heap allocation.
///
/// Empty paths (including `Node::moved_stub`) are stored as `None`, holding zero heap
/// allocations and zero reference counts.
#[repr(transparent)]
#[derive(Clone)]
pub(crate) struct NodePath(Option<Rc<str>>);

const _: () = assert!(std::mem::size_of::<NodePath>() == std::mem::size_of::<Rc<str>>());

impl NodePath {
    /// Zero-allocation, zero-refcount empty path for moved stubs and placeholder nodes.
    #[inline(always)]
    pub(crate) const fn empty() -> Self {
        Self(None)
    }

    #[inline(always)]
    pub(crate) fn as_str(&self) -> &str {
        self.0.as_deref().unwrap_or("")
    }

    #[inline(always)]
    pub(crate) fn as_rc(&self) -> Option<&Rc<str>> {
        self.0.as_ref()
    }

    #[inline]
    pub(crate) fn to_rc(&self) -> Rc<str> {
        self.as_rc().map_or_else(|| Rc::from(""), Rc::clone)
    }

    #[inline(always)]
    pub(crate) fn strong_count(&self) -> usize {
        self.0.as_ref().map_or(0, Rc::strong_count)
    }

    #[inline(always)]
    pub(in crate::runtime) fn ptr_addr(&self) -> Option<usize> {
        self.0.as_ref().map(|own| own.as_ptr().addr())
    }
}

impl Drop for NodePath {
    #[inline]
    fn drop(&mut self) {
        let Some(rc) = self.0.take() else {
            return;
        };
        // Surviving rebuilds hold >= 3 strong refs (`path_ids` + old + new); removals hold 1.
        // Only a drop from 2 -> 1 indicates a node just unmounted while still in `path_ids`.
        // Copy only bytes + address so `rc` drops immediately to `strong_count == 1`.
        if Rc::strong_count(&rc) == 2 {
            record_retired_path(rc.as_ref(), rc.as_ptr().addr());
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
    #[inline(always)]
    fn eq(&self, other: &Self) -> bool {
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
        self.as_str().hash(state);
    }
}

impl From<&str> for NodePath {
    #[inline]
    fn from(s: &str) -> Self {
        if s.is_empty() { Self(None) } else { Self(Some(Rc::from(s))) }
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
        if rc.is_empty() { Self(None) } else { Self(Some(rc)) }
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
pub(crate) struct NodeKey {
    repr: NodeKeyRepr,
}

const _: () = assert!(std::mem::size_of::<NodeKey>() == std::mem::size_of::<Option<Rc<str>>>());
const _: () = assert!(std::mem::align_of::<NodeKey>() == std::mem::align_of::<Option<Rc<str>>>());

impl NodeKey {
    /// Maximum UTF-8 byte length stored inline without heap allocation (`15` on 64-bit, `7` on 32-bit).
    #[cfg(any(debug_assertions, test))]
    pub(crate) const INLINE_CAP: usize = NODE_KEY_INLINE_CAP;

    /// Absent key (`None`) with zero heap allocations.
    pub(crate) const NONE: Self = Self {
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
    pub(crate) fn from_str(s: &str) -> Self {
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
    pub(crate) fn from_rc(rc: Rc<str>) -> Self {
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
    pub(crate) fn is_none(&self) -> bool {
        self.tag() == NODE_KEY_TAG_NONE
    }

    #[inline(always)]
    pub(crate) fn is_some(&self) -> bool {
        self.tag() != NODE_KEY_TAG_NONE
    }

    #[inline(always)]
    #[allow(unsafe_code)]
    pub(crate) fn as_deref(&self) -> Option<&str> {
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
    pub(crate) fn shared_str(&self) -> Option<&str> {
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
    #[cfg(any(debug_assertions, test))]
    #[inline]
    #[allow(unsafe_code)]
    pub(crate) fn into_rc(self) -> Option<Rc<str>> {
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
    pub(crate) fn shared_heap_info(&self) -> Option<(usize, &str)> {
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

    #[cfg(test)]
    #[inline]
    #[allow(unsafe_code)]
    pub(crate) fn shared_rc(&self) -> Option<Rc<str>> {
        let str_ptr = self.shared_raw_str()?;
        // SAFETY: `str_ptr` came from `Rc::into_raw` and `self` owns a live strong ref.
        let borrowed = std::mem::ManuallyDrop::new(unsafe { Rc::from_raw(str_ptr) });
        Some(Rc::clone(&borrowed))
    }

    #[cfg(test)]
    #[inline(always)]
    pub(crate) fn is_inline(&self) -> bool {
        let t = self.tag();
        t != NODE_KEY_TAG_NONE && (t & NODE_KEY_TAG_INLINE) != 0
    }

    #[cfg(test)]
    #[inline(always)]
    pub(crate) fn is_shared(&self) -> bool {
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
            // SAFETY: `str_ptr` came from `Rc::into_raw` and `self` owns a live strong ref;
            // `ManuallyDrop` borrows it to clone a new strong reference cleanly.
            let borrowed = std::mem::ManuallyDrop::new(unsafe { Rc::from_raw(str_ptr) });
            Self::from_rc(Rc::clone(&borrowed))
        } else {
            // SAFETY: Non-shared variants (`NONE` / inline) are plain copyable bytes.
            Self { repr: NodeKeyRepr { inline: unsafe { self.repr.inline } } }
        }
    }
}

impl Drop for NodeKey {
    #[inline]
    #[allow(unsafe_code)]
    fn drop(&mut self) {
        if let Some(str_ptr) = self.shared_raw_str() {
            // SAFETY: `str_ptr` was created by `Rc::into_raw` and `self` owns this strong ref,
            // released exactly once here.
            drop(unsafe { Rc::from_raw(str_ptr) });
        }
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
pub(crate) struct ParentIdx(u32);

impl ParentIdx {
    pub(crate) const NONE: Self = Self(u32::MAX);

    #[inline(always)]
    pub(crate) fn from_option(parent: Option<usize>) -> Self {
        match parent {
            Some(i) => {
                assert!(i < u32::MAX as usize, "node parent index exceeds u32::MAX - 1");
                Self(i as u32)
            }
            None => Self::NONE,
        }
    }

    #[inline(always)]
    pub(crate) const fn get(self) -> Option<usize> {
        if self.0 == u32::MAX { None } else { Some(self.0 as usize) }
    }
}

impl Default for ParentIdx {
    #[inline(always)]
    fn default() -> Self {
        Self::NONE
    }
}

/// Text specification, shaped layout, and shaping epoch (`32 B`), stored inside
/// [`NodeExtra`] behind [`NodeColdSlot`] only on text nodes.
#[derive(Clone)]
pub(crate) struct NodeText {
    pub(crate) spec: crate::cold::SharedBox<TextSpec>,
    pub(crate) layout: Option<crate::text::TextLayout>,
    pub(crate) epoch: u64,
}

impl NodeText {
    #[inline]
    pub(crate) fn new(spec: crate::cold::SharedBox<TextSpec>) -> Self {
        Self { spec, layout: None, epoch: 0 }
    }
}

/// Combined boxed text + cold metadata payload (`40 B` on 64-bit) behind [`NodeColdSlot`],
/// keeping `Node` at 144 bytes (down from 160 B) while leaving plain containers at zero extra
/// heap allocations and plain text nodes at one box allocation (with `NodeCold` unallocated).
#[derive(Clone)]
pub(crate) struct NodeExtra {
    pub(crate) text: Option<NodeText>,
    pub(crate) cold: crate::cold::Cold<super::NodeCold>,
}

/// 8-byte slot on [`super::Node`] unifying `Option<Box<NodeText>>` and `Cold<NodeCold>` while
/// preserving `Cold<NodeCold>`'s read/write API.
#[derive(Default)]
pub(crate) struct NodeColdSlot(pub(crate) Option<Box<NodeExtra>>);

impl Clone for NodeColdSlot {
    #[inline]
    fn clone(&self) -> Self {
        match self.0.as_deref() {
            None => Self(None),
            Some(ex) => Self::from_parts(ex.text.clone(), ex.cold.clone()),
        }
    }
}

impl Drop for NodeColdSlot {
    #[inline]
    fn drop(&mut self) {
        if let Some(mut extra) = self.0.take() {
            // Drop payload fields before touching TLS so nested drops cannot re-enter `EXTRA_POOL`.
            if let Some(nt) = extra.text.take() {
                drop(nt.layout);
                crate::el::pool::recycle_text_spec_rc(nt.spec.into_rc());
            }
            extra.cold = crate::cold::Cold::NONE;
            recycle_extra_box(extra);
        }
    }
}

impl NodeColdSlot {
    pub(crate) const NONE: Self = Self(None);

    #[inline]
    pub(crate) fn from_parts(text: Option<NodeText>, cold: crate::cold::Cold<super::NodeCold>) -> Self {
        if text.is_none() && cold.is_empty() {
            Self(None)
        } else {
            Self(Some(alloc_extra_box(text, cold)))
        }
    }



    #[cfg(any(debug_assertions, test))]
    #[inline(always)]
    pub(crate) fn is_empty(&self) -> bool {
        self.0.as_deref().is_none_or(|e| e.cold.is_empty())
    }

    #[inline(always)]
    pub(crate) fn get(&self) -> Option<&super::NodeCold> {
        self.0.as_deref().and_then(|e| e.cold.get())
    }

    #[inline(always)]
    pub(crate) fn get_mut_if_some(&mut self) -> Option<&mut super::NodeCold> {
        self.0.as_deref_mut().and_then(|e| e.cold.get_mut_if_some())
    }

    #[inline(always)]
    pub(crate) fn text_ref(&self) -> Option<&NodeText> {
        self.0.as_deref().and_then(|e| e.text.as_ref())
    }

    #[inline(always)]
    pub(crate) fn text_mut(&mut self) -> Option<&mut NodeText> {
        self.0.as_deref_mut().and_then(|e| e.text.as_mut())
    }

    #[inline(always)]
    pub(crate) fn extra(&self) -> Option<&NodeExtra> {
        self.0.as_deref()
    }

    #[inline(always)]
    pub(crate) fn extra_mut(&mut self) -> Option<&mut NodeExtra> {
        self.0.as_deref_mut()
    }

    #[inline(always)]
    pub(crate) fn cold_ptr_eq(a: &Self, b: &Self) -> bool {
        match (a.0.as_deref(), b.0.as_deref()) {
            (None, None) => true,
            (Some(x), Some(y)) => crate::cold::Cold::ptr_eq(&x.cold, &y.cold),
            (Some(x), None) => x.cold.is_empty(),
            (None, Some(y)) => y.cold.is_empty(),
        }
    }
}

impl Deref for NodeColdSlot {
    type Target = super::NodeCold;

    #[inline(always)]
    fn deref(&self) -> &super::NodeCold {
        self.get().unwrap_or(<super::NodeCold as crate::cold::Empty>::EMPTY)
    }
}

impl std::ops::DerefMut for NodeColdSlot {
    #[inline]
    fn deref_mut(&mut self) -> &mut super::NodeCold {
        let ex = self
            .0
            .get_or_insert_with(|| alloc_extra_box(None, crate::cold::Cold::NONE));
        &mut ex.cold
    }
}

impl super::Node {
    /// Accessible role name, reading `NodeCold::custom_role` only for non-canonical roles.
    #[inline(always)]
    pub(crate) fn role(&self) -> &'static str {
        self.role_tag.name().unwrap_or_else(|| {
            debug_assert!(self.cold.custom_role.is_some(), "RoleTag::CUSTOM missing NodeCold::custom_role");
            self.cold.custom_role.unwrap_or("group")
        })
    }

    /// Index of the parent node in `TreeState::nodes`, or `None` for the root.
    #[inline(always)]
    pub(crate) const fn parent(&self) -> Option<usize> {
        self.parent_idx.get()
    }

    /// Updates the parent node index in `TreeState::nodes`.
    #[inline(always)]
    pub(crate) fn set_parent(&mut self, parent: Option<usize>) {
        self.parent_idx = ParentIdx::from_option(parent);
    }

    #[inline(always)]
    pub(crate) fn has_text(&self) -> bool {
        self.cold.text_ref().is_some()
    }

    #[inline(always)]
    pub(crate) fn text(&self) -> Option<&crate::cold::SharedBox<TextSpec>> {
        self.cold.text_ref().map(|t| &t.spec)
    }

    #[inline(always)]
    pub(crate) fn text_spec(&self) -> Option<&TextSpec> {
        self.cold.text_ref().map(|t| &*t.spec)
    }

    #[inline(always)]
    pub(crate) fn text_mut(&mut self) -> Option<&mut crate::cold::SharedBox<TextSpec>> {
        self.cold.text_mut().map(|t| &mut t.spec)
    }

    #[inline(always)]
    pub(crate) fn text_layout(&self) -> Option<&crate::text::TextLayout> {
        self.cold.text_ref().and_then(|t| t.layout.as_ref())
    }

    #[inline(always)]
    pub(crate) fn set_text_layout(&mut self, layout: Option<crate::text::TextLayout>) {
        if let Some(t) = self.cold.text_mut() {
            t.layout = layout;
        } else {
            debug_assert!(layout.is_none(), "set_text_layout(Some) on non-text node");
        }
    }

    #[inline(always)]
    pub(crate) fn take_text_layout(&mut self) -> Option<crate::text::TextLayout> {
        self.cold.text_mut().and_then(|t| t.layout.take())
    }

    #[inline(always)]
    pub(crate) fn text_epoch(&self) -> u64 {
        self.cold.text_ref().map_or(0, |t| t.epoch)
    }

    #[inline(always)]
    pub(crate) fn set_text_epoch(&mut self, epoch: u64) {
        if let Some(t) = self.cold.text_mut() {
            t.epoch = epoch;
        } else {
            debug_assert_eq!(epoch, 0, "set_text_epoch(non-zero) on non-text node");
        }
    }
}