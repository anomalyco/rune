use std::ops::Deref;
use crate::el::TextSpec;
#[doc(hidden)] pub mod pool;
use pool::{alloc_extra_box, recycle_extra_box};
#[doc(hidden)] pub use rune_el::runtime::node_pack::{NodeKey, NodePath, ParentIdx};

/// Text specification, shaped layout, and shaping epoch (`32 B`), stored inside
/// [`NodeExtra`] behind [`NodeColdSlot`] only on text nodes.
#[derive(Clone)]
#[doc(hidden)] pub struct NodeText {
    #[doc(hidden)] pub spec: crate::cold::SharedBox<TextSpec>,
    #[doc(hidden)] pub layout: Option<crate::text::TextLayout>,
    #[doc(hidden)] pub epoch: u64,
}

impl NodeText {
    #[inline]
    #[doc(hidden)] pub fn new(spec: crate::cold::SharedBox<TextSpec>) -> Self {
        Self { spec, layout: None, epoch: 0 }
    }
}

/// Combined boxed text + cold metadata payload (`40 B` on 64-bit) behind [`NodeColdSlot`],
/// keeping `Node` at 144 bytes (down from 160 B) while leaving plain containers at zero extra
/// heap allocations and plain text nodes at one box allocation (with `NodeCold` unallocated).
#[derive(Clone)]
#[doc(hidden)] pub struct NodeExtra {
    #[doc(hidden)] pub text: Option<NodeText>,
    #[doc(hidden)] pub cold: crate::cold::Cold<super::NodeCold>,
}

/// 8-byte slot on [`super::Node`] unifying `Option<Box<NodeText>>` and `Cold<NodeCold>` while
/// preserving `Cold<NodeCold>`'s read/write API.
#[derive(Default)]
#[doc(hidden)] pub struct NodeColdSlot(#[doc(hidden)] pub Option<Box<NodeExtra>>);

impl Clone for NodeColdSlot {
    #[inline]
    fn clone(&self) -> Self {
        match self.0.as_deref() {
            None => Self(None),
            Some(ex) => Self::from_parts(ex.text.clone(), ex.cold.clone()),
        }
    }
}

#[inline]
pub(crate) fn text_is_secure(spec: &TextSpec) -> bool {
    spec.redacted || spec.cold.get().is_some_and(|c| c.secure_revealed || c.secure_concealed)
}

impl Drop for super::Node {
    #[inline]
    fn drop(&mut self) {
        if self.in_secure() {
            self.cold.discard_cold();
        }
    }
}

impl Drop for NodeColdSlot {
    #[inline]
    fn drop(&mut self) {
        if let Some(extra) = self.0.take() {
            Self::drop_extra(extra);
        }
    }
}

impl NodeColdSlot {
    #[doc(hidden)] pub const NONE: Self = Self(None);

    /// Outlined slow path for dropping payload fields and recycling a populated [`NodeExtra`] box.
    #[cold]
    #[inline(never)]
    fn drop_extra(mut extra: Box<NodeExtra>) {
        // Drop payload fields before touching TLS so nested drops cannot re-enter `EXTRA_POOL`.
        let discard_cold = extra.text.as_ref().is_some_and(|nt| text_is_secure(&nt.spec));
        if let Some(nt) = extra.text.take() {
            drop(nt.layout);
            crate::el::pool::recycle_text_spec_rc(nt.spec.into_rc());
        }
        if discard_cold {
            extra.cold.discard();
        } else {
            extra.cold = crate::cold::Cold::NONE;
        }
        recycle_extra_box(extra);
    }

