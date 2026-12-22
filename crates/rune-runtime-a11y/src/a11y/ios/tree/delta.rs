//! Reusable [`BridgeChangeHandler`] delta collector and `O(|dirty|)` in-place patcher for
//! [`super::IosTreeState`].

use rune_a11y::{A11yTree, Action, Affine, BridgeChangeHandler, ChangeFlags, Live, NodeId, NodeRef, Role};
use rune_core::fx::{FxHashMap, FxHashSet};

use super::{IosTreeState, IosWalker, sanitize_zoom};
use crate::a11y::ios::{
    IosElement, IosFrame, IosNotification, IosUpdateOutcome, clean_announcement, is_atomic_control,
    is_item_or_text_container, is_node_actionable, is_scroll_container, is_status_or_meter,
    mul_affine, non_blank, scroll_axes_of, transform_rect,
};
use crate::a11y::tree::ANNOUNCER;

pub(super) const CTX_IN_INLINE_CHILDREN: u8 = 1 << 0;
pub(super) const CTX_LIVE_ANCESTOR: u8 = 1 << 1;
pub(super) const CTX_TEXT_READ_ANCESTOR: u8 = 1 << 2;
pub(super) const CTX_HAS_OWN_PROSE: u8 = 1 << 3;

const IOS_UPD_SELF: u8 = 1 << 0;
const IOS_UPD_TEXT: u8 = 1 << 1;
const IOS_UPD_DESC: u8 = 1 << 2;
const IOS_UPD_GEOM: u8 = 1 << 3;
const IOS_UPD_LABELLED_BY: u8 = 1 << 4;

#[cfg(test)]
#[derive(Default)]
pub(super) struct IosStats {
    pub(super) full_rebuilds: usize,
    pub(super) incremental_updates: usize,
}

#[cfg(not(test))]
#[derive(Default)]
pub(super) struct IosStats;

#[cfg(test)]
impl IosStats {
    #[inline(always)] pub(super) fn record(&mut self, incremental: bool) {
        if incremental { self.incremental_updates += 1; } else { self.full_rebuilds += 1; }
    }
}

#[cfg(not(test))]
impl IosStats {
    #[inline(always)] pub(super) fn record(&mut self, _incremental: bool) {}
}

/// Inherited walk context stored parallel to `IosTreeState::elements` for in-place patching.
#[derive(Clone, Copy)]
pub(super) struct ElementCtx {
    pub(super) parent_transform: Affine,
    pub(super) clip: Option<IosFrame>,
    pub(super) scroll: Option<(NodeId, (bool, bool))>,
    pub(super) in_modal: bool,
    pub(super) clipped_empty: bool,
    pub(super) flags: u8,
}

#[derive(Default)]
pub(super) struct IosDelta {
    pub(super) full_rebuild: bool,
    root_id: Option<NodeId>,
    has_labelled_by: bool,
    announcer_dirty: bool,
    label_sources: Vec<NodeId>,
    updated: Vec<(NodeId, u8)>,
    limit: usize,
}

impl IosDelta {
    pub(super) fn reset(
        &mut self,
        eligible: bool,
        root_id: Option<NodeId>,
        has_labelled_by: bool,
        limit: usize,
    ) {
        self.full_rebuild = !eligible;
        self.root_id = root_id;
        self.has_labelled_by = has_labelled_by;
        self.announcer_dirty = false;
        self.label_sources.clear();
        self.updated.clear();
        self.limit = limit;
    }
}

impl BridgeChangeHandler for IosDelta {
    fn node_added(&mut self, _node: &NodeRef<'_>) {
        self.full_rebuild = true;
    }

