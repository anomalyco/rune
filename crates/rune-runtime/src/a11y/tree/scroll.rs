//! Scroll-only and lazy-paragraph-fill incremental accessibility tree updates.
//! Rebuilds scroll viewports, sticky subtree nodes (plus any owned text/link/icon sub-nodes),
//! and affected long-field `lines_box_id` containers without walking regular scrolling rows.

use std::hash::{Hash, Hasher};

use rune_a11y::{
    A11yTree as CanonicalTree, DetachMode, Node as AkNode, NodeId as AkId, Rect as AkRect, Role,
    UpdateKind,
};

use super::super::key_index::Relations;
use super::super::semantic::SemanticRevision;
use super::super::{node, text};
use super::update::TreeCommitTarget;
use super::{
    Changes, Stamp, Walk, WalkFlags, element_id, focus_now, is_top_sent_id, lines_box_id, rect, split_id,
};
use crate::runtime::semantic::{SemanticHost, SemanticView};

impl Walk {
    /// Active `El::a11y_clip` viewport in the node's content space.
    /// `None` when unclipped, `Some(None)` when nested viewports are disjoint.
    fn content_clip(&self, shift: [f64; 2]) -> Option<Option<AkRect>> {
        let r = self.clip?;
        if r.x0 > r.x1 || r.y0 > r.y1 {
            return Some(None);
        }
        Some(Some(rect(
            [r.x0 as f32, r.y0 as f32, r.width() as f32, r.height() as f32],
            shift,
        )))
    }

    #[doc(hidden)] pub fn clip_bounds(&self, bounds: AkRect, shift: [f64; 2]) -> Option<AkRect> {
        let Some(clip) = self.content_clip(shift) else {
            return Some(bounds);
        };
        let clip = clip?;
        let clipped = bounds.intersect(clip);
        // The intersection of disjoint boxes can also collapse onto the node's origin.
        (!clipped.is_empty() || (clipped == bounds && clip.contains(bounds.origin())))
            .then_some(clipped)
    }

    #[doc(hidden)] pub fn hash_clip(&self, h: &mut impl Hasher) {
        self.content_clip(self.shift)
            .map(|opt| opt.map(|r| [r.x0, r.y0, r.x1, r.y1].map(f64::to_bits)))
            .hash(h);
    }
}

/// Re-attaches walk-derived set/table/selection attributes from `old` onto a rebuilt node.
#[inline]
fn apply_scroll_attrs(old: &AkNode, built: &mut AkNode) {
    if let Some(size) = old.size_of_set() {
        built.set_size_of_set(size);
    }
    if let Some(pos) = old.position_in_set() {
        built.set_position_in_set(pos);
    }
    if let Some(ls) = old.list_style() {
        built.set_list_style(ls);
    }
    if let Some(rows) = old.row_count() {
        built.set_row_count(rows);
    }
    if let Some(row) = old.row_index() {
        built.set_row_index(row);
    }
    if built.text_selection().is_none()
        && let Some(&sel) = old.text_selection()
    {
        built.set_text_selection(sel);
    }
}

/// Re-attaches retained children and walk-derived attributes from `old` onto a rebuilt node.
#[inline]
fn apply_scroll_extras(old: &AkNode, built: &mut AkNode) {
    built.set_children(old.children().to_vec());
    apply_scroll_attrs(old, built);
}

struct ScrollUpsert {
    id: AkId,
    node: AkNode,
    print: u64,
    pass: u32,
    skip_if_equal: bool,
}

#[derive(Default)]
struct ScrollPlan {
    upserts: Vec<ScrollUpsert>,
    bumps: Vec<(AkId, u64)>,
    removals: Vec<AkId>,
    drop_sub_prints: Vec<u64>,
    structure: bool,
    moved: bool,
}

