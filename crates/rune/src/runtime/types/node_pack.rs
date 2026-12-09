//! Compact representations for [`super::Node`] fields: reference-counted shared paths,
//! 4-byte optional parent indices, and boxed per-text-node layout state.

use std::borrow::Borrow;
use std::cmp::Ordering;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::ops::Deref;
use std::rc::Rc;

use crate::el::TextSpec;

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

/// Per-text-node specification, shaped layout, and shaping epoch (`32 B` boxed only on text nodes),
/// saving `24 B` inline on every non-text `Node` across both `nodes` and `spare_nodes`.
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
        self.text_node.is_some()
    }

    #[inline(always)]
    pub(crate) fn text(&self) -> Option<&crate::cold::SharedBox<TextSpec>> {
        self.text_node.as_deref().map(|t| &t.spec)
    }

    #[inline(always)]
    pub(crate) fn text_spec(&self) -> Option<&TextSpec> {
        self.text_node.as_deref().map(|t| &*t.spec)
    }

    #[inline(always)]
    pub(crate) fn text_mut(&mut self) -> Option<&mut crate::cold::SharedBox<TextSpec>> {
        self.text_node.as_deref_mut().map(|t| &mut t.spec)
    }

    #[inline(always)]
    pub(crate) fn text_layout(&self) -> Option<&crate::text::TextLayout> {
        self.text_node.as_deref().and_then(|t| t.layout.as_ref())
    }

    #[inline(always)]
    pub(crate) fn set_text_layout(&mut self, layout: Option<crate::text::TextLayout>) {
        if let Some(t) = self.text_node.as_deref_mut() {
            t.layout = layout;
        } else {
            debug_assert!(layout.is_none(), "set_text_layout(Some) on non-text node");
        }
    }

    #[inline(always)]
    pub(crate) fn take_text_layout(&mut self) -> Option<crate::text::TextLayout> {
        self.text_node.as_deref_mut().and_then(|t| t.layout.take())
    }

    #[inline(always)]
    pub(crate) fn text_epoch(&self) -> u64 {
        self.text_node.as_deref().map_or(0, |t| t.epoch)
    }

    #[inline(always)]
    pub(crate) fn set_text_epoch(&mut self, epoch: u64) {
        if let Some(t) = self.text_node.as_deref_mut() {
            t.epoch = epoch;
        } else {
            debug_assert_eq!(epoch, 0, "set_text_epoch(non-zero) on non-text node");
        }
    }
}