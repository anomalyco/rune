use std::ops::Deref;
use std::rc::Rc;
use crate::el::TextSpec;
mod pool;
use pool::{alloc_extra_box, recycle_extra_box};
pub(crate) use rune_el::runtime::node_pack::{NodeKey, NodePath, ParentIdx};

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
    /// Whether `.role("group")` was set explicitly on this node.
    #[inline(always)]
    pub(crate) fn explicit_group(&self) -> bool {
        self.role_tag.is_explicit_group()
    }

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
#[cfg(test)]
#[path = "node_pack"]
mod path_tests_wrap {
    #[allow(unused_imports)] use rune_el::runtime::node_pack::path::*;
    #[allow(unused_imports)] use crate::*;
    #[allow(unused_imports)] use std::rc::Rc;
    mod path_tests;
}