/// A turn that only scrolled or filled waiting paragraphs: updates scroll viewports, sticky
/// subtree nodes (plus any text/link/icon sub-nodes they own), and affected long fields'
/// `lines_box_id` containers alone directly in the shared [`CanonicalTree`], without walking
/// regular scrolling rows.
#[doc(hidden)] pub fn scrolled_in_place(
    host: &mut SemanticHost<'_>,
    stamp: Stamp,
    target: &mut dyn TreeCommitTarget,
    on_revision: &mut dyn FnMut(SemanticRevision),
    mut out_delta: Option<&mut Vec<(AkId, AkNode)>>,
) -> Option<(AkId, SemanticRevision)> {
    let (scrollers, mut sticky_nodes, long_fields, scroll_rels, mut shared, tree_pass) = {
        let tree = host.a11y_mut()?;
        (
            std::mem::take(&mut tree.scrollers),
            std::mem::take(&mut tree.sticky_nodes),
            std::mem::take(&mut tree.long_fields),
            std::mem::take(&mut tree.scroll_rels),
            tree.shared.clone(),
            tree.pass,
        )
    };
    let rels = Relations::precomputed(&scroll_rels);
    let mut plan = ScrollPlan::default();
    {
        let view = host.view();
        let old_tree = shared.read();
        for &(i, w) in &scrollers {
            if i >= view.nodes().len() {
                continue;
            }
            let was_sticky = w.flags.has(WalkFlags::IN_STICKY);
            let is_own_sticky = view.has_anchor(i) || (view.has_sticky() && view.has_sticky_at(i));
            let w = if w.flags.has(WalkFlags::SCROLLED) || was_sticky || is_own_sticky || w.flags.has(WalkFlags::IN_TRANSFORM) || w.clip.is_some()
            {
                walk_at(view, i)
            } else {
                w
            };
            let Some(resolved_role) = node::role(view, i) else {
                continue;
            };
            let mut built = node::build_node(view, i, resolved_role, &w, &rels);
            let nid = view.nodes()[i].id;
            let id = element_id(nid);
            let lbox = lines_box_id(nid);
            let Some(old) = old_tree.entry(id) else {
                continue;
            };
            let has_text_kids = was_sticky
                && old
                    .node
                    .children()
                    .iter()
                    .any(|&c| split_id(c).1 != 0 && c != lbox);
            apply_scroll_extras(&old.node, &mut built);
            let next_print = old.print.wrapping_add(1);
            if old.node != built {
                plan.moved = true;
                plan.upserts.push(ScrollUpsert {
                    id,
                    node: built,
                    print: next_print,
                    pass: old.pass,
                    skip_if_equal: false,
                });
            } else {
                // Its fingerprint no longer matches what was sent: the next walk rebuilds it.
                plan.bumps.push((id, next_print));
            }
            if has_text_kids {
                sync_sticky_text(
                    view,
                    &old_tree,
                    i,
                    id,
                    resolved_role,
                    &w,
                    &rels,
                    None,
                    lbox,
                    next_print,
                    tree_pass,
                    &mut plan,
                );
            }
        }
        for &mut (i, ref mut last_origin) in &mut sticky_nodes {
            if i >= view.nodes().len() {
                continue;
            }
            let w = walk_at(view, i);
            let d = view.drawn()[i];
            let origin = [f64::from(d[0]) + w.shift[0], f64::from(d[1]) + w.shift[1]];
            let omit = view.nodes()[i]
                .a11y
                .more
                .as_deref()
                .is_some_and(|m| m.proxy.omit_bounds);
            let new_bounds = (!omit)
                .then(|| w.clip_bounds(rect(d, w.shift), w.shift))
                .flatten();
            let nid = view.nodes()[i].id;
            let id = element_id(nid);
            let lbox = lines_box_id(nid);
            let Some(old) = old_tree.entry(id) else {
                *last_origin = origin;
                continue;
            };
            let has_text = old
                .node
                .children()
                .iter()
                .any(|&c| split_id(c).1 != 0 && c != lbox);
            let bounds_same = old.node.bounds() == new_bounds;
            if !has_text {
                if !bounds_same {
                    let resolved_role = old.node.role();
                    let mut built = node::build_node(view, i, resolved_role, &w, &rels);
                    match new_bounds {
                        Some(b) => built.set_bounds(b),
                        None => built.clear_bounds(),
                    }
                    apply_scroll_extras(&old.node, &mut built);
                    plan.upserts.push(ScrollUpsert {
                        id,
                        node: built,
                        print: old.print.wrapping_add(1),
                        pass: old.pass,
                        skip_if_equal: false,
                    });
                    plan.moved = true;
                }
            } else if !bounds_same
                || origin[0].to_bits() != last_origin[0].to_bits()
                || origin[1].to_bits() != last_origin[1].to_bits()
            {
                let resolved_role = old.node.role();
                sync_sticky_text(
                    view,
                    &old_tree,
                    i,
                    id,
                    resolved_role,
                    &w,
                    &rels,
                    Some(new_bounds),
                    lbox,
                    old.print,
                    tree_pass,
                    &mut plan,
                );
            }
            *last_origin = origin;
        }
        for &i in &long_fields {
            if i >= view.nodes().len() || !text::uses_long_field(view, i) {
                continue;
            }
            let w = walk_at(view, i);
            let box_print = text::lines_box_print(view, i, &w);
            let box_id = lines_box_id(view.nodes()[i].id);
            if old_tree
                .entry(box_id)
                .is_some_and(|o| o.print == box_print)
            {
                continue;
            }
            let built = text::build_lines_box(view, i, &w);
            let new_kids: &[AkId] = built.first().map_or(&[][..], |(_, b)| b.children());
            if let Some(old_box) = old_tree.entry(box_id) {
                for &old_kid in old_box.node.children() {
                    if !new_kids.contains(&old_kid) {
                        plan.removals.push(old_kid);
                        plan.structure = true;
                    }
                }
            }
            for (id, built_node) in built {
                plan.upserts.push(ScrollUpsert {
                    id,
                    node: built_node,
                    print: box_print,
                    pass: tree_pass,
                    skip_if_equal: true,
                });
            }
        }
    }
    #[cfg(any(test, feature = "test-helpers"))]
    let built_key_index = rels.is_built();
    let revision = host.next_semantic_revision();
    on_revision(revision);
    let (focus, drawn_gen) = {
        let view = host.view();
        (focus_now(view), view.drawn_gen())
    };

    let mut plan = Some(plan);
    let mut structure = false;
    let mut moved = false;
    let mut top_delta: isize = 0;
    let mut drop_sub_prints = Vec::new();
    target.commit_delta(&mut shared, &mut |a11y_tree, handler| {
        let Some(p) = plan.take() else {
            return;
        };
        structure = p.structure;
        moved = p.moved;
        drop_sub_prints = p.drop_sub_prints;
        a11y_tree.transact(
            UpdateKind::ScrolledOnly,
            DetachMode::Explicit,
            focus,
            |tx| {
                for rem_id in p.removals {
                    if tx.remove_known(rem_id) {
                        if is_top_sent_id(rem_id.0) {
                            top_delta -= 1;
                        }
                        structure = true;
                    }
                }
                for item in p.upserts {
                    let will_emit = if item.skip_if_equal {
                        tx.entry(item.id)
                            .is_none_or(|old| old.node != item.node)
                    } else {
                        true
                    };
                    if will_emit
                        && let Some(out) = out_delta.as_deref_mut()
                    {
                        if let Some((_, existing)) = out.iter_mut().find(|(k, _)| *k == item.id) {
                            *existing = item.node.clone();
                        } else {
                            out.push((item.id, item.node.clone()));
                        }
                    }
                    let outcome = tx.upsert(
                        item.id,
                        item.node,
                        item.print,
                        item.pass,
                        item.skip_if_equal,
                    );
                    if outcome.inserted && is_top_sent_id(item.id.0) {
                        top_delta += 1;
                    }
                    structure |= outcome.structure_changed;
                    moved |= outcome.moved;
                }
                for (id, next_print) in p.bumps {
                    tx.set_print(id, next_print);
                }
            },
            handler,
        );
    });

    let tree = host.a11y_mut()?;
    tree.shared = shared;
    tree.top_count = tree.top_count.saturating_add_signed(top_delta);
    for id in drop_sub_prints {
        tree.sub_prints.remove(&id);
    }
    tree.scrollers = scrollers;
    tree.sticky_nodes = sticky_nodes;
    tree.long_fields = long_fields;
    tree.scroll_rels = scroll_rels;
    #[cfg(any(test, feature = "test-helpers"))]
    {
        tree.last_scroll_built_key_index = built_key_index;
    }
    tree.stamp = Some(stamp);
    tree.drawn_gen = drawn_gen;
    tree.changes = Changes { structure, moved };
    tree.revision = revision;
    Some((focus, revision))
}