    fn node_updated(&mut self, old_ref: &NodeRef<'_>, new_ref: &NodeRef<'_>, flags: ChangeFlags) {
        if self.full_rebuild {
            return;
        }
        let id = new_ref.id();
        let old = old_ref.data();
        let new = new_ref.data();
        if id == ANNOUNCER {
            self.announcer_dirty = true;
            if self.has_labelled_by
                && (flags.contains(ChangeFlags::ROLE_OR_FLAGS)
                    || flags.contains(ChangeFlags::TEXT_OR_VALUE))
            {
                self.label_sources.push(id);
            }
            return;
        }
        if Some(id) == self.root_id {
            if flags.contains(ChangeFlags::CHILDREN) && old.children() != new.children() {
                self.full_rebuild = true;
                return;
            }
            if flags.contains(ChangeFlags::ROLE_OR_FLAGS)
                && (old.role() != new.role() || old.is_modal() != new.is_modal())
            {
                self.full_rebuild = true;
                return;
            }
            if self.has_labelled_by
                && (flags.contains(ChangeFlags::ROLE_OR_FLAGS)
                    || flags.contains(ChangeFlags::TEXT_OR_VALUE))
            {
                self.label_sources.push(id);
            }
            return;
        }

        if flags.contains(ChangeFlags::CHILDREN) && old.children() != new.children() {
            self.full_rebuild = true;
            return;
        }

        let mut bits = 0u8;
        if flags.contains(ChangeFlags::ROLE_OR_FLAGS) {
            if old.role() != new.role()
                || old.is_hidden() != new.is_hidden()
                || old.clips_children() != new.clips_children()
                || old.is_modal() != new.is_modal()
                || scroll_axes_of(old) != scroll_axes_of(new)
                || is_scroll_container(old) != is_scroll_container(new)
                || is_node_actionable(old, false) != is_node_actionable(new, false)
            {
                self.full_rebuild = true;
                return;
            }
            if old.is_disabled() != new.is_disabled()
                || old.is_read_only() != new.is_read_only()
                || old.is_busy() != new.is_busy()
                || old.supports_action(Action::Click) != new.supports_action(Action::Click)
                || old.supports_action(Action::Expand) != new.supports_action(Action::Expand)
                || old.supports_action(Action::Collapse) != new.supports_action(Action::Collapse)
                || old.supports_action(Action::Focus) != new.supports_action(Action::Focus)
                || old.supports_action(Action::Increment) != new.supports_action(Action::Increment)
                || old.supports_action(Action::Decrement) != new.supports_action(Action::Decrement)
                || old.supports_action(Action::CustomAction)
                    != new.supports_action(Action::CustomAction)
                || old.supports_action(Action::ScrollIntoView)
                    != new.supports_action(Action::ScrollIntoView)
            {
                bits |= IOS_UPD_SELF;
            }
        }

        // `UpdateKind::ScrolledOnly` omits diffing `NodeMore` and reports only
        // `BOUNDS_OR_TRANSFORM | NUMERIC_OR_SCROLL`; inspect `NodeMore` fields we read.
        let scrolled_only_flags = flags
            .contains(ChangeFlags::BOUNDS_OR_TRANSFORM.union(ChangeFlags::NUMERIC_OR_SCROLL));

        if flags.contains(ChangeFlags::TEXT_OR_VALUE) {
            if old.label() != new.label() || old.value() != new.value() {
                bits |= IOS_UPD_SELF | IOS_UPD_TEXT;
            }
        }
        if flags.contains(ChangeFlags::TEXT_OR_VALUE) || scrolled_only_flags {
            if old.description() != new.description()
                || old.role_description() != new.role_description()
            {
                bits |= IOS_UPD_SELF | IOS_UPD_DESC;
            }
            if old.placeholder() != new.placeholder() {
                bits |= IOS_UPD_SELF;
            }
        }

        if flags.contains(ChangeFlags::BOUNDS_OR_TRANSFORM) {
            if !opt_affine_bits_eq(old.transform(), new.transform()) {
                if !new.children().is_empty() {
                    self.full_rebuild = true;
                    return;
                }
                bits |= IOS_UPD_SELF | IOS_UPD_GEOM;
            }
            if old.bounds() != new.bounds() {
                if new.clips_children() && !new.children().is_empty() {
                    self.full_rebuild = true;
                    return;
                }
                bits |= IOS_UPD_SELF | IOS_UPD_GEOM;
            }
        }

        if flags.contains(ChangeFlags::NUMERIC_OR_SCROLL)
            && (!opt_f64_bits_eq(old.numeric_value(), new.numeric_value())
                || !opt_f64_bits_eq(old.min_numeric_value(), new.min_numeric_value())
                || !opt_f64_bits_eq(old.max_numeric_value(), new.max_numeric_value()))
        {
            bits |= IOS_UPD_SELF;
        }

        if flags.contains(ChangeFlags::SELECTION_OR_STATE) || scrolled_only_flags {
            if old.live() != new.live() {
                self.full_rebuild = true;
                return;
            }
            if old.is_selected() != new.is_selected()
                || old.is_expanded() != new.is_expanded()
                || old.toggled() != new.toggled()
                || old.aria_current() != new.aria_current()
                || old.custom_actions() != new.custom_actions()
            {
                bits |= IOS_UPD_SELF;
            }
        }

        if flags.contains(ChangeFlags::RELATIONS_OR_META) || scrolled_only_flags {
            if old.class_name() != new.class_name() || old_ref.parent_id() != new_ref.parent_id() {
                self.full_rebuild = true;
                return;
            }
            if old.labelled_by() != new.labelled_by() {
                bits |= IOS_UPD_SELF | IOS_UPD_TEXT | IOS_UPD_LABELLED_BY;
            }
            if old.author_id() != new.author_id() {
                bits |= IOS_UPD_SELF;
            }
        }

        if bits == 0 {
            return;
        }
        if self.updated.len() >= self.limit {
            self.full_rebuild = true;
            return;
        }
        self.updated.push((id, bits));
    }

