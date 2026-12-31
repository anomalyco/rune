//! Focus reconciliation across commits: the modal scope, requested focus and follows.

use std::ops::ControlFlow;

use super::*;

/// Returns whether any live, present node in `tree` has `n.path == path` and satisfies `pred(j, n)`.
#[inline(always)]
fn any_present_node_at_path(tree: &types::TreeState, path: &str, mut pred: impl FnMut(usize, &Node) -> bool) -> bool {
    any_present_node_at_path_dyn(tree, path, &mut pred)
}

#[cold] #[inline(never)]
fn scan_present_nodes_at_path<'p>(tree: &types::TreeState, path: &str, pred: &mut (dyn FnMut(usize, &Node) -> bool + 'p)) -> bool {
    tree.walk_present_nodes().any(|(k, n)| n.path == path && pred(k, n))
}

#[inline(never)]
fn any_present_node_at_path_dyn(tree: &types::TreeState, path: &str, pred: &mut dyn FnMut(usize, &Node) -> bool) -> bool {
    let unique_index = tree.node_index.len() == tree.live_len();
    let index_matches = tree.root_slot().is_none_or(|r| tree.get_node(r).is_some_and(|n0| tree.node_index.get(&n0.id) == Some(r)));
    let found = if let Some(id) = tree.path_ids.get(path)
        && let Some(j) = tree.node_index.get(id)
        && tree.is_present(j)
        && tree.node(j).path == path
    {
        if pred(j, tree.node(j)) { true } else if unique_index && index_matches { false } else { scan_present_nodes_at_path(tree, path, pred) }
    } else {
        scan_present_nodes_at_path(tree, path, pred)
    };
    #[cfg(any(test, feature = "test-helpers"))]
    debug_assert_eq!(found, scan_present_nodes_at_path(tree, path, pred), "any_present_node_at_path({path:?}) differed from a linear scan");
    found
}

#[inline]
fn node_shown_tree(tree: &types::TreeState, geom: types::NodeGeom<'_>, i: usize) -> bool {
    node_sized_tree(tree, geom, i) && node_visible_tree(tree, i)
}

#[inline]
fn has_input(n: &Node) -> bool {
    n.cold.get().and_then(|c| c.rare.get()).is_some_and(|r| r.input.is_some())
}

#[inline]
fn visit_present_subtree(tree: &types::TreeState, root: usize, mut f: impl FnMut(usize) -> ControlFlow<()>) {
    if tree.topo_is_synced() {
        for j in tree.walk_present_from(root) {
            if f(j).is_break() { break; }
        }
    } else {
        for (j, _) in tree.walk_present_nodes() {
            if node_in_subtree_tree(tree, j, root) && f(j).is_break() { break; }
        }
    }
}

#[inline]
fn path_within(path: &str, root: &str) -> bool {
    path == root || (path.len() > root.len() && path.starts_with(root) && path.as_bytes()[root.len()] == b'/')
}

#[inline]
fn first_link_in(node: &Node) -> Option<usize> {
    (node.input.is_none() && links::link_count(node) > 0).then_some(0)
}

/// Collects ascending present slot indices of `r.input.is_some()` nodes in `tree`, updating
/// incrementally from `prev_inputs` and `delta` when the previous summary is valid, or scanning
/// `tree.walk_present_nodes()` otherwise.
#[inline(never)]
fn collect_new_inputs(
    tree: &types::TreeState, delta: &types::CommitDelta, undo: &types::CommitUndo, prev_inputs: Option<&[usize]>,
) -> Vec<usize> {
    let mut out = Vec::new();
    let push_if_input = |i: usize, out: &mut Vec<usize>| -> bool {
        #[cfg(any(test, feature = "test-helpers"))]
        note_focus_input_visit();
        if has_input(tree.node(i)) { out.push(i); true } else { false }
    };
    let Some(prev) = prev_inputs else {
        for (i, n) in tree.walk_present_nodes() {
            #[cfg(any(test, feature = "test-helpers"))]
            note_focus_input_visit();
            if has_input(n) { out.push(i); }
        }
        if out.len() > 1 { out.sort_unstable(); }
        return out;
    };
    for &s in prev {
        if tree.is_present(s) { push_if_input(s, &mut out); }
    }
    let mut added = false;
    let revived = undo.exiting_changed.iter().filter(|&&(_, was)| was).map(|&(s, _)| s);
    for s in delta.inserted.iter().chain(&delta.updated).chain(&delta.unparked).copied().chain(revived) {
        if prev.binary_search(&s).is_err() && tree.is_present(s) {
            added |= push_if_input(s, &mut out);
        }
    }
    if added && out.len() > 1 {
        out.sort_unstable();
        out.dedup();
    }
    out
}

/// Compares two pre-commit slots in `OldTreeView` DFS pre-order, falling back to `a.cmp(&b)` when
/// either slot does not reach `old_view.old_root_slot()`.
fn cmp_old_preorder(old_view: &types::OldTreeView<'_>, a: usize, b: usize) -> std::cmp::Ordering {
    if a == b {
        return std::cmp::Ordering::Equal;
    }
    let Some(root) = old_view.old_root_slot() else {
        return a.cmp(&b);
    };
    let limit = old_view.saved_slot_len().saturating_add(1);
    let path_of = |mut cur: usize| -> Option<Vec<usize>> {
        let mut rev = Vec::new();
        for _ in 0..limit {
            rev.push(cur);
            if cur == root {
                rev.reverse();
                return Some(rev);
            }
            cur = old_view.old_parent_of(cur)?;
        }
        None
    };
    let (Some(pa), Some(pb)) = (path_of(a), path_of(b)) else {
        return a.cmp(&b);
    };
    for (idx, (&ca, &cb)) in pa.iter().zip(pb.iter()).enumerate() {
        if ca != cb {
            if idx > 0 {
                for c in old_view.old_children(pa[idx - 1]) {
                    if c == ca { return std::cmp::Ordering::Less; }
                    if c == cb { return std::cmp::Ordering::Greater; }
                }
            }
            return a.cmp(&b);
        }
    }
    pa.len().cmp(&pb.len()).then_with(|| a.cmp(&b))
}

