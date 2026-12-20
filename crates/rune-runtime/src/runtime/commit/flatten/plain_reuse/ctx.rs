//! Hoisted parent-level preconditions and inherited state for [`super`] plain same-slot reuse.

#![forbid(unsafe_code)]

use super::super::*;

/// Parent-level plain-reuse preconditions and inherited state hoisted once per
/// [`super::PlainContainerFrame`] (or built on demand for standalone reuse checks).
#[derive(Clone, Copy)]
pub(super) struct PlainParentCtx {
    pub(super) parent_idx: usize,
    pub(super) parent_id: NodeId,
    pub(super) old_limit: usize,
    pub(super) root_base_flags: types::NodeFlags,
    pub(super) child_base_flags: types::NodeFlags,
    pub(super) scale_bits: u32,
    pub(super) foreground: Option<Color>,
    pub(super) parent_is_virtual: bool,
    pub(super) can_coalesce_keyed: Option<bool>,
    pub(super) parent_in_whole_rows: bool,
    pub(super) hw_idx: u8,
    pub(super) lang_idx: u8,
    pub(super) motion_idx: u8,
}

impl PlainParentCtx {
    /// Captures hoisted parent state for a [`super::PlainContainerFrame`] whose
    /// `t.nodes[parent_idx]` already holds a validated `old_taffy` slot, resolving
    /// `can_coalesce_keyed` eagerly.
    #[inline]
    pub(super) fn new(
        parent_idx: usize,
        motion: Spring,
        in_row: RowLayout,
        t: &FlattenTarget<'_, '_>,
    ) -> Option<Self> {
        Self::build(parent_idx, motion, in_row, true, t)
    }

    /// Captures parent state for a standalone `Place`, leaving `can_coalesce_keyed` deferred when
    /// `in_row == RowLayout::Free` so a newly entered virtual parent (`taffy: SlotId(0)`) is only
    /// queried after a keyed candidate matches.
    #[inline]
    pub(super) fn from_place(at: Place, t: &FlattenTarget<'_, '_>) -> Option<Self> {
        let parent_idx = at.parent?;
        if at.parent_sx.is_some() {
            return None;
        }
        Self::build(parent_idx, at.motion, at.in_row, false, t)
    }

    #[inline]
    fn build(
        parent_idx: usize,
        motion: Spring,
        in_row: RowLayout,
        eager_coalesce: bool,
        t: &FlattenTarget<'_, '_>,
    ) -> Option<Self> {
        if !t.memo_ctx.committing || t.memo_ctx.frozen_texts.is_some_and(|m| !m.is_empty()) {
            return None;
        }
        let old_limit = t.memo_ctx.old_present_len.min(t.memo_ctx.old_nodes.len());
        if old_limit == 0 {
            return None;
        }
        let parent_node = &t.nodes[parent_idx];
        if !is_plain_reuse_parent(parent_node) {
            return None;
        }
        let motion_idx = t.memo_ctx.tables.lookup_motion_idx(motion)?;
        let mut root_base_flags = types::NodeFlags::default();
        root_base_flags.set_in_row(in_row);
        root_base_flags.set(
            types::NodeFlags::INSTANT_CHANGES,
            parent_node.instant_changes(),
        );
        root_base_flags.set(
            types::NodeFlags::INSTANT_ENTRANCES,
            parent_node.instant_entrances(),
        );
        root_base_flags.set(types::NodeFlags::INERT, parent_node.inert());
        root_base_flags.set(types::NodeFlags::SELECTION_OFF, parent_node.selection_off());
        root_base_flags.set(types::NodeFlags::IN_FLOW, true);
        root_base_flags.set(
            types::NodeFlags::FREEZE_WHILE_SELECTED,
            parent_node.freeze_while_selected(),
        );
        let child_in_row = match in_row {
            RowLayout::Free if parent_node.growth.is_some() => RowLayout::Snaps,
            r => r,
        };
        let mut child_base_flags = root_base_flags;
        child_base_flags.set_in_row(child_in_row);
        let can_coalesce_keyed = if in_row != RowLayout::Free {
            Some(false)
        } else if eager_coalesce {
            Some(can_coalesce_keyed_parent(parent_node, t.taffy))
        } else {
            None
        };
        Some(Self {
            parent_idx,
            parent_id: parent_node.id,
            old_limit,
            root_base_flags,
            child_base_flags,
            scale_bits: t.scale.to_bits(),
            foreground: t.memo_ctx.foreground,
            parent_is_virtual: parent_node.virtual_list() || parent_node.virtual_items(),
            can_coalesce_keyed,
            parent_in_whole_rows: parent_node.in_whole_rows(),
            hw_idx: parent_node.hover_within_idx,
            lang_idx: parent_node.lang_idx,
            motion_idx,
        })
    }
}

/// Whether `parent_node` meets the plain-reuse parent preconditions required before matching or
/// coalescing plain keyed children under it.
#[inline]
#[doc(hidden)]
pub fn is_plain_reuse_parent(parent_node: &Node) -> bool {
    parent_node.id != NodeId(0)
        && !parent_node.hidden()
        && !parent_node.in_secure()
        && !parent_node.is_secure()
        && !parent_node.directed()
        && parent_node.flow() == crate::el::Flow::Ltr
        && parent_node.trace_namespace.is_none()
        && parent_node.text().is_none()
        && parent_node.hover_within_idx != types::NodeTables::OVERFLOW
        && parent_node.lang_idx != types::NodeTables::OVERFLOW
}

/// Whether `parent_node` permits coalescing contiguous keyed plain siblings into one
/// multi-sibling [`memo_reuse::ReusedSpan`] (non-growth, non-virtual-mount parents, plus 2D
/// grids and horizontal virtual lists where `VirtualList::uses_growth_rows()` is false).
#[inline]
#[doc(hidden)]
pub fn can_coalesce_keyed_parent(parent_node: &Node, taffy: &LayoutEngine) -> bool {
    !parent_node.virtual_mount()
        && parent_node.growth.is_none()
        && (!parent_node.virtual_list() || {
            let pst = taffy.style(parent_node.taffy);
            pst.display() == Display::Grid
                || matches!(
                    pst.flex_direction(),
                    FlexDirection::Row | FlexDirection::RowReverse
                )
        })
}