    fn focus_moved(&mut self, _old_node: Option<&NodeRef<'_>>, _new_node: Option<&NodeRef<'_>>) {
        // Raw `A11yTree::focus_id()` is checked directly in `try_apply_delta`.
    }

    fn node_removed(&mut self, _node: &NodeRef<'_>) {
        self.full_rebuild = true;
    }
}

struct ElementPatch {
    idx: usize,
    id: NodeId,
    element: IosElement,
    clipped_empty: bool,
    live_patch: Option<Option<String>>,
    labelled_by_changed: bool,
}

impl IosTreeState {
    pub(super) fn try_apply_delta(
        &mut self,
        delta: &IosDelta,
        zoom: f32,
    ) -> Option<IosUpdateOutcome> {
        let next_zoom = sanitize_zoom(zoom);
        if !self.initialized
            || self.has_shared_edges
            || delta.full_rebuild
            || !self
                .last_zoom
                .is_some_and(|prev| prev.to_bits() == next_zoom.to_bits())
        {
            return None;
        }
        let shared = self.shared.clone()?;
        let tree = shared.read();
        if tree.is_empty() {
            return None;
        }
        let root = tree.root_id();
        if self.last_root_id != Some(root) {
            return None;
        }
        for &src in &delta.label_sources {
            if self.labelled_by_rev.contains_key(&src.0) {
                return None;
            }
        }

        let focus = tree.focus_id();
        let old_focus = self.last_raw_focus.unwrap_or(root);
        let raw_focus_changed = focus != old_focus;
        if raw_focus_changed {
            for fid in [old_focus, focus] {
                if fid == root {
                    continue;
                }
                let Some(entry) = tree.entry(fid) else {
                    continue;
                };
                if entry.node.is_hidden()
                    || is_node_actionable(&entry.node, false)
                        != is_node_actionable(&entry.node, true)
                {
                    return None;
                }
                let &idx = self.index_by_node.get(&fid.0)?;
                if fid == old_focus && self.element_ctx[idx].clipped_empty {
                    return None;
                }
            }
        }

        if delta.updated.is_empty() && !raw_focus_changed && !delta.announcer_dirty {
            return Some(IosUpdateOutcome::default());
        }

        // Phase 1: Validate every update and build staged replacements without mutating `self`.
        let mut merged: FxHashMap<u64, u8> = FxHashMap::default();
        for &(id, bits) in &delta.updated {
            if (bits & IOS_UPD_TEXT) != 0 && self.labelled_by_rev.contains_key(&id.0) {
                return None;
            }
            if self.index_by_node.contains_key(&id.0) {
                merged
                    .entry(id.0)
                    .and_modify(|b| *b |= bits)
                    .or_insert(bits);
                continue;
            }
            let entry = tree.entry(id)?;
            let node = &entry.node;
            // `text_runs_text` reads direct `TextRun` values regardless of `is_hidden()`, so check
            // a `TextRun`'s parent before skipping hidden/unreachable nodes.
            if node.role() == Role::TextRun {
                let Some((pid, _)) = entry.parent() else {
                    continue;
                };
                if pid == ANNOUNCER || ((bits & IOS_UPD_TEXT) == 0 && node.is_hidden() && id != focus) {
                    continue;
                }
                if pid != root
                    && pid != focus
                    && tree.entry(pid).is_some_and(|e| e.node.is_hidden())
                {
                    continue;
                }
                if !self.last_reachable.contains(&pid.0) {
                    if has_reachable_unhidden_ancestor(&tree, root, focus, pid, &self.last_reachable) {
                        return None;
                    }
                    continue;
                }
                if node.children().is_empty()
                    && (bits & !(IOS_UPD_SELF | IOS_UPD_TEXT)) == 0
                    && self.index_by_node.contains_key(&pid.0)
                {
                    merged
                        .entry(pid.0)
                        .and_modify(|b| *b |= IOS_UPD_SELF | IOS_UPD_TEXT)
                        .or_insert(IOS_UPD_SELF | IOS_UPD_TEXT);
                    continue;
                }
                return None;
            }
            if node.is_hidden() && id != focus {
                continue;
            }
            if !self.last_reachable.contains(&id.0) {
                if has_reachable_unhidden_ancestor(&tree, root, focus, id, &self.last_reachable) {
                    return None;
                }
                continue;
            }
            return None;
        }

        let walker = IosWalker(&tree);
        let mut seen = std::mem::take(&mut self.walk_scratch.seen);
        let mut patches = Vec::with_capacity(merged.len());
        let ok = (|| -> Option<()> {
            for (raw, bits) in merged {
                let id = NodeId(raw);
                let &idx = self.index_by_node.get(&raw)?;
                let ctx = self.element_ctx[idx];
                if (bits & IOS_UPD_GEOM) != 0 && (ctx.flags & CTX_IN_INLINE_CHILDREN) != 0 {
                    return None;
                }
                if (bits & (IOS_UPD_TEXT | IOS_UPD_DESC)) != 0
                    && (ctx.flags
                        & (CTX_LIVE_ANCESTOR | CTX_IN_INLINE_CHILDREN | CTX_TEXT_READ_ANCESTOR))
                        != 0
                {
                    return None;
                }
                let node = &tree.entry(id)?.node;
                let role = node.role();
                let is_focused = focus == id;
                if (bits & IOS_UPD_TEXT) != 0
                    && !node.children().is_empty()
                    && (is_item_or_text_container(role) || is_status_or_meter(role))
                {
                    return None;
                }
                if (bits & IOS_UPD_DESC) != 0 && (ctx.flags & CTX_HAS_OWN_PROSE) != 0 {
                    return None;
                }
                let transform = match node.transform() {
                    Some(local) => mul_affine(ctx.parent_transform, *local),
                    None => ctx.parent_transform,
                };
                let raw_frame = node.bounds().map(|r| transform_rect(transform, r));
                let (frame, clipped_empty) =
                    super::walk::compute_frame(raw_frame, ctx.clip, is_focused)?;
                let label = walker.resolve_label_with_seen(node, &mut seen);
                let still_emitted = if is_atomic_control(role) || role == Role::Heading {
                    true
                } else if role == Role::Label {
                    label.is_some() || is_node_actionable(node, is_focused)
                } else if matches!(role, Role::Image | Role::Canvas | Role::SvgRoot) {
                    label.is_some()
                        || node.description().is_some_and(non_blank)
                        || is_node_actionable(node, is_focused)
                } else if is_item_or_text_container(role) {
                    is_node_actionable(node, is_focused)
                        || label.is_some()
                        || node.value().is_some_and(non_blank)
                } else if is_status_or_meter(role) {
                    label.is_some()
                        || node.value().is_some_and(non_blank)
                        || node.numeric_value().is_some()
                        || is_node_actionable(node, is_focused)
                } else {
                    is_node_actionable(node, is_focused) || walker.has_direct_label(node)
                };
                if !still_emitted {
                    return None;
                }
                let live_patch = matches!(node.live(), Some(Live::Polite | Live::Assertive))
                    .then(|| walker.resolve_spoken_text_with_seen(node, &mut seen));
                let element = walker.build_element(
                    id,
                    node,
                    frame,
                    ctx.scroll,
                    ctx.in_modal,
                    is_focused,
                    label,
                );
                patches.push(ElementPatch {
                    idx,
                    id,
                    element,
                    clipped_empty,
                    live_patch,
                    labelled_by_changed: (bits & IOS_UPD_LABELLED_BY) != 0,
                });
            }
            Some(())
        })();
        self.walk_scratch.seen = seen;
        ok?;

        // Phase 2: Commit staged patches in place (announcer before live regions).
        let mut notifications = Vec::new();
        if delta.announcer_dirty {
            let raw_announcer = read_announcer(&tree);
            if raw_announcer != self.last_announcer {
                if let Some(ref raw) = raw_announcer {
                    let spoken = clean_announcement(raw);
                    if !spoken.is_empty() {
                        notifications.push(IosNotification::Announcement(spoken));
                    }
                }
                self.last_announcer = raw_announcer;
            }
        }

        if patches.len() > 1 {
            patches.sort_unstable_by_key(|p| p.id.0);
        }
        let mut changed = false;
        for patch in &mut patches {
            if self.elements[patch.idx] != patch.element {
                std::mem::swap(&mut self.elements[patch.idx], &mut patch.element);
                changed = true;
            }
            self.element_ctx[patch.idx].clipped_empty = patch.clipped_empty;
            if patch.labelled_by_changed
                && let Some(node) = tree.entry(patch.id).map(|e| &e.node)
            {
                update_labelled_by(
                    &mut self.labelled_by_fwd,
                    &mut self.labelled_by_rev,
                    patch.id,
                    node.labelled_by(),
                );
            }
            if let Some(live_opt) = patch.live_patch.take() {
                match live_opt {
                    Some(text) => {
                        if !text.is_empty()
                            && self.last_live.get(&patch.id.0).map(String::as_str)
                                != Some(text.as_str())
                        {
                            notifications.push(IosNotification::Announcement(text.clone()));
                        }
                        self.last_live.insert(patch.id.0, text);
                    }
                    None => {
                        self.last_live.remove(&patch.id.0);
                    }
                }
            }
        }

        if raw_focus_changed {
            for fid in [old_focus, focus] {
                if fid == root {
                    continue;
                }
                if let Some(&idx) = self.index_by_node.get(&fid.0) {
                    let want = fid == focus;
                    if self.elements[idx].focused != want {
                        self.elements[idx].focused = want;
                        changed = true;
                    }
                }
            }
        }

        let new_focus =
            (focus != root && self.index_by_node.contains_key(&focus.0)).then_some(focus);
        let focus_moved = new_focus != self.last_focus;
        if changed || focus_moved {
            notifications.push(IosNotification::LayoutChanged {
                focus: focus_moved.then_some(new_focus).flatten(),
            });
        }
        self.last_focus = new_focus;
        self.last_raw_focus = Some(focus);
        Some(IosUpdateOutcome {
            changed,
            notifications,
        })
    }
}