/// Rebuilds the non-`lines_box_id` text sub-nodes (runs, heading blocks, inline links, named
/// icons, grid rows) of a sticky element `i` during [`scrolled_in_place`], recording deltas in
/// `plan` while leaving element children and any `lines_box_id` intact.
#[allow(clippy::too_many_arguments)]
fn sync_sticky_text(
    view: SemanticView<'_>,
    old_tree: &CanonicalTree,
    i: usize,
    id: AkId,
    resolved_role: Role,
    w: &Walk,
    rels: &Relations<'_>,
    new_bounds: Option<Option<AkRect>>,
    lbox: AkId,
    mut parent_print: u64,
    pass: u32,
    plan: &mut ScrollPlan,
) {
    let Some(old) = old_tree.entry(id) else {
        return;
    };
    let elem_kids: Vec<AkId> = old
        .node
        .children()
        .iter()
        .copied()
        .filter(|&c| split_id(c).1 == 0)
        .collect();
    let mut stack: Vec<AkId> = old
        .node
        .children()
        .iter()
        .copied()
        .filter(|&c| split_id(c).1 != 0 && c != lbox)
        .collect();
    let mut old_sub_ids = Vec::new();
    while let Some(k) = stack.pop() {
        old_sub_ids.push(k);
        if let Some(sub) = old_tree.entry(k) {
            stack.extend(
                sub.node
                    .children()
                    .iter()
                    .copied()
                    .filter(|&c| split_id(c).1 != 0 && c != lbox),
            );
        }
    }

    let mut built = vec![(id, AkNode::new(resolved_role))];
    text::text_nodes(view, i, w, &mut built);
    let mut built_ids: Vec<u64> = built.iter().skip(1).map(|(sid, _)| sid.0).collect();
    rune_core::sort::sort_u64(&mut built_ids);

    let first_kids = built[0].1.children();
    let mut new_kids = Vec::with_capacity(first_kids.len() + elem_kids.len());
    new_kids.extend_from_slice(first_kids);
    new_kids.extend(elem_kids);
    let new_sel = built[0].1.text_selection().copied();
    let bounds_changed = new_bounds.is_some_and(|bounds| old.node.bounds() != bounds);
    let kids_changed = old.node.children() != new_kids.as_slice();
    let sel_changed = new_sel.is_some_and(|sel| old.node.text_selection() != Some(&sel));
    let parent_changed = bounds_changed || kids_changed || sel_changed;

    if bounds_changed {
        plan.moved = true;
    }
    if kids_changed {
        plan.structure = true;
    }
    if parent_changed {
        let mut parent = node::build_node(view, i, resolved_role, w, rels);
        if let Some(bounds) = new_bounds {
            match bounds {
                Some(b) => parent.set_bounds(b),
                None => parent.clear_bounds(),
            }
        }
        apply_scroll_attrs(&old.node, &mut parent);
        parent.set_children(new_kids);
        if sel_changed && let Some(sel) = new_sel {
            parent.set_text_selection(sel);
        }
        let next_print = parent_print.wrapping_add(1);
        parent_print = next_print;
        plan.bumps.retain(|&(bid, _)| bid != id);
        if let Some(existing) = plan.upserts.iter_mut().find(|u| u.id == id) {
            existing.node = parent;
            existing.print = next_print;
            existing.pass = old.pass;
            existing.skip_if_equal = false;
        } else {
            plan.upserts.push(ScrollUpsert {
                id,
                node: parent,
                print: next_print,
                pass: old.pass,
                skip_if_equal: false,
            });
        }
    }

    let mut any_sub_changed = false;
    for old_k in old_sub_ids {
        if built_ids.binary_search(&old_k.0).is_err() {
            plan.removals.push(old_k);
            plan.structure = true;
            any_sub_changed = true;
        }
    }
    for (sub_id, sub_node) in built.into_iter().skip(1) {
        let changed = old_tree
            .entry(sub_id)
            .is_none_or(|o| o.node != sub_node);
        if changed {
            any_sub_changed = true;
        }
        plan.upserts.push(ScrollUpsert {
            id: sub_id,
            node: sub_node,
            print: parent_print,
            pass,
            skip_if_equal: true,
        });
    }
    if any_sub_changed || parent_changed {
        plan.drop_sub_prints.push(id.0);
    }
    if any_sub_changed && !parent_changed {
        plan.bumps.push((id, parent_print.wrapping_add(1)));
    }
}

