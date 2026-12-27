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

enum WalkFrame<'a> {
    Enter { id: NodeId, ctx: WalkCtx },
    InteractiveOnly { id: NodeId, ctx: WalkCtx, include_named_images: bool },
    Fallback(FallbackFrame<'a>),
    InlineStep {
        children: &'a [NodeId],
        ctx: WalkCtx,
        base: usize,
        groups_base: usize,
        child_start: Option<usize>,
    },
}

struct FallbackFrame<'a> {
    id: NodeId,
    node: &'a Node,
    ctx: WalkCtx,
    raw_frame: Option<IosFrame>,
    scroll: Option<(NodeId, (bool, bool))>,
    in_modal: bool,
    is_focused: bool,
    before: usize,
    kind: FallbackKind,
}

enum FallbackKind {
    ItemOrText { actionable: bool },
    StatusOrMeter,
    Container { leaf_fallback: bool },
}

struct InteractiveFrame<'a> {
    id: u64,
    children: &'a [NodeId],
    found: bool,
    hit_cycle: bool,
}

fn push_inline_children<'a>(children: &'a [NodeId], ctx: WalkCtx, base: usize, groups_base: usize, stack: &mut Vec<WalkFrame<'a>>) {
    if !children.is_empty() {
        stack.push(WalkFrame::InlineStep { children, ctx, base, groups_base, child_start: None });
    }
}