    #[inline]
    #[doc(hidden)] pub fn from_parts(text: Option<NodeText>, cold: crate::cold::Cold<super::NodeCold>) -> Self {
        if text.is_none() && cold.is_empty() {
            Self(None)
        } else {
            Self(Some(alloc_extra_box(text, cold)))
        }
    }



    #[cfg(any(debug_assertions, any(test, feature = "test-helpers")))]
    #[inline(always)]
    #[doc(hidden)] pub fn is_empty(&self) -> bool {
        self.0.as_deref().is_none_or(|e| e.cold.is_empty())
    }

    /// Drops any owned `Cold<NodeCold>` without returning it to the recycle pool.
    #[inline]
    #[doc(hidden)] pub fn discard_cold(&mut self) {
        if let Some(extra) = self.0.as_deref_mut() {
            extra.cold.discard();
        }
    }

    #[inline(always)]
    #[doc(hidden)] pub fn get(&self) -> Option<&super::NodeCold> {
        self.0.as_deref().and_then(|e| e.cold.get())
    }

    #[inline(always)]
    #[doc(hidden)] pub fn get_mut_if_some(&mut self) -> Option<&mut super::NodeCold> {
        self.0.as_deref_mut().and_then(|e| e.cold.get_mut_if_some())
    }

    #[inline(always)]
    #[doc(hidden)] pub fn text_ref(&self) -> Option<&NodeText> {
        self.0.as_deref().and_then(|e| e.text.as_ref())
    }

    #[inline(always)]
    #[doc(hidden)] pub fn text_mut(&mut self) -> Option<&mut NodeText> {
        self.0.as_deref_mut().and_then(|e| e.text.as_mut())
    }

    #[inline(always)]
    #[doc(hidden)] pub fn extra(&self) -> Option<&NodeExtra> {
        self.0.as_deref()
    }

    #[inline(always)]
    #[doc(hidden)] pub fn extra_mut(&mut self) -> Option<&mut NodeExtra> {
        self.0.as_deref_mut()
    }

    #[inline(always)]
    #[doc(hidden)] pub fn cold_ptr_eq(a: &Self, b: &Self) -> bool {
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
    #[doc(hidden)] pub fn explicit_group(&self) -> bool {
        self.role_tag.is_explicit_group()
    }

    /// Accessible role name, reading `NodeCold::custom_role` only for non-canonical roles.
    #[inline(always)]
    #[doc(hidden)] pub fn role(&self) -> &'static str {
        self.role_tag.name().unwrap_or_else(|| {
            debug_assert!(self.cold.custom_role.is_some(), "RoleTag::CUSTOM missing NodeCold::custom_role");
            self.cold.custom_role.unwrap_or("group")
        })
    }

    /// Index of the parent node in `TreeState::nodes`, or `None` for the root.
    #[inline(always)]
    #[doc(hidden)] pub const fn parent(&self) -> Option<usize> {
        self.parent_idx.get()
    }

    /// Updates the parent node index in `TreeState::nodes`.
    #[inline(always)]
    #[doc(hidden)] pub fn set_parent(&mut self, parent: Option<usize>) {
        self.parent_idx = ParentIdx::from_option(parent);
    }

    #[inline(always)]
    #[doc(hidden)] pub fn has_text(&self) -> bool {
        self.cold.text_ref().is_some()
    }

    #[inline(always)]
    #[doc(hidden)] pub fn text(&self) -> Option<&crate::cold::SharedBox<TextSpec>> {
        self.cold.text_ref().map(|t| &t.spec)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn text_spec(&self) -> Option<&TextSpec> {
        self.cold.text_ref().map(|t| &*t.spec)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn text_mut(&mut self) -> Option<&mut crate::cold::SharedBox<TextSpec>> {
        self.layout_flags.set_text_no_hard_break(false);
        self.cold.text_mut().map(|t| &mut t.spec)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn text_layout(&self) -> Option<&crate::text::TextLayout> {
        self.cold.text_ref().and_then(|t| t.layout.as_ref())
    }

    #[inline(always)]
    #[doc(hidden)] pub fn set_text_layout(&mut self, layout: Option<crate::text::TextLayout>) {
        if let Some(t) = self.cold.text_mut() {
            self.layout_flags.set_layout_released(false);
            t.layout = layout;
        } else {
            debug_assert!(layout.is_none(), "set_text_layout(Some) on non-text node");
        }
    }

    #[inline(always)]
    #[doc(hidden)] pub fn take_text_layout(&mut self) -> Option<crate::text::TextLayout> {
        self.cold.text_mut().and_then(|t| t.layout.take())
    }

    #[inline(always)]
    #[doc(hidden)] pub fn text_epoch(&self) -> u64 {
        self.cold.text_ref().map_or(0, |t| t.epoch)
    }

    #[inline(always)]
    #[doc(hidden)] pub fn set_text_epoch(&mut self, epoch: u64) {
        if let Some(t) = self.cold.text_mut() {
            t.epoch = epoch;
        } else {
            debug_assert_eq!(epoch, 0, "set_text_epoch(non-zero) on non-text node");
        }
    }
}