/// Container roles eligible to establish a local accessibility coordinate frame via
/// `Affine::translate((origin_x, origin_y))`.
#[inline]
#[doc(hidden)] pub const fn is_transform_container_role(role: Role) -> bool {
    matches!(
        role,
        Role::Group
            | Role::GenericContainer
            | Role::ScrollView
            | Role::Main
            | Role::Region
            | Role::Navigation
            | Role::Complementary
            | Role::Article
            | Role::Section
            | Role::Dialog
            | Role::AlertDialog
            | Role::List
            | Role::ListBox
            | Role::ListItem
            | Role::Tree
            | Role::TreeItem
            | Role::Row
            | Role::RowGroup
            | Role::Cell
            | Role::GridCell
            | Role::Blockquote
            | Role::Note
            | Role::Comment
            | Role::Details
            | Role::Figure
            | Role::Paragraph
            | Role::Header
            | Role::Footer
            | Role::SectionHeader
            | Role::SectionFooter
            | Role::TabList
            | Role::TabPanel
            | Role::Menu
            | Role::MenuBar
            | Role::RadioGroup
            | Role::Table
            | Role::Grid
            | Role::TreeGrid
            | Role::Log
            | Role::Feed
            | Role::Toolbar
            | Role::Form
            | Role::Search
            | Role::Banner
            | Role::ContentInfo
    )
}