fn has_reachable_unhidden_ancestor(
    tree: &A11yTree,
    root: NodeId,
    focus: NodeId,
    mut cur: NodeId,
    last_reachable: &FxHashSet<u64>,
) -> bool {
    let cap = tree.node_count();
    for _ in 0..=cap {
        if cur == ANNOUNCER {
            return false;
        }
        let Some(entry) = tree.entry(cur) else {
            return false;
        };
        if cur != root && cur != focus && entry.node.is_hidden() {
            return false;
        }
        if last_reachable.contains(&cur.0) {
            return true;
        }
        let Some((pid, _)) = entry.parent() else {
            return false;
        };
        cur = pid;
    }
    true
}

#[inline]
pub(super) fn read_announcer(tree: &A11yTree) -> Option<String> {
    tree.entry(ANNOUNCER)
        .and_then(|e| e.node.label())
        .filter(|s| !clean_announcement(s).is_empty())
        .map(str::to_owned)
}

pub(super) fn record_labelled_by(
    fwd: &mut FxHashMap<u64, Vec<NodeId>>,
    rev: &mut FxHashMap<u64, Vec<NodeId>>,
    id: NodeId,
    targets: &[NodeId],
) {
    if targets.is_empty() || fwd.contains_key(&id.0) {
        return;
    }
    fwd.insert(id.0, targets.to_vec());
    for &t in targets {
        let refs = rev.entry(t.0).or_default();
        if !refs.contains(&id) {
            refs.push(id);
        }
    }
}