impl<'a> IosWalker<'a> {
    #[doc(hidden)] pub fn walk(&self, id: NodeId, ctx: WalkCtx, acc: &mut WalkAcc) {
        let mut stack = vec![WalkFrame::Enter { id, ctx }];
        let mut inline_groups = Vec::new();
        while let Some(frame) = stack.pop() {
            match frame {
                WalkFrame::Enter { id, ctx } => {
                    self.step_enter(id, ctx, acc, &mut stack, inline_groups.len());
                }
                WalkFrame::InteractiveOnly { id, ctx, include_named_images } => {
                    self.step_interactive_only(id, ctx, include_named_images, acc, &mut stack);
                }
                WalkFrame::Fallback(fb) => self.step_fallback(fb, acc),
                WalkFrame::InlineStep { children, ctx, base, groups_base, child_start } => {
                    if let Some(start) = child_start
                        && acc.elements.len() > start
                    {
                        inline_groups.push(start..acc.elements.len());
                    }
                    if let Some((&first, rest)) = children.split_first() {
                        let start = Some(acc.elements.len());
                        stack.push(WalkFrame::InlineStep { children: rest, ctx, base, groups_base, child_start: start });
                        stack.push(WalkFrame::InteractiveOnly { id: first, ctx, include_named_images: true });
                    } else {
                        reorder_inline_groups(base, &inline_groups[groups_base..], acc);
                        inline_groups.truncate(groups_base);
                    }
                }
            }
        }
    }

    fn step_enter(
        &self,
        id: NodeId,
        ctx: WalkCtx,
        acc: &mut WalkAcc,
        stack: &mut Vec<WalkFrame<'a>>,
        groups_base: usize,
    ) {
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
            stack.extend(node.children().iter().rev().map(|&id| WalkFrame::Enter { id, ctx: child_ctx }));
            return;
        }

        let emit_flags = ctx.flags;
        let inline_child_ctx = WalkCtx {
            flags: child_flags | CTX_IN_INLINE_CHILDREN | CTX_TEXT_READ_ANCESTOR,
            ..child_ctx
        };
        let text_read_child_ctx = WalkCtx { flags: child_flags | CTX_TEXT_READ_ANCESTOR, ..child_ctx };

        if is_atomic_control(role) {
            let has_interactive_desc =
                self.has_interactive_descendant_cached(id.0, node, &mut acc.interactive_desc);
            self.push_element(id, node, ctx.transform, raw_frame, ctx.clip, scroll, in_modal, is_focused, emit_flags, acc);
            self.finish_leaf_or_interactive_children(node, text_read_child_ctx, has_interactive_desc, acc, stack);
            return;
        }

        if role == Role::Heading {
            self.push_element(id, node, ctx.transform, raw_frame, ctx.clip, scroll, in_modal, is_focused, emit_flags, acc);
            push_inline_children(node.children(), inline_child_ctx, acc.elements.len(), groups_base, stack);
            return;
        }

        if role == Role::Label {
            if let Some((frame, clipped_empty)) = compute_frame(raw_frame, ctx.clip, is_focused) {
                let label = self.resolve_label_acc(node, acc);
                if label.is_some() || is_node_actionable(node, is_focused) {
                    self.push_computed(id, node, ctx.transform, ctx.clip, frame, clipped_empty, scroll, in_modal, is_focused, emit_flags, label, acc);
                }
            }
            push_inline_children(node.children(), inline_child_ctx, acc.elements.len(), groups_base, stack);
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
            self.finish_leaf_or_interactive_children(node, text_read_child_ctx, has_interactive_desc, acc, stack);
            return;
        }

        if is_item_or_text_container(role) {
            let (has_own_prose, non_prose_only) = self.inspect_own_prose(node, acc);
            if non_prose_only {
                self.push_element(id, node, ctx.transform, raw_frame, ctx.clip, scroll, in_modal, is_focused, emit_flags | CTX_HAS_OWN_PROSE, acc);
                push_inline_children(node.children(), inline_child_ctx, acc.elements.len(), groups_base, stack);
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
            let sub_ctx = if has_own_prose { text_read_child_ctx } else { child_ctx };
            stack.push(WalkFrame::Fallback(FallbackFrame {
                id, node, ctx, raw_frame, scroll, in_modal, is_focused,
                before: acc.elements.len(),
                kind: FallbackKind::ItemOrText { actionable },
            }));
            stack.extend(node.children().iter().rev().map(|&id| WalkFrame::Enter { id, ctx: sub_ctx }));
            return;
        }

        if is_status_or_meter(role) {
            let (has_own_prose, non_prose_only) = self.inspect_own_prose(node, acc);
            if non_prose_only {
                self.push_element(id, node, ctx.transform, raw_frame, ctx.clip, scroll, in_modal, is_focused, emit_flags | CTX_HAS_OWN_PROSE, acc);
                push_inline_children(node.children(), inline_child_ctx, acc.elements.len(), groups_base, stack);
                return;
            }
            let sub_ctx = if has_own_prose { text_read_child_ctx } else { child_ctx };
            let has_interactive_desc =
                self.has_interactive_descendant_cached(id.0, node, &mut acc.interactive_desc);
            stack.push(WalkFrame::Fallback(FallbackFrame {
                id, node, ctx, raw_frame, scroll, in_modal, is_focused,
                before: acc.elements.len(),
                kind: FallbackKind::StatusOrMeter,
            }));
            if has_interactive_desc {
                stack.extend(node.children().iter().rev().map(|&id| WalkFrame::Enter { id, ctx: sub_ctx }));
            }
            return;
        }

        let leaf_fallback = role != Role::GenericContainer && role != Role::ScrollView;
        if leaf_fallback || (!ctx.is_root && self.has_direct_label(node)) {
            stack.push(WalkFrame::Fallback(FallbackFrame {
                id, node, ctx, raw_frame, scroll, in_modal, is_focused,
                before: acc.elements.len(),
                kind: FallbackKind::Container { leaf_fallback },
            }));
        }
        stack.extend(node.children().iter().rev().map(|&id| WalkFrame::Enter { id, ctx: child_ctx }));
    }

    fn step_fallback(&self, fb: FallbackFrame<'a>, acc: &mut WalkAcc) {
        if acc.elements.len() != fb.before {
            if !fb.ctx.is_root && matches!(fb.kind, FallbackKind::Container { .. }) {
                super::groups::record_group(self, fb.id, fb.node, fb.raw_frame, fb.ctx.clip, fb.is_focused, fb.before, acc);
            }
            return;
        }
        let emit_flags = fb.ctx.flags;
        match fb.kind {
            FallbackKind::ItemOrText { actionable } => {
                if let Some((frame, clipped_empty)) = compute_frame(fb.raw_frame, fb.ctx.clip, fb.is_focused) {
                    let label = self.resolve_label_acc(fb.node, acc);
                    if actionable || label.is_some() || fb.node.value().is_some_and(non_blank) {
                        self.push_computed(fb.id, fb.node, fb.ctx.transform, fb.ctx.clip, frame, clipped_empty, fb.scroll, fb.in_modal, fb.is_focused, emit_flags, label, acc);
                    }
                }
            }
            FallbackKind::StatusOrMeter => {
                let label = self.resolve_label_acc(fb.node, acc);
                if label.is_some()
                    || fb.node.value().is_some_and(non_blank)
                    || fb.node.numeric_value().is_some()
                    || is_node_actionable(fb.node, fb.is_focused)
                {
                    if let Some((frame, clipped_empty)) = compute_frame(fb.raw_frame, fb.ctx.clip, fb.is_focused) {
                        self.push_computed(fb.id, fb.node, fb.ctx.transform, fb.ctx.clip, frame, clipped_empty, fb.scroll, fb.in_modal, fb.is_focused, emit_flags, label, acc);
                    }
                    self.mark_subtree_reachable(fb.node, &mut acc.reachable, &mut acc.has_shared_edges);
                }
            }
            FallbackKind::Container { leaf_fallback: true } => {
                if is_node_actionable(fb.node, fb.is_focused) || self.has_direct_label(fb.node) {
                    self.push_element(fb.id, fb.node, fb.ctx.transform, fb.raw_frame, fb.ctx.clip, fb.scroll, fb.in_modal, fb.is_focused, emit_flags, acc);
                }
            }
            FallbackKind::Container { leaf_fallback: false } => {}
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
        if node.children().is_empty() {
            return (true, true);
        }
        let mut seen = std::mem::take(&mut acc.seen);
        seen.clear();
        let mut stack: Vec<NodeId> = node.children().iter().copied().rev().collect();
        let mut all_non_prose = true;
        while let Some(cid) = stack.pop() {
            if !seen.insert(cid.0) {
                continue;
            }
            let Some(child) = self.node(cid) else { continue };
            let child_focused = self.focus() == cid;
            if (!child_focused && child.is_hidden()) || is_internal_text_node(child) {
                continue;
            }
            let role = child.role();
            if is_atomic_control(role) || matches!(role, Role::Image | Role::Canvas | Role::SvgRoot) {
                continue;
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
                stack.extend(child.children().iter().copied().rev());
                continue;
            }
            all_non_prose = false;
            break;
        }
        acc.seen = seen;
        (true, all_non_prose)
    }

    fn is_named_inline_image(&self, node: &Node, acc: &mut WalkAcc) -> bool {
        matches!(node.role(), Role::Image | Role::Canvas | Role::SvgRoot)
            && (node.description().is_some_and(non_blank) || self.resolve_label_acc(node, acc).is_some())
    }

    fn finish_leaf_or_interactive_children(
        &self,
        node: &'a Node,
        child_ctx: WalkCtx,
        has_interactive_desc: bool,
        acc: &mut WalkAcc,
        stack: &mut Vec<WalkFrame<'a>>,
    ) {
        if has_interactive_desc {
            stack.extend(node.children().iter().rev().map(|&id| WalkFrame::InteractiveOnly { id, ctx: child_ctx, include_named_images: false }));
        } else {
            self.mark_subtree_reachable(node, &mut acc.reachable, &mut acc.has_shared_edges);
        }
    }

    fn step_interactive_only(
        &self,
        id: NodeId,
        ctx: WalkCtx,
        include_named_images: bool,
        acc: &mut WalkAcc,
        stack: &mut Vec<WalkFrame<'a>>,
    ) {
        if acc.reachable.contains(&id.0) {
            acc.has_shared_edges = true;
            return;
        }
        let Some(node) = self.node(id) else { return };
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
            stack.push(WalkFrame::Enter { id, ctx });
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
        stack.extend(node.children().iter().rev().map(|&id| WalkFrame::InteractiveOnly { id, ctx: next_ctx, include_named_images }));
    }

    fn mark_subtree_reachable(
        &self,
        node: &'a Node,
        reachable: &mut FxHashSet<u64>,
        has_shared_edges: &mut bool,
    ) {
        let mut stack = Vec::new();
        let mut cur = node;
        loop {
            for &cid in cur.children() {
                if reachable.insert(cid.0) {
                    if let Some(child) = self.node(cid)
                        && !child.children().is_empty()
                    {
                        stack.push(child);
                    }
                } else {
                    *has_shared_edges = true;
                }
            }
            let Some(next) = stack.pop() else { return };
            cur = next;
        }
    }

    #[doc(hidden)] pub fn has_interactive_descendant_cached(
        &self,
        id: u64,
        node: &Node,
        cache: &mut rune_core::fx::FxHashMap<u64, Option<bool>>,
    ) -> bool {
        match cache.get(&id).copied() {
            Some(Some(val)) => return val,
            Some(None) => return false,
            None => {}
        }
        if node.children().is_empty() {
            cache.insert(id, Some(false));
            return false;
        }
        cache.insert(id, None);
        let mut stack = vec![InteractiveFrame {
            id,
            children: node.children(),
            found: false,
            hit_cycle: false,
        }];
        let mut result = false;
        while let Some(frame) = stack.last_mut() {
            if frame.found {
                let done_id = frame.id;
                stack.pop();
                cache.insert(done_id, Some(true));
                if let Some(parent) = stack.last_mut() {
                    parent.found = true;
                } else {
                    result = true;
                }
                continue;
            }
            let Some((&cid, rest)) = frame.children.split_first() else {
                let done_id = frame.id;
                let hit_cycle = frame.hit_cycle;
                stack.pop();
                if hit_cycle {
                    cache.remove(&done_id);
                } else {
                    cache.insert(done_id, Some(false));
                }
                if let Some(parent) = stack.last_mut() {
                    parent.hit_cycle |= hit_cycle;
                }
                continue;
            };
            frame.children = rest;
            let Some(child) = self.node(cid) else { continue };
            let is_focused = self.focus() == cid;
            if (!is_focused && child.is_hidden()) || is_internal_text_node(child) {
                continue;
            }
            if is_node_actionable(child, is_focused) || is_atomic_control(child.role()) {
                frame.found = true;
                continue;
            }
            match cache.get(&cid.0).copied() {
                Some(Some(true)) => frame.found = true,
                Some(Some(false)) => {}
                Some(None) => frame.hit_cycle = true,
                None if child.children().is_empty() => {
                    cache.insert(cid.0, Some(false));
                }
                None => {
                    cache.insert(cid.0, None);
                    stack.push(InteractiveFrame {
                        id: cid.0,
                        children: child.children(),
                        found: false,
                        hit_cycle: false,
                    });
                }
            }
        }
        result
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

// `a11y/text.rs` emits inline links before inline icons regardless of byte offset.
// When both appear inside the same prose node with geometry, reorder child groups into
// visual reading order (top-to-bottom line bands, left-to-right within each band).
fn reorder_inline_groups(base: usize, ranges: &[std::ops::Range<usize>], acc: &mut WalkAcc) {
    if ranges.len() < 2 {
        return;
    }
    let (mut has_image, mut has_other) = (false, false);
    for range in ranges {
        let first = &acc.elements[range.start];
        if first.frame.is_empty() {
            return;
        }
        if matches!(first.role, Role::Image | Role::Canvas | Role::SvgRoot) {
            has_image = true;
        } else {
            has_other = true;
        }
    }
    if !has_image || !has_other {
        return;
    }
    let mut groups: Vec<(usize, std::ops::Range<usize>, IosFrame)> = ranges
        .iter()
        .enumerate()
        .map(|(orig, range)| (orig, range.clone(), acc.elements[range.start].frame))
        .collect();
    // Each group's index (`a.0`) is unique, so both comparators are strict total orders.
    rune_core::sort::small_sort_unstable_by(&mut groups, |a, b| {
        let ay = a.2.y + 0.5 * a.2.height;
        let by = b.2.y + 0.5 * b.2.height;
        ay.total_cmp(&by).then_with(|| a.2.x.total_cmp(&b.2.x)).then_with(|| a.0.cmp(&b.0)).is_lt()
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