/// Whether emitted node `i` establishes a container-local coordinate origin via
/// `Affine::translate((origin_x, origin_y))`, keeping descendant `WalkCache` geometry hashes,
/// bounds, and `Role::TextRun` rects invariant across rigid translations.
#[inline]
#[doc(hidden)] pub fn is_transform_container(
    view: SemanticView<'_>,
    i: usize,
    resolved_role: Role,
    w: &Walk,
) -> bool {
    if w.flags.has(WalkFlags::GONE)
        || w.flags.has(WalkFlags::MODAL_GONE)
        || w.flags.has(WalkFlags::IN_STICKY)
        || w.flags.has(WalkFlags::IN_LEAF_CONTROL)
        || w.clip.is_some()
        || view.has_anchor(i)
        || (view.has_sticky() && view.has_sticky_at(i))
    {
        return false;
    }
    if !is_transform_container_role(resolved_role) {
        return false;
    }
    let nodes = view.nodes();
    let n = &nodes[i];
    if n.is_secure()
        || n.text_spec().is_some()
        || n.input.is_some()
        || n.vis.grid.is_some()
        || n.a11y.more.as_deref().is_some_and(|m| {
            m.proxy.clip || m.proxy.scroll_y.is_some() || m.proxy.omit_bounds
        })
    {
        return false;
    }
    nodes.get(i + 1).is_some_and(|c| c.parent() == Some(i))
}

