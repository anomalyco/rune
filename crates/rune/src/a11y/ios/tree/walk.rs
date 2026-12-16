//! Walks the mirrored tree in reading order and collects UIKit accessibility elements.

use rune_a11y::{Action, Live, Node, NodeId, Role};
use rune_core::fx::FxHashSet;

use super::{IosWalker, WalkAcc, WalkCtx};
use crate::a11y::ios::{
    IosCustomAction, IosElement, IosFrame, IosTraits, is_atomic_control, is_internal_text_node,
    is_item_or_text_container, is_node_actionable, is_scroll_container, is_status_or_meter,
    mul_affine, non_blank, resolve_hint, resolve_value, scroll_axes_of, supports_activate,
    traits_for_node, transform_rect,
};
use crate::a11y::tree::ANNOUNCER;

impl IosWalker<'_> {
    pub(super) fn walk(&self, id: NodeId, ctx: WalkCtx, acc: &mut WalkAcc) {
        if !acc.reachable.insert(id.0) {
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

        if !ctx.is_root
            && matches!(node.live(), Some(Live::Polite | Live::Assertive))
            && let Some(spoken) = self.resolve_spoken_text(node)
        {
            acc.live_now.insert(id.0, spoken);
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

        let child_ctx = WalkCtx {
            transform,
            clip: child_clip,
            scroll,
            in_modal,
            is_root: false,
        };

        if ctx.is_root || role == Role::Window {
            for &child in node.children() {
                self.walk(child, child_ctx, acc);
            }
            return;
        }

        if is_atomic_control(role) {
            let has_interactive_desc =
                self.has_interactive_descendant_cached(id.0, node, &mut acc.interactive_desc);
            self.push_element(id, node, raw_frame, ctx.clip, scroll, in_modal, is_focused, acc);
            self.finish_leaf_or_interactive_children(node, child_ctx, has_interactive_desc, acc);
            return;
        }

        if role == Role::Heading {
            self.push_element(id, node, raw_frame, ctx.clip, scroll, in_modal, is_focused, acc);
            self.walk_inline_children(node, child_ctx, acc);
            return;
        }

        if role == Role::Label {
            if self.resolve_label(node).is_some() || is_node_actionable(node, is_focused) {
                self.push_element(id, node, raw_frame, ctx.clip, scroll, in_modal, is_focused, acc);
            }
            self.walk_inline_children(node, child_ctx, acc);
            return;
        }

        if matches!(role, Role::Image | Role::Canvas | Role::SvgRoot) {
            let has_interactive_desc =
                self.has_interactive_descendant_cached(id.0, node, &mut acc.interactive_desc);
            if self.resolve_label(node).is_some()
                || node.description().is_some_and(non_blank)
                || is_node_actionable(node, is_focused)
            {
                self.push_element(id, node, raw_frame, ctx.clip, scroll, in_modal, is_focused, acc);
            }
            self.finish_leaf_or_interactive_children(node, child_ctx, has_interactive_desc, acc);
            return;
        }

        if is_item_or_text_container(role) {
            if self.has_own_prose_without_prose_children(node) {
                self.push_element(id, node, raw_frame, ctx.clip, scroll, in_modal, is_focused, acc);
                self.walk_inline_children(node, child_ctx, acc);
                return;
            }
            let actionable = is_node_actionable(node, is_focused);
            if actionable
                && !self.has_interactive_descendant_cached(id.0, node, &mut acc.interactive_desc)
            {
                self.push_element(id, node, raw_frame, ctx.clip, scroll, in_modal, is_focused, acc);
                self.mark_subtree_reachable(node, &mut acc.reachable);
                return;
            }
            let before = acc.elements.len();
            for &child in node.children() {
                self.walk(child, child_ctx, acc);
            }
            if acc.elements.len() == before
                && (actionable
                    || self.resolve_label(node).is_some()
                    || node.value().is_some_and(non_blank))
            {
                self.push_element(id, node, raw_frame, ctx.clip, scroll, in_modal, is_focused, acc);
            }
            return;
        }

        if is_status_or_meter(role) {
            if self.has_own_prose_without_prose_children(node) {
                self.push_element(id, node, raw_frame, ctx.clip, scroll, in_modal, is_focused, acc);
                self.walk_inline_children(node, child_ctx, acc);
                return;
            }
            let before = acc.elements.len();
            if self.has_interactive_descendant_cached(id.0, node, &mut acc.interactive_desc) {
                for &child in node.children() {
                    self.walk(child, child_ctx, acc);
                }
            }
            if acc.elements.len() == before
                && (self.resolve_label(node).is_some()
                    || node.value().is_some_and(non_blank)
                    || node.numeric_value().is_some()
                    || is_node_actionable(node, is_focused))
            {
                self.push_element(id, node, raw_frame, ctx.clip, scroll, in_modal, is_focused, acc);
                self.mark_subtree_reachable(node, &mut acc.reachable);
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
            && (is_node_actionable(node, is_focused) || self.direct_label(node).is_some())
        {
            self.push_element(id, node, raw_frame, ctx.clip, scroll, in_modal, is_focused, acc);
        }
    }

    fn has_own_prose_without_prose_children(&self, node: &Node) -> bool {
        let has_own_prose = self.direct_label(node).is_some()
            || node.value().is_some_and(non_blank)
            || self.text_runs_text(node).is_some();
        if !has_own_prose {
            return false;
        }
        let mut seen = FxHashSet::default();
        node.children()
            .iter()
            .all(|&cid| self.is_non_prose_descendant(cid, &mut seen))
    }

    fn is_non_prose_descendant(&self, cid: NodeId, seen: &mut FxHashSet<u64>) -> bool {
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
        if matches!(role, Role::GenericContainer | Role::Group)
            && !is_node_actionable(child, child_focused)
            && self.direct_label(child).is_none()
            && !child.value().is_some_and(non_blank)
            && !child.description().is_some_and(non_blank)
            && !child.role_description().is_some_and(non_blank)
            && self.text_runs_text(child).is_none()
        {
            return child
                .children()
                .iter()
                .all(|&grandchild| self.is_non_prose_descendant(grandchild, seen));
        }
        false
    }

    fn is_named_inline_image(&self, node: &Node) -> bool {
        matches!(node.role(), Role::Image | Role::Canvas | Role::SvgRoot)
            && (self.resolve_label(node).is_some() || node.description().is_some_and(non_blank))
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

        let mut reordered = Vec::with_capacity(acc.elements.len() - base);
        let mut slots: Vec<Option<IosElement>> = acc.elements.drain(base..).map(Some).collect();
        for (_, range, _) in groups {
            for slot in &mut slots[(range.start - base)..(range.end - base)] {
                if let Some(el) = slot.take() {
                    reordered.push(el);
                }
            }
        }
        acc.elements.extend(reordered);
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
            self.mark_subtree_reachable(node, &mut acc.reachable);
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
        if is_node_actionable(node, is_focused)
            || is_atomic_control(node.role())
            || (include_named_images && self.is_named_inline_image(node))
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

    fn mark_subtree_reachable(&self, node: &Node, reachable: &mut FxHashSet<u64>) {
        for &cid in node.children() {
            if reachable.insert(cid.0)
                && let Some(child) = self.node(cid)
            {
                self.mark_subtree_reachable(child, reachable);
            }
        }
    }

    pub(super) fn has_interactive_descendant_cached(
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

    #[allow(clippy::too_many_arguments)]
    fn push_element(
        &self,
        id: NodeId,
        node: &Node,
        raw_frame: Option<IosFrame>,
        clip: Option<IosFrame>,
        scroll: Option<(NodeId, (bool, bool))>,
        in_modal: bool,
        is_focused: bool,
        acc: &mut WalkAcc,
    ) {
        let frame = match (raw_frame, clip) {
            (_, Some(c)) if c.is_empty() => {
                if !is_focused {
                    return;
                }
                c
            }
            (Some(f), Some(c)) if !f.is_empty() => {
                let clipped = f.intersect(c);
                if clipped.is_empty() {
                    if !is_focused {
                        return;
                    }
                    c
                } else {
                    clipped
                }
            }
            (Some(f), _) => f,
            (None, _) => IosFrame::default(),
        };

        let disabled = node.is_disabled();
        let label = self.resolve_label(node);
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

        acc.elements.push(IosElement {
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
        });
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

#[cfg(test)]
#[path = "walk_tests.rs"]
mod walk_tests;
