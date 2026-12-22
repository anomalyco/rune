//! Walks the mirrored tree in reading order and collects UIKit accessibility elements.

use rune_a11y::{Action, Affine, Live, Node, NodeId, Role};
use rune_core::fx::FxHashSet;

use super::delta::{
    CTX_HAS_OWN_PROSE, CTX_IN_INLINE_CHILDREN, CTX_LIVE_ANCESTOR, CTX_TEXT_READ_ANCESTOR,
    ElementCtx,
};
use super::{IosWalker, WalkAcc, WalkCtx};
use crate::a11y::ios::{
    IosCustomAction, IosElement, IosFrame, IosTraits, is_atomic_control, is_internal_text_node,
    is_item_or_text_container, is_node_actionable, is_scroll_container, is_status_or_meter,
    mul_affine, non_blank, resolve_hint, resolve_value, scroll_axes_of, supports_activate,
    traits_for_node, transform_rect,
};
use crate::a11y::tree::ANNOUNCER;

impl IosWalker<'_> {
    #[doc(hidden)] pub fn walk(&self, id: NodeId, ctx: WalkCtx, acc: &mut WalkAcc) {
        if !acc.reachable.insert(id.0) {
            acc.has_shared_edges = true;
            return;
        }
        let Some(node) = self.node(id) else {
            return;
        };
        if id == ANNOUNCER {
            return;
        }
        let is_focused = self.focus() == id;
        if !ctx.is_root && !is_focused && node.is_hidden() {
            return;
        }
        let role = node.role();
        if !ctx.is_root && is_internal_text_node(node) {
            return;
        }
        acc.record_labelled_by(id, node.labelled_by());

        // `ctx.transform` starts at `Affine::scale(zoom)` (view points -> UIKit window points);
        // skip `root.transform()` because it includes `window_scale` (device pixels per point).
        let transform = if ctx.is_root {
            ctx.transform
        } else {
            match node.transform() {
                Some(local) => mul_affine(ctx.transform, *local),
                None => ctx.transform,
            }
        };

        let is_live = !ctx.is_root && matches!(node.live(), Some(Live::Polite | Live::Assertive));
        if is_live {
            let mut seen = std::mem::take(&mut acc.seen);
            let spoken = self.resolve_spoken_text_with_seen(node, &mut seen);
            acc.seen = seen;
            if let Some(spoken) = spoken {
                acc.live_now.insert(id.0, spoken);
            }
        }

        let is_modal_dialog = node.is_modal() && matches!(role, Role::Dialog | Role::AlertDialog);
        if is_modal_dialog {
            acc.has_modal = true;
        }
        let in_modal = ctx.in_modal || is_modal_dialog;

        let raw_frame = node.bounds().map(|r| transform_rect(transform, r));
        let child_clip = if !ctx.is_root && node.clips_children() {
            intersect_clip(ctx.clip, raw_frame)
        } else {
            ctx.clip
        };

        let scroll = if !ctx.is_root && is_scroll_container(node) {
            let axes = scroll_axes_of(node);
            if axes.0 || axes.1 {
                if acc.first_scroll.is_none() {
                    acc.first_scroll = Some((id, axes));
                }
                Some((id, axes))
            } else {
                ctx.scroll
            }
        } else {
            ctx.scroll
        };

        let child_flags = if is_live {
            ctx.flags | CTX_LIVE_ANCESTOR
        } else {
            ctx.flags
        };
        let child_ctx = WalkCtx {
            transform,
            clip: child_clip,
            scroll,
            in_modal,
            is_root: false,
            flags: child_flags,
        };

        if ctx.is_root || role == Role::Window {
            for &child in node.children() {
                self.walk(child, child_ctx, acc);
            }
            return;
        }

        let emit_flags = ctx.flags;
        let inline_child_ctx = WalkCtx {
            flags: child_flags | CTX_IN_INLINE_CHILDREN | CTX_TEXT_READ_ANCESTOR,
            ..child_ctx
        };
        let text_read_child_ctx = WalkCtx {
            flags: child_flags | CTX_TEXT_READ_ANCESTOR,
            ..child_ctx
        };

        if is_atomic_control(role) {
            let has_interactive_desc =
                self.has_interactive_descendant_cached(id.0, node, &mut acc.interactive_desc);
            self.push_element(id, node, ctx.transform, raw_frame, ctx.clip, scroll, in_modal, is_focused, emit_flags, acc);
            self.finish_leaf_or_interactive_children(node, text_read_child_ctx, has_interactive_desc, acc);
            return;
        }

        if role == Role::Heading {
            self.push_element(id, node, ctx.transform, raw_frame, ctx.clip, scroll, in_modal, is_focused, emit_flags, acc);
            self.walk_inline_children(node, inline_child_ctx, acc);
            return;
        }

        if role == Role::Label {
            if let Some((frame, clipped_empty)) = compute_frame(raw_frame, ctx.clip, is_focused) {
                let label = self.resolve_label_acc(node, acc);
                if label.is_some() || is_node_actionable(node, is_focused) {
                    self.push_computed(id, node, ctx.transform, ctx.clip, frame, clipped_empty, scroll, in_modal, is_focused, emit_flags, label, acc);
                }
            }
            self.walk_inline_children(node, inline_child_ctx, acc);
            return;
        }

        if matches!(role, Role::Image | Role::Canvas | Role::SvgRoot) {
            let has_interactive_desc =
                self.has_interactive_descendant_cached(id.0, node, &mut acc.interactive_desc);
            if let Some((frame, clipped_empty)) = compute_frame(raw_frame, ctx.clip, is_focused) {
                let label = self.resolve_label_acc(node, acc);
                if label.is_some()
                    || node.description().is_some_and(non_blank)
                    || is_node_actionable(node, is_focused)
                {
                    self.push_computed(id, node, ctx.transform, ctx.clip, frame, clipped_empty, scroll, in_modal, is_focused, emit_flags, label, acc);
                }
            }
            self.finish_leaf_or_interactive_children(node, text_read_child_ctx, has_interactive_desc, acc);
            return;
        }

        if is_item_or_text_container(role) {
            let (has_own_prose, non_prose_only) = self.inspect_own_prose(node, acc);
            if non_prose_only {
                self.push_element(id, node, ctx.transform, raw_frame, ctx.clip, scroll, in_modal, is_focused, emit_flags | CTX_HAS_OWN_PROSE, acc);
                self.walk_inline_children(node, inline_child_ctx, acc);
                return;
            }
            let actionable = is_node_actionable(node, is_focused);
            if actionable
                && !self.has_interactive_descendant_cached(id.0, node, &mut acc.interactive_desc)
            {
                self.push_element(id, node, ctx.transform, raw_frame, ctx.clip, scroll, in_modal, is_focused, emit_flags, acc);
                self.mark_subtree_reachable(node, &mut acc.reachable, &mut acc.has_shared_edges);
                return;
            }
            let before = acc.elements.len();
            let sub_ctx = if has_own_prose { text_read_child_ctx } else { child_ctx };
            for &child in node.children() {
                self.walk(child, sub_ctx, acc);
            }
            if acc.elements.len() == before
                && let Some((frame, clipped_empty)) = compute_frame(raw_frame, ctx.clip, is_focused)
            {
                let label = self.resolve_label_acc(node, acc);
                if actionable || label.is_some() || node.value().is_some_and(non_blank) {
                    self.push_computed(id, node, ctx.transform, ctx.clip, frame, clipped_empty, scroll, in_modal, is_focused, emit_flags, label, acc);
                }
            }
            return;
        }

        if is_status_or_meter(role) {
            let (has_own_prose, non_prose_only) = self.inspect_own_prose(node, acc);
            if non_prose_only {
                self.push_element(id, node, ctx.transform, raw_frame, ctx.clip, scroll, in_modal, is_focused, emit_flags | CTX_HAS_OWN_PROSE, acc);
                self.walk_inline_children(node, inline_child_ctx, acc);
                return;
            }
            let before = acc.elements.len();
            let sub_ctx = if has_own_prose { text_read_child_ctx } else { child_ctx };
            if self.has_interactive_descendant_cached(id.0, node, &mut acc.interactive_desc) {
                for &child in node.children() {
                    self.walk(child, sub_ctx, acc);
                }
            }
            if acc.elements.len() == before {
                let label = self.resolve_label_acc(node, acc);
                if label.is_some()
                    || node.value().is_some_and(non_blank)
                    || node.numeric_value().is_some()
                    || is_node_actionable(node, is_focused)
                {
                    if let Some((frame, clipped_empty)) = compute_frame(raw_frame, ctx.clip, is_focused) {
                        self.push_computed(id, node, ctx.transform, ctx.clip, frame, clipped_empty, scroll, in_modal, is_focused, emit_flags, label, acc);
                    }
                    self.mark_subtree_reachable(node, &mut acc.reachable, &mut acc.has_shared_edges);
                }
            }
            return;
        }

        let before = acc.elements.len();
        for &child in node.children() {
            self.walk(child, child_ctx, acc);
        }
        if acc.elements.len() == before
            && role != Role::GenericContainer
            && role != Role::ScrollView
            && (is_node_actionable(node, is_focused) || self.has_direct_label(node))
        {
            self.push_element(id, node, ctx.transform, raw_frame, ctx.clip, scroll, in_modal, is_focused, emit_flags, acc);
        }
    }

    #[inline]
    fn resolve_label_acc(&self, node: &Node, acc: &mut WalkAcc) -> Option<String> {
        let mut seen = std::mem::take(&mut acc.seen);
        let label = self.resolve_label_with_seen(node, &mut seen);
        acc.seen = seen;
        label
    }

    fn inspect_own_prose(&self, node: &Node, acc: &mut WalkAcc) -> (bool, bool) {
        let has_own_prose = self.has_direct_label(node)
            || node.value().is_some_and(non_blank)
            || self.has_text_runs_text(node);
        if !has_own_prose {
            return (false, false);
        }
        let mut seen = std::mem::take(&mut acc.seen);
        seen.clear();
        let all_non_prose = node
            .children()
            .iter()
            .all(|&cid| self.is_non_prose_descendant(cid, &mut seen, acc));
        acc.seen = seen;
        (true, all_non_prose)
    }

    fn is_non_prose_descendant(
        &self,
        cid: NodeId,
        seen: &mut FxHashSet<u64>,
        acc: &mut WalkAcc,
    ) -> bool {
        if !seen.insert(cid.0) {
            return true;
        }
        let Some(child) = self.node(cid) else {
            return true;
        };
        let child_focused = self.focus() == cid;
        if (!child_focused && child.is_hidden()) || is_internal_text_node(child) {
            return true;
        }
        let role = child.role();
        if is_atomic_control(role)
            || matches!(role, Role::Image | Role::Canvas | Role::SvgRoot)
        {
            return true;
        }
        acc.record_labelled_by(cid, child.labelled_by());
        if matches!(role, Role::GenericContainer | Role::Group)
            && !is_node_actionable(child, child_focused)
            && !self.has_direct_label(child)
            && !child.value().is_some_and(non_blank)
            && !child.description().is_some_and(non_blank)
            && !child.role_description().is_some_and(non_blank)
            && !self.has_text_runs_text(child)
        {
            return child
                .children()
                .iter()
                .all(|&grandchild| self.is_non_prose_descendant(grandchild, seen, acc));
        }
        false
    }

    fn is_named_inline_image(&self, node: &Node, acc: &mut WalkAcc) -> bool {
        matches!(node.role(), Role::Image | Role::Canvas | Role::SvgRoot)
            && (node.description().is_some_and(non_blank) || self.resolve_label_acc(node, acc).is_some())
    }

    fn walk_inline_children(&self, node: &Node, child_ctx: WalkCtx, acc: &mut WalkAcc) {
        let base = acc.elements.len();
        let mut groups: Vec<(usize, std::ops::Range<usize>, IosFrame)> = Vec::new();
        let mut has_image = false;
        let mut has_other = false;

        for &child in node.children() {
            let start = acc.elements.len();
            self.walk_interactive_only(child, child_ctx, true, acc);
            let end = acc.elements.len();
            if end > start {
                let first = &acc.elements[start];
                if matches!(first.role, Role::Image | Role::Canvas | Role::SvgRoot) {
                    has_image = true;
                } else {
                    has_other = true;
                }
                groups.push((groups.len(), start..end, first.frame));
            }
        }

        // `a11y/text.rs` emits inline links before inline icons regardless of byte offset.
        // When both appear inside the same prose node with geometry, reorder child groups into
        // visual reading order (top-to-bottom line bands, left-to-right within each band).
        if !has_image
            || !has_other
            || groups.len() < 2
            || groups.iter().any(|(_, _, f)| f.is_empty())
        {
            return;
        }

        // Each group's index (`a.0`) is unique, so both comparators are strict total orders.
        rune_core::sort::small_sort_unstable_by(&mut groups, |a, b| {
            let ay = a.2.y + 0.5 * a.2.height;
            let by = b.2.y + 0.5 * b.2.height;
            ay.total_cmp(&by)
                .then_with(|| a.2.x.total_cmp(&b.2.x))
                .then_with(|| a.0.cmp(&b.0))
                .is_lt()
        });

        let mut band_start = 0usize;
        while band_start < groups.len() {
            let anchor = groups[band_start].2;
            let mut band_end = band_start + 1;
            while band_end < groups.len() && same_line_band(anchor, groups[band_end].2) {
                band_end += 1;
            }
            rune_core::sort::small_sort_unstable_by(&mut groups[band_start..band_end], |a, b| {
                a.2.x.total_cmp(&b.2.x).then_with(|| a.0.cmp(&b.0)).is_lt()
            });
            band_start = band_end;
        }

        if groups.iter().enumerate().all(|(i, (orig, _, _))| *orig == i) {
            return;
        }

        let count = acc.elements.len() - base;
        let mut reordered = Vec::with_capacity(count);
        let mut reordered_ctx = Vec::with_capacity(count);
        let mut slots: Vec<Option<IosElement>> = acc.elements.drain(base..).map(Some).collect();
        let ctx_slots: Vec<ElementCtx> = acc.element_ctx.drain(base..).collect();
        for (_, range, _) in groups {
            for idx in (range.start - base)..(range.end - base) {
                if let Some(el) = slots[idx].take() {
                    reordered.push(el);
                    reordered_ctx.push(ctx_slots[idx]);
                }
            }
        }
        acc.elements.extend(reordered);
        acc.element_ctx.extend(reordered_ctx);
    }

    fn finish_leaf_or_interactive_children(
        &self,
        node: &Node,
        child_ctx: WalkCtx,
        has_interactive_desc: bool,
        acc: &mut WalkAcc,
    ) {
        if has_interactive_desc {
            for &child in node.children() {
                self.walk_interactive_only(child, child_ctx, false, acc);
            }
        } else {
            self.mark_subtree_reachable(node, &mut acc.reachable, &mut acc.has_shared_edges);
        }
    }

    fn walk_interactive_only(
        &self,
        id: NodeId,
        ctx: WalkCtx,
        include_named_images: bool,
        acc: &mut WalkAcc,
    ) {
        if acc.reachable.contains(&id.0) {
            acc.has_shared_edges = true;
            return;
        }
        let Some(node) = self.node(id) else {
            return;
        };
        let is_focused = self.focus() == id;
        if !is_focused && node.is_hidden() {
            return;
        }
        if is_internal_text_node(node) {
            acc.reachable.insert(id.0);
            return;
        }
        acc.record_labelled_by(id, node.labelled_by());
        if is_node_actionable(node, is_focused)
            || is_atomic_control(node.role())
            || (include_named_images && self.is_named_inline_image(node, acc))
        {
            self.walk(id, ctx, acc);
            return;
        }
        acc.reachable.insert(id.0);
        let transform = match node.transform() {
            Some(local) => mul_affine(ctx.transform, *local),
            None => ctx.transform,
        };
        let clip = if node.clips_children() {
            intersect_clip(ctx.clip, node.bounds().map(|r| transform_rect(transform, r)))
        } else {
            ctx.clip
        };
        let next_ctx = WalkCtx { transform, clip, ..ctx };
        for &child in node.children() {
            self.walk_interactive_only(child, next_ctx, include_named_images, acc);
        }
    }

    fn mark_subtree_reachable(
        &self,
        node: &Node,
        reachable: &mut FxHashSet<u64>,
        has_shared_edges: &mut bool,
    ) {
        for &cid in node.children() {
            if reachable.insert(cid.0) {
                if let Some(child) = self.node(cid) {
                    self.mark_subtree_reachable(child, reachable, has_shared_edges);
                }
            } else {
                *has_shared_edges = true;
            }
        }
    }

    #[doc(hidden)] pub fn has_interactive_descendant_cached(
        &self,
        id: u64,
        node: &Node,
        cache: &mut rune_core::fx::FxHashMap<u64, Option<bool>>,
    ) -> bool {
        self.has_interactive_descendant_inner(id, node, cache).0
    }

    fn has_interactive_descendant_inner(
        &self,
        id: u64,
        node: &Node,
        cache: &mut rune_core::fx::FxHashMap<u64, Option<bool>>,
    ) -> (bool, bool) {
        match cache.get(&id).copied() {
            Some(Some(val)) => return (val, false),
            Some(None) => return (false, true),
            None => {}
        }
        cache.insert(id, None);
        let (mut found, mut hit_cycle) = (false, false);
        for &cid in node.children() {
            let Some(child) = self.node(cid) else { continue };
            let is_focused = self.focus() == cid;
            if (!is_focused && child.is_hidden()) || is_internal_text_node(child) {
                continue;
            }
            if is_node_actionable(child, is_focused) || is_atomic_control(child.role()) {
                found = true;
                break;
            }
            if matches!(cache.get(&cid.0), Some(None)) {
                hit_cycle = true;
                continue;
            }
            let (sub_found, sub_cycle) = self.has_interactive_descendant_inner(cid.0, child, cache);
            if sub_found {
                found = true;
                break;
            }
            hit_cycle |= sub_cycle;
        }
        if found || !hit_cycle {
            cache.insert(id, Some(found));
        } else {
            cache.remove(&id);
        }
        (found, hit_cycle)
    }

    fn push_element(
        &self,
        id: NodeId,
        node: &Node,
        parent_transform: Affine,
        raw_frame: Option<IosFrame>,
        clip: Option<IosFrame>,
        scroll: Option<(NodeId, (bool, bool))>,
        in_modal: bool,
        is_focused: bool,
        flags: u8,
        acc: &mut WalkAcc,
    ) {
        let Some((frame, clipped_empty)) = compute_frame(raw_frame, clip, is_focused) else {
            return;
        };
        let label = self.resolve_label_acc(node, acc);
        self.push_computed(
            id,
            node,
            parent_transform,
            clip,
            frame,
            clipped_empty,
            scroll,
            in_modal,
            is_focused,
            flags,
            label,
            acc,
        );
    }

    fn push_computed(
        &self,
        id: NodeId,
        node: &Node,
        parent_transform: Affine,
        clip: Option<IosFrame>,
        frame: IosFrame,
        clipped_empty: bool,
        scroll: Option<(NodeId, (bool, bool))>,
        in_modal: bool,
        is_focused: bool,
        flags: u8,
        label: Option<String>,
        acc: &mut WalkAcc,
    ) {
        acc.element_ctx.push(ElementCtx {
            parent_transform,
            clip,
            scroll,
            in_modal,
            clipped_empty,
            flags,
        });
        acc.elements.push(self.build_element(id, node, frame, scroll, in_modal, is_focused, label));
    }

    pub(super) fn build_element(
        &self,
        id: NodeId,
        node: &Node,
        frame: IosFrame,
        scroll: Option<(NodeId, (bool, bool))>,
        in_modal: bool,
        is_focused: bool,
        label: Option<String>,
    ) -> IosElement {
        let disabled = node.is_disabled();
        let value = resolve_value(node, label.as_deref());
        let hint = resolve_hint(node, label.as_deref(), value.as_deref());
        let traits = traits_for_node(node);
        let activatable = !disabled && supports_activate(node);
        let adjustable = !disabled
            && (node.supports_action(Action::Increment)
                || node.supports_action(Action::Decrement));
        let editable = !disabled && !node.is_read_only() && traits.contains(IosTraits::TEXT_ENTRY);

        let custom_actions = if disabled {
            Vec::new()
        } else {
            node.custom_actions()
                .iter()
                .map(|a| IosCustomAction {
                    id: a.id,
                    name: a.description.clone(),
                })
                .collect()
        };

        let user_input_labels = label
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| vec![s.to_owned()])
            .unwrap_or_default();

        let (scroll_container, scroll_axes) = match scroll {
            Some((sid, axes)) => (Some(sid), axes),
            None => (None, (false, false)),
        };

        IosElement {
            node_id: id,
            role: node.role(),
            identifier: node.author_id().map(str::to_owned),
            label,
            value,
            hint,
            user_input_labels,
            traits,
            frame,
            activatable,
            adjustable,
            editable,
            custom_actions,
            scroll_container,
            scroll_axes,
            in_modal,
            focused: is_focused,
        }
    }
}