fn walk_at(view: SemanticView<'_>, i: usize) -> Walk {
    let nodes = view.nodes();
    let mut ancs = Vec::new();
    let mut cur = nodes[i].parent();
    while let Some(p) = cur {
        ancs.push(p);
        cur = nodes[p].parent();
    }
    let has_sticky = view.has_sticky();
    let mut w = Walk {
        clip_y: [0.0, view.viewport().1],
        ..Walk::default()
    };
    for p in ancs.into_iter().rev() {
        if view.has_anchor(p) || (has_sticky && view.has_sticky_at(p)) {
            w.flags.set(WalkFlags::IN_STICKY);
        }
        let p_role = (!w.flags.has(WalkFlags::IN_LEAF_CONTROL))
            .then(|| node::role(view, p))
            .flatten();
        enter(view, p, p_role, &mut w);
        if p_role.is_some_and(super::super::roles::leaf_control) {
            w.flags.set(WalkFlags::IN_LEAF_CONTROL);
        }
    }
    if view.has_anchor(i) || (has_sticky && view.has_sticky_at(i)) {
        w.flags.set(WalkFlags::IN_STICKY);
    }
    w
}

#[doc(hidden)] pub fn scroll_shift(view: SemanticView<'_>, i: usize) -> Option<[f64; 2]> {
    let n = &view.nodes()[i];
    n.scroll.as_ref()?;
    let st = view.scroll_state(n.id)?;
    Some(view.content_to_window_f64(i, [f64::from(st.drawn_x), st.drawn.y()]))
}

/// Steps a walk from parent `p` into one of its children: delegated actions, the vertical
/// clip, an `El::a11y_clip` viewport, a transform-origin container's local frame, and a
/// scroller's shift.
#[doc(hidden)] pub fn enter(view: SemanticView<'_>, p: usize, p_role: Option<Role>, w: &mut Walk) {
    let p_subtree_exiting = view.has_exiting() && view.subtree_exiting(p);
    enter_with_exiting(view, p, p_role, p_subtree_exiting, w);
}

#[doc(hidden)] pub fn enter_with_exiting(
    view: SemanticView<'_>,
    p: usize,
    p_role: Option<Role>,
    p_subtree_exiting: bool,
    w: &mut Walk,
) {
    let pn = &view.nodes()[p];
    let is_tf = p_role.is_some_and(|r| is_transform_container(view, p, r, w));
    if p_role.is_some() {
        w.flags.set_to(
            WalkFlags::IN_LANG,
            !pn.is_secure() && !view.node_is_secure(p) && view.node_lang(pn).is_some(),
        );
    }
    if !view.allowed(p) || p_subtree_exiting {
        w.flags.set_to(WalkFlags::DELEGATED_A11Y, false);
    } else if !pn.a11y.disabled && pn.handlers.get().is_some_and(|h| h.on_a11y_action.is_some()) {
        w.flags.set(WalkFlags::DELEGATED_A11Y);
    }
    let pr = view.drawn()[p];
    if pn.clips_y() {
        w.clip_y = [w.clip_y[0].max(pr[1]), w.clip_y[1].min(pr[1] + pr[3].max(0.0))];
    }
    if pn.a11y.more.as_deref().is_some_and(|m| m.proxy.clip) {
        let [x, y, width, height] = pr.map(f64::from);
        let vp = AkRect::from_origin_size((x, y), (width.max(0.0), height.max(0.0)));
        w.clip = Some(w.clip.map_or(vp, |r| AkRect {
            x0: r.x0.max(vp.x0),
            y0: r.y0.max(vp.y0),
            x1: r.x1.min(vp.x1),
            y1: r.y1.min(vp.y1),
        }));
    }
    if is_tf {
        w.shift = [-f64::from(pr[0]), -f64::from(pr[1])];
        w.flags.set(WalkFlags::IN_TRANSFORM);
    }
    if let Some([x, y]) = scroll_shift(view, p) {
        w.shift = [w.shift[0] + x, w.shift[1] + y];
        w.flags.set(WalkFlags::SCROLLED);
    }
}