impl RuntimeCore {
    #[doc(hidden)] pub fn refresh_modal_index(&mut self) {
        self.refresh_modal_index_inner();
    }

    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn sync_requested_focus(
        &mut self,
        app: &mut dyn AppDriver,
        undo: &types::CommitUndo,
        delta: &types::CommitDelta,
        no_focus_rescue: bool,
        revalidating: bool,
    ) -> bool {
        let mut old_scratch = std::mem::take(&mut self.commit.apply_scratch.old_tree);
        old_scratch.populate(self.tree.slot_cap(), undo, &delta.inserted);
        let (old_present_count, old_live_count, old_slot_cap, has_old_exiting) = {
            let old_view = self.tree.old_tree_view(&old_scratch, undo);
            (
                old_view.old_present_count(),
                old_view.old_live_count(),
                old_view.saved_slot_len(),
                !old_view.old_exiting_slots(self.tree.exiting_slots_slice()).is_empty(),
            )
        };
        let summary_ready = undo.saved_valid
            && self.commit.summary_ready_for_apply(self.tree.nodes_gen(), old_present_count, old_live_count, old_slot_cap);
        #[cfg(any(test, feature = "test-helpers"))]
        if summary_ready {
            let old_view = self.tree.old_tree_view(&old_scratch, undo);
            let sum_inputs = self.commit.prev_summary_inputs();
            let sum_return_to = self.commit.prev_summary_return_to();
            for i in 0..old_slot_cap {
                if !old_view.old_is_present(i) { continue; }
                let Some(old) = old_view.old_node(i) else { continue };
                if has_input(old) {
                    assert!(sum_inputs.binary_search(&i).is_ok(), "prev_summary.flags.inputs missed old present node {i}");
                }
                if old.cold.get().and_then(|c| c.focus.get()).is_some_and(|f| f.return_to.is_some()) {
                    assert!(sum_return_to.binary_search(&i).is_ok(), "prev_summary.flags.return_to missed old present node {i}");
                }
            }
        }
        let new_inputs = collect_new_inputs(&self.tree, delta, undo, summary_ready.then(|| self.commit.prev_summary_inputs()));
        #[cfg(any(test, feature = "test-helpers"))]
        if summary_ready {
            let expected: Vec<usize> = self.tree.iter_present_slot_nodes().filter_map(|(i, n)| has_input(n).then_some(i)).collect();
            assert_eq!(new_inputs, expected, "collect_new_inputs diverged from full scan");
        }
        // A `Tx::focus_when_shown` still owed stands until the user's own input or another ask,
        // whatever focus did meanwhile (a closing palette leaves it nowhere, then on the prompt).
        let owed = self.kbd.focus_owed.take().map(|(scope, key, ring, reveal)| (scope, key, ring, if reveal { crate::el::FocusAsk::WhenShownReveal } else { crate::el::FocusAsk::WhenShown }));
        let request = self.kbd.focus_request.take();
        let had_explicit_request = request.is_some();
        if had_explicit_request { self.kbd.pending_virtual_focus = None; }
        let blurred = matches!(request, Some(focus_machine::FocusRequest::Blur));
        let mut step_in = None;
        let asked = match request {
            Some(focus_machine::FocusRequest::Focus(scope, key, ring, ask)) => Some((scope, key, ring, ask)),
            Some(focus_machine::FocusRequest::StepIn { scope, backward, ring }) => { step_in = Some((scope, backward, ring)); None }
            Some(focus_machine::FocusRequest::Blur) | None => owed,
        };
        if blurred { self.kbd.focus_before_commit = None; }
        let waits = asked
            .as_ref()
            .filter(|(.., ask)| matches!(ask, crate::el::FocusAsk::WhenShown | crate::el::FocusAsk::WhenShownReveal))
            .map(|(scope, key, ring, ask)| (scope.clone(), key.clone(), *ring, *ask == crate::el::FocusAsk::WhenShownReveal));
        let has_old_inputs = !summary_ready || has_old_exiting || !self.commit.prev_summary_inputs().is_empty();
        if has_old_inputs {
            let old_view = self.tree.old_tree_view(&old_scratch, undo);
            let old_exiting = old_view.old_exiting_slots(self.tree.exiting_slots_slice());
            self.kbd.record_unmounted_focused(
                &old_view, old_exiting, summary_ready.then(|| self.commit.prev_summary_inputs()),
                &self.tree, &new_inputs, &self.commit.virtual_inputs,
            );
        }
        let asked_for_shared = self.capture_shared_focus_ask(asked.as_ref());
        let (restore, restore_suppressed, entered, asked, return_suppressed, virtual_picked) = {
            let old_view = self.tree.old_tree_view(&old_scratch, undo);
            let old_geom = self.tree.prev_geom(&self.commit.layout);
            let new_geom = self.tree.geom(&self.commit.layout);
            let mut restore_suppressed = false;
            let has_return_to = !summary_ready || has_old_exiting || !self.commit.prev_summary_return_to().is_empty();
            let restore = if !blurred && has_return_to {
                self.resolve_focus_restore(&old_view, old_geom, new_geom, summary_ready, &mut restore_suppressed)
            } else { None };
            let entered = if self.commit.defaults.focus_into_popovers && !blurred && (self.kbd.focus.keyboard() || self.kbd.pending_nav_key) {
                self.resolve_popover_entry(&old_view)
            } else { None };
            let mut return_suppressed = false;
            let asked = if let Some(req) = asked { self.resolve_asked_focus(new_geom, req, &mut return_suppressed) } else { None };
            let virtual_picked = self.kbd.pending_virtual_focus.as_ref()
                .and_then(|pending| self.resolve_pending_virtual_focus(new_geom, pending));
            (restore, restore_suppressed, entered, asked, return_suppressed, virtual_picked)
        };
        self.finish_shared_focus_ask(asked_for_shared, asked.is_some() || return_suppressed);
        if virtual_picked.is_some() { self.kbd.pending_virtual_focus = None; }
        let drop_return = (restore.is_none() && restore_suppressed) || (asked.is_none() && return_suppressed);
        let keep_focus = !blurred && !drop_return;
        let (has_newly_requested, keep_pending_step, next_with_select) = {
            let old_view = self.tree.old_tree_view(&old_scratch, undo);
            let old_geom = self.tree.prev_geom(&self.commit.layout);
            let new_geom = self.tree.geom(&self.commit.layout);
            let input_focused = self.kbd.focus.path().is_some_and(|p| self.is_input_focused(p));
            // A newly requested text field wins; a focused control otherwise retains focus. Nothing
            // inside an `El::inert` subtree or disabled by `El::disabled` takes or keeps it.
            let mut first_newly_requested: Option<&str> = None;
            let mut first_requested: Option<&str> = None;
            for &j in &new_inputs {
                #[cfg(any(test, feature = "test-helpers"))]
                note_focus_input_visit();
                let n = self.tree.node(j);
                let Some(input) = n.cold.get().and_then(|c| c.rare.get()).and_then(|r| r.input.as_deref()) else { continue };
                if !input.edit.focused || !self.locally_focusable(n) || !node_shown_tree(&self.tree, new_geom, j) || ancestor_disabled_tree(&self.tree, j) {
                    continue;
                }
                let p = n.path.as_str();
                if first_requested.is_none() { first_requested = Some(p); }
                if !self.kbd.focus.is(p) && !self.was_input_focused(&old_view, &input.edit, p, summary_ready, input_focused) {
                    first_newly_requested = Some(p);
                    break;
                }
            }
            let kbd_active = self.kbd.focus.keyboard();
            let has_virtual_inputs = !self.commit.virtual_inputs.is_empty();
            let newly_requested_win = first_newly_requested.or_else(|| {
                has_virtual_inputs.then(|| self.min_virtual_focus_request(Some((&old_view, summary_ready, input_focused)))).flatten()
            }).filter(|&nr| {
                let input_of = |p: &str| {
                    new_inputs.iter().find_map(|&j| {
                        let n = self.tree.node(j);
                        (n.path.as_str() == p).then(|| n.input.as_deref()).flatten()
                    }).or_else(|| self.commit.virtual_inputs.get(p).map(Box::as_ref))
                };
                let Some(nr_inp) = input_of(nr) else { return true };
                let same_as = |p: &str| input_of(p).is_some_and(|b| nr_inp.edit.same_model(&b.edit));
                let kept = self.kbd.focus.path().filter(|&p| keep_focus && input_focused && self.can_keep_focus_path(new_geom, p));
                !asked.as_ref().is_some_and(|(ap, ..)| same_as(ap.as_str())) && !kept.is_some_and(same_as)
            });
            let has_newly_requested = newly_requested_win.is_some();
            let keep_pending_step = revalidating && !had_explicit_request && !has_newly_requested && asked.is_none() && self.kbd.pending_focus_step.is_some();
            let next_with_select = newly_requested_win
                .map(|p| (p.to_owned(), true))
                .or_else(|| asked.as_ref().map(|(p, _, ring, ask)| {
                    let sel = match ask {
                        crate::el::FocusAsk::Focus | crate::el::FocusAsk::FocusReveal | crate::el::FocusAsk::FocusPath
                        | crate::el::FocusAsk::WhenShown | crate::el::FocusAsk::WhenShownReveal | crate::el::FocusAsk::NextIn | crate::el::FocusAsk::PreviousIn => true,
                        crate::el::FocusAsk::Return => *ring || kbd_active,
                    };
                    (p.clone(), sel)
                }))
                .or_else(|| virtual_picked.as_ref().map(|(p, _, _)| (p.clone(), true)))
                .or_else(|| restore.as_ref().map(|(p, _, ring)| (p.clone(), kbd_active && *ring)))
                .or_else(|| entered.clone().map(|p| (p, true)))
                .or_else(|| keep_focus.then(|| self.kbd.focus.owned().filter(|p| self.can_keep_focus_path(new_geom, p))).flatten().map(|p| (p, false)))
                .or_else(|| keep_focus.then(|| first_requested.or_else(|| has_virtual_inputs.then(|| self.min_virtual_focus_request(None)).flatten()).map(|p| (p.to_owned(), false))).flatten())
                .or_else(|| (keep_focus && !no_focus_rescue && step_in.is_none() && !keep_pending_step && self.kbd.pending_virtual_focus.is_none()).then(|| self.resolve_focus_rescue(&old_view, new_geom, old_geom, kbd_active)).flatten());
            (has_newly_requested, keep_pending_step, next_with_select)
        };
        let (next, select_all) = match next_with_select { Some((p, sel)) => (Some(p), sel), None => (None, false) };
        let explicit = asked.as_ref().filter(|(p, ..)| next.as_deref() == Some(p.as_str()));
        let virtual_hit = explicit.is_none().then(|| virtual_picked.as_ref().filter(|(p, ..)| next.as_deref() == Some(p.as_str()))).flatten();
        let restored = (explicit.is_none() && virtual_hit.is_none()).then(|| restore.as_ref().filter(|(p, ..)| next.as_deref() == Some(p.as_str()))).flatten();
        let target_link = explicit.map(|(_, link, ..)| *link).or_else(|| virtual_hit.map(|(_, link, _)| *link)).or_else(|| restored.map(|(_, link, _)| *link));
        let keep_entry = explicit.is_none() && virtual_hit.is_none() && next.as_deref() == self.kbd.focus.path();
        if explicit.is_some() || blurred { self.kbd.pending_nav_key = false; }
        let nav_entered = self.kbd.pending_nav_key && entered.is_some() && next.as_deref() == entered.as_deref();
        let keyboard = explicit.map_or_else(
            || virtual_hit.map_or_else(|| restored.is_none_or(|(_, _, ring)| *ring) && (self.kbd.focus.keyboard() || nav_entered), |(_, _, ring)| *ring),
            |(_, _, ring, _)| *ring,
        );
        let preserve_returned = revalidating && !had_explicit_request && asked.is_none() && self.kbd.focus.path() == next.as_deref();
        self.kbd.set_focus_returned(matches!(explicit, Some((_, _, _, crate::el::FocusAsk::Return))) || (preserve_returned && self.kbd.focus_returned()));
        self.kbd.focus_blurred = (blurred && next.is_none()) || (preserve_returned && next.is_none() && self.kbd.focus_blurred);
        if drop_return && next.is_none() { self.kbd.focus_before_commit = None; }
        if asked.is_none() && let Some(owed) = waits { self.kbd.focus_owed = Some(owed); }
        let old_path = self.kbd.focus.owned();
        if !keep_pending_step {
            self.kbd.pending_focus_step = if !has_newly_requested && let Some(step) = step_in {
                Some(self.build_pending_focus_step(step, next.is_none().then(|| old_path.clone()).flatten()))
            } else { if step_in.is_some() { self.finish_shared_focus_step("", false, false, true); } None };
        }
        let old_link = self.edit.link_focus();
        let moved = old_path.as_deref() != next.as_deref();
        let mut changed = false;
        if old_path.is_none() && next.is_none() && target_link.is_none() && keep_entry
            && new_inputs.is_empty() && self.kbd.synced_inputs.is_empty() && self.commit.virtual_inputs.is_empty()
            && !self.edit.text_drag.is_engaged() && self.edit.link_focus().is_none() && self.edit.link_focus_reported().is_none()
            && !self.kbd.armed_space.is_held() && self.kbd.focus.path().is_none()
            && self.kbd.focus.keyboard() == keyboard && !self.kbd.focus.shown()
            && self.kbd.native_view_focus.owner() == crate::native_view::focus::KeyboardOwner::Rune
        {
            self.edit.on_input_focus_change(None); self.edit.pending_period_space = None;
            self.kbd.synced_inputs_gen = self.kbd.synced_inputs_gen.wrapping_add(1);
            self.kbd.native_view_focus.reconcile(None, false, true); self.sync_side_focus(app);
        } else {
            let was_built = std::mem::replace(&mut self.tree.built, false);
            let saved_modal_scope = self.kbd.modal_scope.take();
            let unmounted_composing = moved
                && self.focused_input().is_none()
                && old_path.as_deref().is_some_and(|old| {
                    let old_view = self.tree.old_tree_view(&old_scratch, undo);
                    old_view
                        .old_slot_in_undo_by_path(old)
                        .and_then(|i| old_view.old_node(i))
                        .and_then(|n| n.input.as_deref())
                        .is_some_and(|inp| inp.edit.is_composing())
                });
            changed = self.set_focus_entry_with_inputs(app, next, keyboard, focus_machine::FocusPass::SyncAll { keep_entry }, select_all, Some(&new_inputs));
            if unmounted_composing {
                self.edit.ime_empty_preedit = false;
                self.kbd.clear_ime_key_up();
                self.edit.ime_reset = true;
                self.edit.composition_gen = self.edit.composition_gen.wrapping_add(1);
            }
            if let Some(link) = target_link {
                match link { Some(k) => self.edit.set_link_focus(k), None => self.edit.blur_links() }
            } else if let Some(i) = self.focused_index() && self.tree.node(i).input.is_none() && !self.edit.link_focused(self.tree.node(i)) {
                self.edit.enter_links(self.tree.node(i), false);
            }
            let cb = if moved { self.notify_focus_change(app, old_path.as_deref(), Some((&old_scratch, undo))) } else { None };
            let space_cb = if (moved || self.edit.link_focus() != old_link) && self.kbd.armed_space.is_held() { self.disarm_space_collecting(app) } else { None };
            let link_cb = self.notify_link_focus_change(app, Some((&old_scratch, undo)));
            self.kbd.modal_scope = saved_modal_scope;
            self.tree.built = was_built;
            if cb.is_some() || space_cb.is_some() || link_cb.is_some() {
                changed |= self.finish_focus_callbacks(app, [cb, space_cb, link_cb]);
            }
            if moved && let Some((path, _, _, crate::el::FocusAsk::FocusReveal | crate::el::FocusAsk::WhenShownReveal)) = explicit {
                self.frame.pending.cold_mut().scroll_to.push(crate::runtime::ScrollReveal::for_focus(None, path.clone()));
            }
        }
        if changed { self.kbd.focus_cb_dirty = true; }
        if (blurred || drop_return || no_focus_rescue) && self.kbd.focus.path().is_none() {
            // An explicit blur, suppressed pointer focus-return, or `Cx::no_focus_rescue` hands
            // nothing on from a gone control. Keep `blurred` intact while a pointer press is held
            // unless this was an explicit `Tx::blur` or suppressed focus-return, so a scrim press
            // that closes an `El::focus_return` popover still sees what was blurred on pointer-up.
            self.kbd.focus.step(focus_machine::FocusEvent::Dropped);
            if blurred || drop_return { self.kbd.focus.step(focus_machine::FocusEvent::Settled); }
        }
        if !self.pointer.press.is_held() { self.kbd.focus.step(focus_machine::FocusEvent::Settled); }
        if !self.kbd.unmounted_focused.is_empty() {
            self.kbd.prune_unmounted_focused(self.tree.slots_slice(), &new_inputs, &self.commit.virtual_inputs);
        }
        if self.edit.input_click.dragging_path().is_some() || self.commit.virtual_focus.is_some() {
            self.prune_drag_and_virtual_focus();
        }
        old_scratch.reset(undo);
        self.commit.apply_scratch.old_tree = old_scratch;
        changed
    }

    #[inline]
    fn pointer_return_blocked(&self, node: &Node) -> bool {
        !self.kbd.focus.keyboard() && !self.allows_press_focus(node) && node.input.is_none()
    }

    #[cold] #[inline(never)]
    fn find_link_focus_target(&self, new_geom: types::NodeGeom<'_>, scope: Option<&str>, key: &str, ask: crate::el::FocusAsk) -> Option<(usize, usize)> {
        self.tree.walk_present_nodes().find_map(|(j, n)| {
            if n.input.is_some() || !scope.is_none_or(|s| !s.is_empty() && super::focus_scope_matches(&n.path, s, ask)) { return None; }
            let k = n.text()?.cold.links.iter().position(|l| l.id == key)?;
            (self.locally_focusable(n) && node_shown_tree(&self.tree, new_geom, j) && !ancestor_disabled_tree(&self.tree, j)).then_some((j, k))
        })
    }

    #[cold] #[inline(never)]
    fn resolve_focus_restore(
        &self, old_view: &types::OldTreeView<'_>, old_geom: types::NodeGeom<'_>, new_geom: types::NodeGeom<'_>,
        summary_ready: bool, restore_suppressed: &mut bool,
    ) -> Option<(String, Option<usize>, bool)> {
        let old_exiting = old_view.old_exiting_slots(self.tree.exiting_slots_slice());
        let old_subtree_exiting = |mut s: usize| -> bool {
            if self.scene.exiting().is_empty() && old_exiting.is_empty() { return false; }
            for _ in 0..old_view.saved_slot_len().saturating_add(1) {
                let Some(on) = old_view.old_node(s) else { return false };
                if old_view.was_exiting(s) || self.is_exiting(on.id) { return true; }
                let Some(p) = on.parent().filter(|&p| p != s) else { return false };
                s = p;
            }
            false
        };
        let mut check_restore = |i: usize| {
            let old = old_view.old_node(i)?;
            let key = old.cold.get().and_then(|c| c.focus.get()).and_then(|f| f.return_to.as_deref())?;
            if old_subtree_exiting(i) || any_present_node_at_path(&self.tree, old.path.as_str(), |_, _| true) { return None; }
            let focused = self.kbd.focus.now_or_blurred()?;
            let has_children = old_view.old_children(i).next().is_some();
            let is_sentinel = !has_children && !self.takes_focus(old) && old.input.is_none()
                && { let (ow, oh) = old_geom.size_old(old_view, old); ow == 0.0 && oh == 0.0 };
            let scope = if is_sentinel {
                let p = old_view.old_node(old.parent()?)?;
                if p.path.is_empty() { self.tree.get_node(self.tree.slot_of_id(p.id)?)?.path.as_str() } else { p.path.as_str() }
            } else { old.path.as_str() };
            if !path_within(focused, scope) { return None; }
            // A culled virtual row keeps its focused control alive offscreen; do not return focus yet.
            let kept_offscreen = self.kbd.focus.is(focused)
                && (self.commit.virtual_inputs.get(focused).is_some_and(|inp| inp.edit.focused)
                    || self.virtual_focus_can_keep_in(new_geom, focused));
            if kept_offscreen && !(is_sentinel && any_present_node_at_path(&self.tree, scope, |_, _| true)) { return None; }
            let by_key = self.tree.walk_present_nodes().find(|(_, n)| n.key.as_deref() == Some(key)).and_then(|(anchor_idx, anchor)| {
                let (mut first, mut picked) = (None, None);
                visit_present_subtree(&self.tree, anchor_idx, |j| {
                    let n = self.tree.node(j);
                    if self.locally_focusable(n) && path_within(&n.path, &anchor.path) && node_shown_tree(&self.tree, new_geom, j) && !ancestor_disabled_tree(&self.tree, j) {
                        if n.focus.selected { picked = Some(j); return ControlFlow::Break(()); }
                        if first.is_none() { first = Some(j); }
                    }
                    ControlFlow::Continue(())
                });
                picked.or(first).map(|j| (j, first_link_in(self.tree.node(j))))
            });
            let (j, link) = by_key.or_else(|| self.find_link_focus_target(new_geom, None, key, crate::el::FocusAsk::Return).map(|(j, k)| (j, Some(k))))?;
            let jn = self.tree.node(j);
            if self.pointer_return_blocked(jn) { *restore_suppressed = true; return None; }
            let ring = !self.kbd.modal_closing_pointer_menu(scope, |p| !any_present_node_at_path(&self.tree, p, |_, _| true));
            Some((jn.path.to_string(), link, ring))
        };
        if let Some(hit) = old_exiting.iter().copied().rev().find_map(&mut check_restore) {
            return Some(hit);
        }
        let mut present: Vec<usize> = if summary_ready {
            let list = self.commit.prev_summary_return_to();
            if list.len() <= 1 {
                return list.first().copied().and_then(check_restore);
            }
            list.to_vec()
        } else {
            (0..old_view.saved_slot_len())
                .filter(|&i| {
                    old_view.old_is_present(i)
                        && old_view.old_node(i).is_some_and(|n| {
                            n.cold.get().and_then(|c| c.focus.get()).is_some_and(|f| f.return_to.is_some())
                        })
                })
                .collect()
        };
        if present.len() > 1 {
            rune_core::sort::small_sort_unstable_by(&mut present, |&a, &b| {
                cmp_old_preorder(old_view, a, b).is_lt()
            });
        }
        present.into_iter().rev().find_map(check_restore)
    }

    /// With `Cx::focus_into_popovers`, a non-modal dialog (a popover) mounting while the keyboard
    /// has focus on the trigger it returns focus to takes focus (`El::autofocus`, else first
    /// focusable descendant).
    #[cold] #[inline(never)]
    fn resolve_popover_entry(&self, old_view: &types::OldTreeView<'_>) -> Option<String> {
        let focused = self.kbd.focus.path()?;
        let (mut old_paths, mut old_path_scanned): (Option<std::collections::HashSet<&str>>, bool) = (None, false);
        let (mut anchor_keys, mut anchor_key_scanned): (Option<std::collections::HashMap<&str, usize>>, bool) = (None, false);
        self.tree.walk_present_nodes().find_map(|(i, n)| {
            let key = n.cold.get().and_then(|c| c.focus.get()).and_then(|f| f.return_to.as_deref())?;
            if n.role() != "dialog" || n.handlers.get().is_some_and(|h| h.modal.is_some()) || !node_visible_tree(&self.tree, i) { return None; }
            let path = n.path.as_str();
            let existed = if let Some(seen) = old_paths.as_ref() {
                seen.contains(path)
            } else if old_view.old_node(i).is_some_and(|old| old.path == path)
                || self.tree.path_ids.get(path)
                    .and_then(|&id| old_view.old_slot_by_id(id, self.tree.slot_of_id(id)))
                    .and_then(|j| old_view.old_node(j))
                    .is_some_and(|old| old.path == path)
            {
                true
            } else if old_path_scanned {
                let seen: std::collections::HashSet<&str> = (0..old_view.saved_slot_len()).filter_map(|k| old_view.old_node(k).map(|old| old.path.as_str())).collect();
                let hit = seen.contains(path);
                old_paths = Some(seen);
                hit
            } else {
                old_path_scanned = true;
                old_view.old_slot_in_undo_by_path(path).is_some()
                    || (0..old_view.saved_slot_len()).any(|k| old_view.old_node(k).is_some_and(|old| old.path == path))
            };
            if existed { return None; }
            let anchor_idx = if let Some(keys) = anchor_keys.as_ref() {
                keys.get(key).copied()?
            } else if anchor_key_scanned {
                let mut keys = std::collections::HashMap::new();
                for (idx, a) in self.tree.walk_present_nodes() {
                    if let Some(k) = a.key.as_deref() { keys.entry(k).or_insert(idx); }
                }
                let hit = keys.get(key).copied();
                anchor_keys = Some(keys);
                hit?
            } else {
                anchor_key_scanned = true;
                self.tree.walk_present_nodes().find_map(|(idx, a)| (a.key.as_deref() == Some(key)).then_some(idx))?
            };
            if !path_within(focused, &self.tree.node(anchor_idx).path) { return None; }
            let (mut first, mut picked) = (None, None);
            visit_present_subtree(&self.tree, i, |j| {
                if j == i { return ControlFlow::Continue(()); }
                let jn = self.tree.node(j);
                if path_within(&jn.path, &n.path) && node_visible_tree(&self.tree, j) && self.locally_focusable(jn) && !ancestor_disabled_tree(&self.tree, j) {
                    if jn.focus.autofocus { picked = Some(j); return ControlFlow::Break(()); }
                    if first.is_none() { first = Some(j); }
                }
                ControlFlow::Continue(())
            });
            picked.or(first).map(|j| self.tree.node(j).path.to_string())
        })
    }

    /// Resolves programmatic `Tx::focus`: first shown element with `key`, or its first focusable
    /// child, else a shown text's `Link` with that id.
    #[cold] #[inline(never)]
    pub(crate) fn resolve_asked_focus(
        &self, new_geom: types::NodeGeom<'_>,
        req: (Option<String>, String, bool, crate::el::FocusAsk), return_suppressed: &mut bool,
    ) -> Option<(String, Option<usize>, bool, crate::el::FocusAsk)> {
        let (scope, key, ring, ask) = req;
        let scope_ref = scope.as_deref();
        let in_scope = |n: &Node| match scope_ref {
            None => true,
            Some("") => false,
            Some(s) => n.parent().is_some_and(|p| super::focus_scope_matches(&self.tree.node(p).path, s, ask)),
        };
        let by_key = self.tree.walk_present_nodes()
            .find(|&(j, n)| n.key.as_deref() == Some(key.as_str()) && node_shown_tree(&self.tree, new_geom, j) && in_scope(n))
            .and_then(|(anchor, anchor_node)| {
                let mut picked = None;
                visit_present_subtree(&self.tree, anchor, |j| {
                    let jn = self.tree.node(j);
                    if path_within(&jn.path, &anchor_node.path) && self.locally_focusable(jn) && node_shown_tree(&self.tree, new_geom, j) && !ancestor_disabled_tree(&self.tree, j) {
                        picked = Some(j);
                        return ControlFlow::Break(());
                    }
                    ControlFlow::Continue(())
                });
                picked.map(|j| (j, first_link_in(self.tree.node(j))))
            });
        let (j, link) = by_key.or_else(|| self.find_link_focus_target(new_geom, scope_ref, key.as_str(), ask).map(|(j, k)| (j, Some(k))))?;
        let jn = self.tree.node(j);
        if ask == crate::el::FocusAsk::Return && !ring && self.pointer_return_blocked(jn) {
            *return_suppressed = true;
            return None;
        }
        Some((jn.path.to_string(), link, ring, ask))
    }

    #[cold] #[inline(never)]
    fn resolve_pending_virtual_focus(&self, new_geom: types::NodeGeom<'_>, pending: &focus_machine::PendingVirtualFocus) -> Option<(String, Option<usize>, bool)> {
        let row_path = crate::runtime::commit::path::node_path(&pending.list_path, Some(&pending.row_key), 0);
        let group_idx = self.tree.walk_present_nodes().find_map(|(i, n)| (n.path == pending.group_path && n.focus.group).then_some(i))?;
        let anchor = self.tree.walk_present_nodes().find_map(|(i, n)| (n.path == row_path).then_some(i))?;
        let mut picked = None;
        visit_present_subtree(&self.tree, anchor, |j| {
            let jn = self.tree.node(j);
            if self.locally_focusable(jn) && node_shown_tree(&self.tree, new_geom, j) && !ancestor_disabled_tree(&self.tree, j) && self.focus_group(j) == Some(group_idx) {
                if pending.target_path.as_deref() == Some(jn.path.as_str()) { picked = Some(j); return ControlFlow::Break(()); }
                if pending.target_path.is_none() || picked.is_none() || pending.prefer_last {
                    picked = Some(j);
                    if pending.target_path.is_none() && !pending.prefer_last { return ControlFlow::Break(()); }
                }
            }
            ControlFlow::Continue(())
        });
        picked.map(|j| { let jn = self.tree.node(j); (jn.path.to_string(), first_link_in(jn), pending.ring) })
    }

    #[inline(never)]
    fn is_input_focused(&self, p: &str) -> bool {
        any_present_node_at_path(&self.tree, p, |j, n| {
            self.locally_focusable(n)
                && n.cold.get().and_then(|c| c.rare.get()).and_then(|r| r.input.as_deref()).is_some_and(|i| i.access.is_none() || i.edit.focused)
                && !n.inert() && !ancestor_disabled_tree(&self.tree, j)
        }) || self.commit.virtual_inputs.get(p).is_some_and(|i| i.edit.focused)
    }

    #[cold] #[inline(never)]
    fn was_input_focused(&self, old_view: &types::OldTreeView<'_>, edit: &crate::edit::TextEdit, path: &str, summary_ready: bool, input_focused: bool) -> bool {
        let matches_old = |old: &Node| {
            old.cold.get().and_then(|c| c.rare.get()).and_then(|r| r.input.as_deref())
                .is_some_and(|i| i.edit.focused && (old.path == path || i.edit.same_model(edit)))
        };
        let in_old = if summary_ready {
            let old_exiting = old_view.old_exiting_slots(self.tree.exiting_slots_slice());
            self.commit.prev_summary_inputs().iter().chain(old_exiting).any(|&i| old_view.old_node(i).is_some_and(matches_old))
        } else {
            (0..old_view.saved_slot_len()).any(|i| old_view.old_node(i).is_some_and(matches_old))
        };
        in_old || (input_focused && self.kbd.was_unmounted_focused(edit))
    }

    /// Selects the lexicographically smallest offscreen focused input path so hash iteration
    /// never decides between simultaneous requests.
    #[cold] #[inline(never)]
    fn min_virtual_focus_request(&self, only_new: Option<(&types::OldTreeView<'_>, bool, bool)>) -> Option<&str> {
        self.commit.virtual_inputs.iter()
            .filter(|(_, i)| i.edit.focused)
            .filter(|(p, i)| match only_new {
                None => true,
                Some((old_view, summary_ready, input_focused)) => {
                    !self.kbd.focus.is(p.as_str()) && !self.was_input_focused(old_view, &i.edit, p.as_str(), summary_ready, input_focused)
                }
            })
            .map(|(p, _)| p.as_str())
            .min()
    }

    #[inline(never)]
    fn can_keep_focus_path(&self, new_geom: types::NodeGeom<'_>, p: &str) -> bool {
        any_present_node_at_path(&self.tree, p, |j, n| {
            (self.locally_focusable(n)
                || (!n.focus.disabled && !n.hidden()
                    && n.handlers.get().is_some_and(|h| h.modal.is_some())
                    && self.kbd.modal_holds(p)))
                && n.input.as_ref().is_none_or(|inp| inp.access.is_none() || inp.edit.focused)
                && (node_sized_tree(&self.tree, new_geom, j) || n.input.is_some())
                && node_visible_tree(&self.tree, j) && !ancestor_disabled_tree(&self.tree, j)
        }) || self.commit.virtual_inputs.get(p).is_some_and(|i| i.edit.focused)
            || self.virtual_focus_can_keep_in(new_geom, p)
    }

    #[cold] #[inline(never)]
    fn resolve_focus_rescue(&self, old_view: &types::OldTreeView<'_>, new_geom: types::NodeGeom<'_>, old_geom: types::NodeGeom<'_>, kbd_active: bool) -> Option<(String, bool)> {
        self.focus_fallback(old_view, new_geom, old_geom).map(|p| (p, kbd_active))
    }

    #[cold] #[inline(never)]
    fn build_pending_focus_step(&self, step: (String, bool, bool), lost_from: Option<String>) -> (String, bool, bool, Option<String>, Option<String>, Option<String>) {
        let (scope, backward, ring) = step;
        let lost_layer = lost_from.as_ref().and_then(|_| self.active_key_layer().filter(|&l| self.focus_inside_layer(l)).map(|l| self.tree.node(l).path.to_string()));
        let lost_modal = lost_from.as_ref().and_then(|_| self.focused_modal_layer().map(|m| self.tree.node(m).path.to_string()));
        (scope, backward, ring, lost_from, lost_layer, lost_modal)
    }

    #[cold] #[inline(never)]
    fn finish_focus_callbacks(&mut self, app: &mut dyn AppDriver, items: [Option<(bool, bool, Tx)>; 3]) -> bool {
        let mut changed = false;
        for (dirty, cb_shared, mut cb_tx) in items.into_iter().flatten() {
            changed |= dirty;
            self.kbd.focus_cb_dirty = true;
            if cb_shared { app.notify_state_changed(); }
            self.finish_focus_tx(app, &mut cb_tx);
        }
        changed
    }

    #[cold] #[inline(never)]
    fn prune_drag_and_virtual_focus(&mut self) {
        if self.edit.input_click.dragging_path().is_some_and(|p| !any_present_node_at_path(&self.tree, p, |_, n| !n.inert() && n.input.is_some())) {
            self.edit.drop_input_drag();
        }
        if self.commit.virtual_focus.as_deref().is_some_and(|vf| self.kbd.focus.path() != Some(vf.path.as_str()) || any_present_node_at_path(&self.tree, &vf.path, |_, _| true)) {
            self.commit.virtual_focus = None;
        }
    }

    /// In a group whose selection follows focus, focus follows selection too: when the app
    /// selects another item (a shortcut, say), focus in that group moves to it.
    #[doc(hidden)] pub fn sync_follows(&mut self, app: &mut dyn AppDriver) -> bool {
        if self.kbd.in_virtual_focus_move { return false; }
        let Some(i) = self.focused_index() else { return false };
        if self.tree.node(i).input.is_some() || self.tree.node(i).focus.selected || self.tree.node(i).focus.follows == crate::el::FocusFollows::Never {
            return false;
        }
        let Some(g) = self
            .focus_group(i)
            .filter(|&g| self.tree.node(g).focus.follows == crate::el::FocusFollows::Always)
        else {
            return false;
        };
        let Some(j) = self.for_each_focus_group_item(g, |j| {
            let n = self.tree.node(j);
            if n.focus.selected && n.focus.follows != crate::el::FocusFollows::Never {
                std::ops::ControlFlow::Break(j)
            } else {
                std::ops::ControlFlow::Continue(())
            }
        }) else {
            return false;
        };
        let path = self.tree.node(j).path.clone();
        self.set_focus_notifying(app, Some(path.to_string()), self.kbd.focus.keyboard()).1
    }
}