fn update_labelled_by(
    fwd: &mut FxHashMap<u64, Vec<NodeId>>,
    rev: &mut FxHashMap<u64, Vec<NodeId>>,
    id: NodeId,
    targets: &[NodeId],
) {
    if let Some(old) = fwd.remove(&id.0) {
        for t in old {
            if let Some(refs) = rev.get_mut(&t.0) {
                refs.retain(|&r| r != id);
                if refs.is_empty() {
                    rev.remove(&t.0);
                }
            }
        }
    }
    record_labelled_by(fwd, rev, id, targets);
}

#[inline]
fn opt_f64_bits_eq(a: Option<f64>, b: Option<f64>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => x.to_bits() == y.to_bits(),
        _ => false,
    }
}

#[inline]
fn opt_affine_bits_eq(a: Option<&Affine>, b: Option<&Affine>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => {
            let xc = x.as_coeffs();
            let yc = y.as_coeffs();
            xc[0].to_bits() == yc[0].to_bits()
                && xc[1].to_bits() == yc[1].to_bits()
                && xc[2].to_bits() == yc[2].to_bits()
                && xc[3].to_bits() == yc[3].to_bits()
                && xc[4].to_bits() == yc[4].to_bits()
                && xc[5].to_bits() == yc[5].to_bits()
        }
        _ => false,
    }
}