#[inline]
pub(super) fn compute_frame(
    raw_frame: Option<IosFrame>,
    clip: Option<IosFrame>,
    is_focused: bool,
) -> Option<(IosFrame, bool)> {
    match (raw_frame, clip) {
        (_, Some(c)) if c.is_empty() => is_focused.then_some((c, true)),
        (Some(f), Some(c)) if !f.is_empty() => {
            let clipped = f.intersect(c);
            if clipped.is_empty() {
                is_focused.then_some((c, true))
            } else {
                Some((clipped, false))
            }
        }
        (Some(f), _) => Some((f, false)),
        (None, _) => Some((IosFrame::default(), false)),
    }
}

#[inline]
fn intersect_clip(parent: Option<IosFrame>, own: Option<IosFrame>) -> Option<IosFrame> {
    match (parent, own.filter(|f| !f.is_empty())) {
        (Some(p), Some(m)) => Some(p.intersect(m)),
        (None, Some(m)) => Some(m),
        (p, None) => p,
    }
}

#[inline]
fn same_line_band(a: IosFrame, b: IosFrame) -> bool {
    let overlap = (a.y + a.height).min(b.y + b.height) - a.y.max(b.y);
    let min_h = a.height.min(b.height);
    overlap >= 0.5 * min_h
}