impl focus_machine::KeyboardState {
    #[inline]
    #[doc(hidden)] pub fn set_modal_scope(&mut self, scope: Option<ModalScope>) {
        self.set_modal_scope_indexed(scope, Vec::new());
    }

    #[inline]
    pub(crate) fn set_modal_scope_indexed(
        &mut self,
        scope: Option<ModalScope>,
        own_roots: Vec<(usize, query::modal::ModalOwnRoots)>,
    ) {
        if self.modal_scope.is_none() && scope.is_none() && self.focus_index.modal_own_roots.is_empty() {
            return;
        }
        self.modal_scope = scope;
        self.focus_index.on_modal_scope_replaced(own_roots);
    }

    #[allow(clippy::too_many_arguments)]
    #[inline(never)]
    #[doc(hidden)] pub fn record_unmounted_focused(
        &mut self,
        old_view: &types::OldTreeView<'_>,
        old_exiting: &[usize],
        old_inputs: Option<&[usize]>,
        tree: &types::TreeState,
        new_inputs: &[usize],
        virtual_inputs: &HashMap<String, Box<InputSpec>>,
    ) {
        let mut check = |old: &Node| {
            if let Some(input) = old.cold.get().and_then(|c| c.rare.get()).and_then(|r| r.input.as_deref())
                && input.edit.focused
                && !any_present_node_at_path(tree, old.path.as_str(), |_, n| n.input.is_some())
                && !new_inputs.iter().any(|&j| {
                    tree.node(j).cold.get().and_then(|c| c.rare.get()).and_then(|r| r.input.as_deref()).is_some_and(|i| i.edit.same_model(&input.edit))
                })
                && !virtual_inputs.values().any(|i| i.edit.same_model(&input.edit))
                && !self.unmounted_focused.iter().any(|w| input.edit.matches_history(w))
            {
                self.unmounted_focused.push(input.edit.weak_history());
            }
        };
        if let Some(inputs) = old_inputs {
            for &i in inputs { if let Some(old) = old_view.old_node(i) { check(old); } }
            for &i in old_exiting { if let Some(old) = old_view.old_node(i) { check(old); } }
        } else {
            for i in 0..old_view.saved_slot_len() { if let Some(old) = old_view.old_node(i) { check(old); } }
        }
    }

    #[inline]
    #[doc(hidden)] pub fn was_unmounted_focused(&self, edit: &crate::edit::TextEdit) -> bool {
        self.unmounted_focused.iter().any(|w| edit.matches_history(w))
    }

    #[inline(never)]
    #[doc(hidden)] pub fn prune_unmounted_focused(
        &mut self, new_nodes: &[Node], new_inputs: &[usize], virtual_inputs: &HashMap<String, Box<InputSpec>>,
    ) {
        self.unmounted_focused.retain(|w| {
            w.strong_count() > 0
                && !new_inputs.iter().any(|&j| new_nodes[j].input.as_ref().is_some_and(|i| i.edit.matches_history(w)))
                && !virtual_inputs.values().any(|i| i.edit.matches_history(w))
        });
    }
}

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn count_focus_swap_topo_rebuilds<R>(f: impl FnOnce() -> R) -> (R, usize) { (f(), 0) }
