//! Focus reconciliation across commits: the modal scope, requested focus and follows.

use super::*;

/// Returns whether any node in `nodes` has `n.path == path` and satisfies `pred(j, n)`.
/// Probes `path_ids` + `node_index` in O(1) for confirmed hits (and unique-index negatives),
/// falling back to a linear scan on an index miss, path mismatch, or duplicate paths (matching
/// `TreeState::find_path`).
#[inline(always)]
pub(super) fn any_node_at_path(
    path_ids: &HashMap<types::NodePath, NodeId>,
    node_index: &NodeIndex,
    nodes: &[Node],
    path: &str,
    mut pred: impl FnMut(usize, &Node) -> bool,
) -> bool {
    any_node_at_path_dyn(path_ids, node_index, nodes, path, &mut pred)
}

#[cold] #[inline(never)]
fn scan_nodes_at_path<'p>(nodes: &[Node], path: &str, pred: &mut (dyn FnMut(usize, &Node) -> bool + 'p)) -> bool {
    nodes.iter().enumerate().any(|(k, n)| n.path == path && pred(k, n))
}

#[inline(never)]
fn any_node_at_path_dyn(
    path_ids: &HashMap<types::NodePath, NodeId>,
    node_index: &NodeIndex,
    nodes: &[Node],
    path: &str,
    pred: &mut dyn FnMut(usize, &Node) -> bool,
) -> bool {
    let unique_index = node_index.len() == nodes.len();
    let index_matches = nodes.first().is_none_or(|n0| node_index.get(&n0.id) == Some(&0));
    let found = if let Some(id) = path_ids.get(path)
        && let Some(&j) = node_index.get(id)
        && let Some(n) = nodes.get(j)
        && n.path == path
    {
        if pred(j, n) { true } else if unique_index && index_matches { false } else { scan_nodes_at_path(nodes, path, pred) }
    } else {
        scan_nodes_at_path(nodes, path, pred)
    };
    #[cfg(any(test, feature = "test-helpers"))]
    debug_assert_eq!(found, scan_nodes_at_path(nodes, path, pred), "any_node_at_path({path:?}) differed from a linear scan");
    found
}

#[inline]
fn path_within(path: &str, root: &str) -> bool {
    path == root || (path.len() > root.len() && path.starts_with(root) && path.as_bytes()[root.len()] == b'/')
}

#[inline]
fn first_link_in(node: &Node) -> Option<usize> {
    (node.input.is_none() && links::link_count(node) > 0).then_some(0)
}

/// Collects ascending indices of `r.input.is_some()` nodes in `nodes`, carrying sparse indices
/// across `reused` spans from `prev_inputs` when available so memo-reused subtrees are skipped in
/// O(log inputs + inputs_in_span) instead of scanning all `nodes`.
#[inline(never)]
fn collect_new_inputs(
    nodes: &[Node],
    reused: &[crate::runtime::commit::memo_reuse::ReusedSpan],
    prev_inputs: Option<(&[usize], usize)>,
) -> Vec<usize> {
    let mut out = Vec::new();
    let push_if_input = |i: usize, out: &mut Vec<usize>| {
        #[cfg(any(test, feature = "test-helpers"))]
        note_focus_input_visit();
        if nodes[i].cold.get().and_then(|c| c.rare.get()).is_some_and(|r| r.input.is_some()) {
            out.push(i);
        }
    };
    let Some((prev, prev_present_len)) = prev_inputs else {
        for i in 0..nodes.len() {
            push_if_input(i, &mut out);
        }
        return out;
    };
    let n = nodes.len();
    let mut cur = 0usize;
    for span in reused {
        if span.len == 0
            || span.new_start < cur
            || span.new_start.checked_add(span.len).is_none_or(|e| e > n)
            || span.old_start.checked_add(span.len).is_none_or(|e| e > prev_present_len)
        {
            continue;
        }
        for i in cur..span.new_start {
            push_if_input(i, &mut out);
        }
        let r = span.new_start;
        if span.len <= 2 {
            for i in r..r + span.len {
                push_if_input(i, &mut out);
            }
        } else if !prev.is_empty() {
            let old_end = span.old_start + span.len;
            let lo = prev.partition_point(|&i| i < span.old_start);
            for &oi in &prev[lo..] {
                if oi >= old_end {
                    break;
                }
                out.push(r + (oi - span.old_start));
            }
        }
        cur = r + span.len;
    }
    for i in cur..n {
        push_if_input(i, &mut out);
    }
    out
}

/// Returns `true` when `old_nodes` and `nodes` share `parent()` at every slot, skipping
/// interior slots of in-place `same_path` spans (matching `apply::finalize::is_same_id_topo`).
#[inline]
fn is_same_parent_topo(old_nodes: &[Node], nodes: &[Node], reused: &[crate::runtime::commit::memo_reuse::ReusedSpan]) -> bool {
    let n = nodes.len();
    if old_nodes.len() != n { return false; }
    let mut cur = 0usize;
    for s in reused {
        if !s.same_path || s.len == 0 || s.new_start != s.old_start || s.new_start < cur || s.new_start.checked_add(s.len).is_none_or(|e| e > n) { continue; }
        if (cur..=s.new_start).any(|i| old_nodes[i].parent() != nodes[i].parent()) { return false; }
        cur = s.new_start + s.len;
    }
    let same = (cur..n).all(|i| old_nodes[i].parent() == nodes[i].parent());
    #[cfg(debug_assertions)] if same { debug_assert!(old_nodes.iter().zip(nodes).all(|(o, n)| o.parent() == n.parent()), "is_same_parent_topo mismatch"); }
    same
}

impl RuntimeCore {
    #[doc(hidden)] pub fn refresh_modal_index(&mut self) {
        let nodes_gen = self.tree.nodes_gen();
        let scope = if let Some(indices) = self.tree.fresh_input_indices() {
            if indices.modal_nodes.is_empty() {
                None
            } else {
                ModalScope::build_from(
                    &self.tree.nodes,
                    nodes_gen,
                    indices.modal_nodes.iter().copied(),
                    self.paint.layer_paint_order(),
                    |i| self.subtree_exiting(i),
                    |i| self.subtree_unmounted(i),
                )
            }
        } else {
            ModalScope::build(
                &self.tree.nodes,
                nodes_gen,
                self.paint.layer_paint_order(),
                |i| self.subtree_exiting(i),
                |i| self.subtree_unmounted(i),
            )
        };
        self.kbd.set_modal_scope(scope);
    }

    // EG2-PR7A: pre-finalize_apply (incoming uncommitted `nodes` and temporary `SlotTopo` swap).
    #[allow(clippy::too_many_arguments)] #[doc(hidden)] pub fn sync_requested_focus(
        &mut self,
        app: &mut dyn AppDriver,
        nodes: &mut Vec<Node>,
        new_overrides: &mut HashMap<NodeId, MRect>,
        new_origins: &mut Vec<[f32; 2]>,
        reused: &[crate::runtime::commit::memo_reuse::ReusedSpan],
        no_focus_rescue: bool,
        revalidating: bool,
    ) -> bool {
        let old_present_len = self.commit.memo.present_len.min(self.tree.live_len());
        let summary_ready = self.commit.summary_ready_for_apply(
            self.tree.nodes_gen(),
            old_present_len,
            self.tree.live_len(),
            self.tree.nodes.as_ptr() as usize,
        );
        #[cfg(any(test, feature = "test-helpers"))]
        if summary_ready {
            let sum_inputs = self.commit.prev_summary_inputs();
            let sum_return_to = self.commit.prev_summary_return_to();
            for (i, old) in self.tree.walk_nodes().filter(|&(i, _)| i < old_present_len) {
                if old.cold.get().and_then(|c| c.rare.get()).is_some_and(|r| r.input.is_some()) {
                    assert!(sum_inputs.binary_search(&i).is_ok(), "prev_summary.flags.inputs missed old present node {i}");
                }
                if old.cold.get().and_then(|c| c.focus.get()).is_some_and(|f| f.return_to.is_some()) {
                    assert!(sum_return_to.binary_search(&i).is_ok(), "prev_summary.flags.return_to missed old present node {i}");
                }
            }
        }
        let new_inputs = collect_new_inputs(
            nodes,
            reused,
            summary_ready.then(|| (self.commit.prev_summary_inputs(), old_present_len)),
        );
        #[cfg(any(test, feature = "test-helpers"))]
        if summary_ready {
            let expected: Vec<usize> = nodes.iter().enumerate()
                .filter_map(|(i, n)| {
                    n.cold.get().and_then(|c| c.rare.get()).is_some_and(|r| r.input.is_some()).then_some(i)
                })
                .collect();
            assert_eq!(new_inputs, expected, "collect_new_inputs diverged from full scan");
        }
        // A `Tx::focus_when_shown` still owed stands until the user's own input or another ask,
        // whatever focus did meanwhile (a closing palette leaves it nowhere, then on the prompt).
        let owed = self.kbd.focus_owed.take().map(|(scope, key, ring)| (scope, key, ring, crate::el::FocusAsk::WhenShown));
        let request = self.kbd.focus_request.take();
        let had_explicit_request = request.is_some();
        if had_explicit_request { self.kbd.pending_virtual_focus = None; }
        let blurred = matches!(request, Some(focus_machine::FocusRequest::Blur));
        let mut step_in = None;
        let asked = match request {
            Some(focus_machine::FocusRequest::Focus(scope, key, ring, ask)) => Some((scope, key, ring, ask)),
            Some(focus_machine::FocusRequest::StepIn { scope, backward, ring }) => {
                step_in = Some((scope, backward, ring));
                None
            }
            Some(focus_machine::FocusRequest::Blur) | None => owed,
        };
        if blurred { self.kbd.focus_before_commit = None; }
        let waits = asked
            .as_ref()
            .filter(|(.., ask)| *ask == crate::el::FocusAsk::WhenShown)
            .map(|(scope, key, ring, _)| (scope.clone(), key.clone(), *ring));
        let has_old_inputs = !summary_ready
            || old_present_len < self.tree.live_len()
            || !self.commit.prev_summary_inputs().is_empty();
        if has_old_inputs {
            self.kbd.record_unmounted_focused(
                &self.tree.nodes,
                summary_ready.then(|| (self.commit.prev_summary_inputs(), old_present_len)),
                nodes, &new_inputs, &self.tree.path_ids, &self.tree.node_index, &self.commit.virtual_inputs,
            );
        }
        let old_geom = self.tree.prev_geom(&self.commit.layout);
        let new_geom = types::NodeGeom::curr(&self.commit.layout, new_overrides, &self.tree.exiting_boxes, &[], new_origins);
        let mut restore_suppressed = false;
        let has_return_to = !summary_ready
            || old_present_len < self.tree.live_len()
            || !self.commit.prev_summary_return_to().is_empty();
        let restore = if !blurred && has_return_to {
            self.resolve_focus_restore(nodes, old_geom, new_geom, summary_ready, old_present_len, &mut restore_suppressed)
        } else { None };
        let entered = if self.commit.defaults.focus_into_popovers && !blurred && (self.kbd.focus.keyboard() || self.kbd.pending_nav_key) {
            self.resolve_popover_entry(nodes)
        } else { None };
        let mut return_suppressed = false;
        let asked = if let Some(req) = asked {
            self.resolve_asked_focus(nodes, new_geom, req, &mut return_suppressed)
        } else { None };
        let virtual_picked = self.kbd.pending_virtual_focus.as_ref()
            .and_then(|pending| self.resolve_pending_virtual_focus(nodes, new_geom, pending));
        if virtual_picked.is_some() { self.kbd.pending_virtual_focus = None; }
        let input_focused = self.kbd.focus.path().is_some_and(|p| self.is_input_focused(nodes, p));
        // A newly requested text field wins; a focused control otherwise retains focus. Nothing
        // inside an `El::inert` subtree or disabled by `El::disabled` takes or keeps it.
        // Collect both the first newly requested field (stopping immediately) and the first
        // focused field overall in a single pass over `new_inputs`.
        let mut first_newly_requested: Option<&str> = None;
        let mut first_requested: Option<&str> = None;
        for &j in &new_inputs {
            #[cfg(any(test, feature = "test-helpers"))]
            note_focus_input_visit();
            let n = &nodes[j];
            let Some(input) = n.cold.get().and_then(|c| c.rare.get()).and_then(|r| r.input.as_deref()) else {
                continue;
            };
            if !input.edit.focused || !self.locally_focusable(n) || !node_shown(nodes, new_geom, j) || ancestor_disabled(nodes, j) {
                continue;
            }
            let p = n.path.as_str();
            if first_requested.is_none() {
                first_requested = Some(p);
            }
            if !self.kbd.focus.is(p) && !self.was_input_focused(&input.edit, p, summary_ready, old_present_len, input_focused) {
                first_newly_requested = Some(p);
                break;
            }
        }
        let drop_return = (restore.is_none() && restore_suppressed)
            || (asked.is_none() && return_suppressed);
        let keep_focus = !blurred && !drop_return;
        let kbd_active = self.kbd.focus.keyboard();
        let has_virtual_inputs = !self.commit.virtual_inputs.is_empty();
        let newly_requested_win = first_newly_requested.or_else(|| {
            has_virtual_inputs.then(|| self.min_virtual_focus_request(Some((summary_ready, old_present_len, input_focused)))).flatten()
        });
        let has_newly_requested = newly_requested_win.is_some();
        let keep_pending_step = revalidating
            && !had_explicit_request
            && !has_newly_requested
            && asked.is_none()
            && self.kbd.pending_focus_step.is_some();
        let next_with_select = newly_requested_win
            .map(|p| (p.to_owned(), true))
            .or_else(|| asked.as_ref().map(|(p, _, ring, ask)| {
                let sel = match ask {
                    crate::el::FocusAsk::Focus
                    | crate::el::FocusAsk::FocusPath
                    | crate::el::FocusAsk::WhenShown
                    | crate::el::FocusAsk::NextIn
                    | crate::el::FocusAsk::PreviousIn => true,
                    crate::el::FocusAsk::Return => *ring || kbd_active,
                };
                (p.clone(), sel)
            }))
            .or_else(|| virtual_picked.as_ref().map(|(p, _, _)| (p.clone(), true)))
            .or_else(|| restore.as_ref().map(|(p, _)| (p.clone(), kbd_active)))
            .or_else(|| entered.clone().map(|p| (p, true)))
            .or_else(|| keep_focus.then(|| self.kbd.focus.owned().filter(|p| self.can_keep_focus_path(nodes, new_geom, p))).flatten().map(|p| (p, false)))
            .or_else(|| keep_focus.then(|| first_requested.or_else(|| has_virtual_inputs.then(|| self.min_virtual_focus_request(None)).flatten()).map(|p| (p.to_owned(), false))).flatten())
            .or_else(|| (keep_focus && !no_focus_rescue && step_in.is_none() && !keep_pending_step && self.kbd.pending_virtual_focus.is_none()).then(|| self.resolve_focus_rescue(nodes, new_geom, old_geom, kbd_active)).flatten());
        let (next, select_all) = match next_with_select {
            Some((p, sel)) => (Some(p), sel),
            None => (None, false),
        };
        // State may have deleted a row. Only the new view's accessors are valid now.
        // Use the same focus path as input events, then restore the old presentation
        // tree so apply can retain its exit visuals.
        let explicit = asked.as_ref().filter(|(p, ..)| next.as_deref() == Some(p.as_str()));
        let virtual_hit = explicit.is_none().then(|| virtual_picked.as_ref().filter(|(p, ..)| next.as_deref() == Some(p.as_str()))).flatten();
        let restored = (explicit.is_none() && virtual_hit.is_none()).then(|| restore.as_ref().filter(|(p, _)| next.as_deref() == Some(p.as_str()))).flatten();
        let target_link = explicit
            .map(|(_, link, ..)| *link)
            .or_else(|| virtual_hit.map(|(_, link, _)| *link))
            .or_else(|| restored.map(|(_, link)| *link));
        let keep_entry = explicit.is_none() && virtual_hit.is_none() && next.as_deref() == self.kbd.focus.path();
        if explicit.is_some() || blurred { self.kbd.pending_nav_key = false; }
        let nav_entered = self.kbd.pending_nav_key && entered.is_some() && next.as_deref() == entered.as_deref();
        let keyboard = explicit.map_or_else(
            || virtual_hit.map_or_else(|| self.kbd.focus.keyboard() || nav_entered, |(_, _, ring)| *ring),
            |(_, _, ring, _)| *ring,
        );
        let preserve_returned = revalidating
            && !had_explicit_request
            && asked.is_none()
            && self.kbd.focus.path() == next.as_deref();
        self.kbd.set_focus_returned(
            matches!(explicit, Some((_, _, _, crate::el::FocusAsk::Return)))
                || (preserve_returned && self.kbd.focus_returned()),
        );
        if drop_return && next.is_none() { self.kbd.focus_before_commit = None; }
        if asked.is_none() && let Some(owed) = waits { self.kbd.focus_owed = Some(owed); }
        let old_path = self.kbd.focus.owned();
        if !keep_pending_step {
            self.kbd.pending_focus_step = if !has_newly_requested && let Some(step) = step_in {
                Some(self.build_pending_focus_step(step, next.is_none().then(|| old_path.clone()).flatten()))
            } else {
                None
            };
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
            // Detach `modal_scope` (prior commit's indices) and reuse `topo` / `kbd.swap_topo` across the swap.
            let before_swap_gen = self.tree.nodes_gen();
            let saved_modal_scope = self.kbd.modal_scope.take();
            let identity_topo = self.tree.topo_is_synced() && self.tree.live_len() == nodes.len()
                && self.tree.present_len == nodes.len() && old_present_len == nodes.len()
                && is_same_parent_topo(&self.tree.nodes, nodes, reused);
            let saved_topo = (!identity_topo).then(|| {
                let saved = self.tree.take_topo_for_swap(); std::mem::swap(&mut self.tree.topo, &mut self.kbd.swap_topo); saved
            });
            std::mem::swap(&mut self.tree.nodes, nodes);
            std::mem::swap(&mut self.tree.local_overrides, new_overrides);
            std::mem::swap(&mut self.tree.root_origins, new_origins);
            self.nodes_replaced();
            let swap_in_gen = self.tree.nodes_gen();
            if identity_topo {
                self.tree.on_identity_nodes_gen(before_swap_gen, swap_in_gen);
            } else {
                #[cfg(any(test, feature = "test-helpers"))] FOCUS_SWAP_TOPO_REBUILDS.with(|c| c.set(c.get() + 1));
                let swapped_len = self.tree.live_len(); self.tree.sync_topo_with_present(swapped_len);
            }
            changed = self.set_focus_entry_with_inputs(app, next, keyboard, focus_machine::FocusPass::SyncAll { keep_entry }, select_all, Some(&new_inputs));
            if let Some(link) = target_link {
                match link {
                    Some(k) => self.edit.set_link_focus(k),
                    None => self.edit.blur_links(),
                }
            } else if let Some(i) = self.focused_index()
                && self.tree.node(i).input.is_none()
                && !self.edit.link_focused(self.tree.node(i))
            {
                self.edit.enter_links(self.tree.node(i), false);
            }
            let cb = if moved { self.notify_focus_change(app, old_path.as_deref(), Some(nodes)) } else { None };
            let space_cb = if (moved || self.edit.link_focus() != old_link) && self.kbd.armed_space.is_held() { self.disarm_space_collecting(app) } else { None };
            let link_cb = self.notify_link_focus_change(app, Some((nodes, new_overrides, new_origins)));
            std::mem::swap(&mut self.tree.nodes, nodes);
            std::mem::swap(&mut self.tree.local_overrides, new_overrides);
            std::mem::swap(&mut self.tree.root_origins, new_origins);
            if let Some(saved_topo) = saved_topo {
                std::mem::swap(&mut self.tree.topo, &mut self.kbd.swap_topo);
                self.kbd.swap_topo.clear();
                self.tree.restore_topo_after_swap(saved_topo);
            }
            self.kbd.modal_scope = saved_modal_scope;
            self.tree.built = was_built;
            self.nodes_replaced();
            let after_swap_gen = self.tree.nodes_gen();
            self.tree.on_identity_nodes_gen(if identity_topo { swap_in_gen } else { before_swap_gen }, after_swap_gen);
            self.commit.a11y_reused.on_identity_gen(before_swap_gen, after_swap_gen);
            crate::runtime::hooks::paint::on_identity_nodes_gen(&mut self.paint, before_swap_gen, after_swap_gen);
            if summary_ready {
                self.commit.advance_summary_gen(after_swap_gen, true);
            }
            if cb.is_some() || space_cb.is_some() || link_cb.is_some() {
                changed |= self.finish_focus_callbacks(app, [cb, space_cb, link_cb]);
            }
        }
        if changed { self.kbd.focus_cb_dirty = true; }
        if (blurred || drop_return || no_focus_rescue) && self.kbd.focus.path().is_none() {
            // An explicit blur, suppressed pointer focus-return, or `Cx::no_focus_rescue` hands
            // nothing on from a gone control. Keep `blurred` intact while a pointer press is held
            // unless this was an explicit `Tx::blur` or suppressed focus-return, so a scrim press
            // that closes an `El::focus_return` popover still sees what was blurred on pointer-up.
            self.kbd.focus.step(focus_machine::FocusEvent::Dropped);
            if blurred || drop_return {
                self.kbd.focus.step(focus_machine::FocusEvent::Settled);
            }
        }
        if !self.pointer.press.is_held() {
            self.kbd.focus.step(focus_machine::FocusEvent::Settled);
        }
        if !self.kbd.unmounted_focused.is_empty() {
            self.kbd.prune_unmounted_focused(nodes, &new_inputs, &self.commit.virtual_inputs);
        }
        if self.edit.input_click.dragging_path().is_some() || self.commit.virtual_focus.is_some() {
            self.prune_drag_and_virtual_focus(nodes);
        }
        changed
    }

    #[inline]
    fn pointer_return_blocked(&self, node: &Node) -> bool {
        !self.kbd.focus.keyboard() && !self.allows_press_focus(node) && node.input.is_none()
    }

    #[cold] #[inline(never)]
    fn find_link_focus_target(&self, nodes: &[Node], new_geom: types::NodeGeom<'_>, scope: Option<&str>, key: &str, ask: crate::el::FocusAsk) -> Option<(usize, usize)> {
        (0..nodes.len()).find_map(|j| {
            if nodes[j].input.is_some() { return None; }
            if !scope.is_none_or(|s| !s.is_empty() && super::focus_scope_matches(&nodes[j].path, s, ask)) { return None; }
            let k = nodes[j].text()?.cold.links.iter().position(|l| l.id == key)?;
            if !self.locally_focusable(&nodes[j]) || !node_shown(nodes, new_geom, j) || ancestor_disabled(nodes, j) { return None; }
            Some((j, k))
        })
    }

    #[cold] #[inline(never)]
    fn resolve_focus_restore(
        &self, nodes: &[Node], old_geom: types::NodeGeom<'_>, new_geom: types::NodeGeom<'_>,
        summary_ready: bool, old_present_len: usize, restore_suppressed: &mut bool,
    ) -> Option<(String, Option<usize>)> {
        let check_restore = |i: usize| {
            let old = self.tree.node(i);
            let key = old.cold.get().and_then(|c| c.focus.get()).and_then(|f| f.return_to.as_deref())?;
            if self.subtree_exiting(i) || any_node_at_path(&self.tree.path_ids, &self.tree.node_index, nodes, old.path.as_str(), |_, _| true) { return None; }
            let focused = self.kbd.focus.now_or_blurred()?;
            let has_children = if self.tree.topo_is_synced() { self.tree.first_child(i).is_some() } else { self.tree.walk_nodes().any(|(_, m)| m.parent() == Some(i)) };
            let scope = if !has_children && !self.takes_focus(old) && old.input.is_none()
                && { let (ow, oh) = old_geom.size(old); ow == 0.0 && oh == 0.0 } {
                let p = self.tree.get_node(old.parent()?)?;
                if p.is_moved_stub() || p.path.is_empty() { nodes.get(self.tree.slot_of_id(p.id)?)?.path.as_str() } else { p.path.as_str() }
            } else { old.path.as_str() };
            if !path_within(focused, scope) { return None; }
            let by_key = nodes.iter().enumerate().find(|(_, n)| n.key.as_deref() == Some(key)).and_then(|(anchor_idx, anchor)| {
                let candidates = (0..nodes.len()).filter(|&j| self.locally_focusable(&nodes[j])
                    && path_within(&nodes[j].path, &anchor.path)
                    && node_in_subtree(nodes, j, anchor_idx)
                    && node_shown(nodes, new_geom, j)
                    && !ancestor_disabled(nodes, j));
                candidates.clone().find(|&j| nodes[j].focus.selected).or_else(|| candidates.into_iter().next()).map(|j| (j, first_link_in(&nodes[j])))
            });
            let (j, link) = by_key.or_else(|| self.find_link_focus_target(nodes, new_geom, None, key, crate::el::FocusAsk::Return).map(|(j, k)| (j, Some(k))))?;
            if self.pointer_return_blocked(&nodes[j]) { *restore_suppressed = true; return None; }
            Some((nodes[j].path.to_string(), link))
        };
        if summary_ready {
            (old_present_len..self.tree.live_len()).rev().chain(self.commit.prev_summary_return_to().iter().copied().rev()).find_map(check_restore)
        } else {
            (0..self.tree.live_len()).rev().find_map(check_restore)
        }
    }

    /// With `Cx::focus_into_popovers`, a non-modal dialog (a popover) mounting while the keyboard
    /// has focus on the trigger it returns focus to takes focus (`El::autofocus`, else first
    /// focusable descendant).
    #[cold] #[inline(never)]
    fn resolve_popover_entry(&self, new_nodes: &[Node]) -> Option<String> {
        let focused = self.kbd.focus.path()?;
        // `self.tree.node_index` already indexes incoming `nodes`, so probe it as an O(1) hint for
        // unshifted `self.tree.nodes` hits; spill to SipHash maps only if multiple dialogs miss.
        let old_nodes: &[Node] = &self.tree.nodes;
        let (mut old_paths, mut old_path_scanned): (Option<std::collections::HashSet<&str>>, bool) = (None, false);
        let (mut anchor_keys, mut anchor_key_scanned): (Option<std::collections::HashMap<&str, usize>>, bool) = (None, false);
        (0..new_nodes.len()).find_map(|i| {
            let n = &new_nodes[i];
            let key = n.cold.get().and_then(|c| c.focus.get()).and_then(|f| f.return_to.as_deref())?;
            if n.role() != "dialog" || n.handlers.get().is_some_and(|h| h.modal.is_some()) || !node_visible(new_nodes, i) { return None; }
            let path = n.path.as_str();
            let existed = if let Some(seen) = old_paths.as_ref() {
                seen.contains(path)
            } else if self.tree.path_ids.get(path).and_then(|&id| self.tree.slot_of_id(id)).and_then(|j| old_nodes.get(j)).is_some_and(|old| old.path == path) {
                true
            } else if old_path_scanned {
                let seen: std::collections::HashSet<&str> = old_nodes.iter().map(|old| old.path.as_str()).collect();
                let hit = seen.contains(path);
                old_paths = Some(seen);
                hit
            } else {
                old_path_scanned = true;
                any_node_at_path(&self.tree.path_ids, &self.tree.node_index, old_nodes, path, |_, _| true)
            };
            if existed { return None; }
            let anchor_idx = if let Some(keys) = anchor_keys.as_ref() {
                keys.get(key).copied()?
            } else if anchor_key_scanned {
                let mut keys = std::collections::HashMap::new();
                for (idx, a) in new_nodes.iter().enumerate() {
                    if let Some(k) = a.key.as_deref() { keys.entry(k).or_insert(idx); }
                }
                let hit = keys.get(key).copied();
                anchor_keys = Some(keys);
                hit?
            } else {
                anchor_key_scanned = true;
                new_nodes.iter().position(|a| a.key.as_deref() == Some(key))?
            };
            if !path_within(focused, &new_nodes[anchor_idx].path) { return None; }
            let inside = (i + 1..new_nodes.len()).take_while(|&j| node_in_subtree(new_nodes, j, i))
                .filter(|&j| path_within(&new_nodes[j].path, &n.path) && node_visible(new_nodes, j) && self.can_take_focus_in(new_nodes, j));
            inside.clone().find(|&j| new_nodes[j].focus.autofocus).or_else(|| inside.into_iter().next()).map(|j| new_nodes[j].path.to_string())
        })
    }

    /// Resolves programmatic `Tx::focus`: first shown element with `key`, or its first focusable
    /// child, else a shown text's `Link` with that id.
    #[cold] #[inline(never)]
    fn resolve_asked_focus(
        &self, nodes: &[Node], new_geom: types::NodeGeom<'_>,
        req: (Option<String>, String, bool, crate::el::FocusAsk), return_suppressed: &mut bool,
    ) -> Option<(String, Option<usize>, bool, crate::el::FocusAsk)> {
        let (scope, key, ring, ask) = req;
        let scope_ref = scope.as_deref();
        let in_scope = |j: usize| match scope_ref {
            None => true,
            Some("") => false,
            Some(s) => nodes[j].parent().is_some_and(|p| super::focus_scope_matches(&nodes[p].path, s, ask)),
        };
        let by_key = (0..nodes.len())
            .find(|&j| nodes[j].key.as_deref() == Some(key.as_str()) && node_shown(nodes, new_geom, j) && in_scope(j))
            .and_then(|anchor| {
                (anchor..nodes.len()).take_while(|&j| node_in_subtree(nodes, j, anchor))
                    .find(|&j| path_within(&nodes[j].path, &nodes[anchor].path) && self.locally_focusable(&nodes[j]) && node_shown(nodes, new_geom, j) && !ancestor_disabled(nodes, j))
                    .map(|j| (j, first_link_in(&nodes[j])))
            });
        let (j, link) = by_key.or_else(|| self.find_link_focus_target(nodes, new_geom, scope_ref, key.as_str(), ask).map(|(j, k)| (j, Some(k))))?;
        if ask == crate::el::FocusAsk::Return && !ring && self.pointer_return_blocked(&nodes[j]) {
            *return_suppressed = true;
            return None;
        }
        Some((nodes[j].path.to_string(), link, ring, ask))
    }

    #[cold] #[inline(never)]
    fn resolve_pending_virtual_focus(&self, nodes: &[Node], new_geom: types::NodeGeom<'_>, pending: &focus_machine::PendingVirtualFocus) -> Option<(String, Option<usize>, bool)> {
        let row_path = crate::runtime::commit::path::node_path(&pending.list_path, Some(&pending.row_key), 0);
        let group_idx = nodes.iter().position(|n| n.path == pending.group_path && n.focus.group)?;
        let anchor = nodes.iter().position(|n| n.path == row_path)?;
        let mut picked = None;
        for j in anchor..nodes.len() {
            if j != anchor && !node_in_subtree(nodes, j, anchor) { break; }
            if self.locally_focusable(&nodes[j]) && node_shown(nodes, new_geom, j) && !ancestor_disabled(nodes, j) && self.group_in(nodes, j) == Some(group_idx) {
                if pending.target_path.as_deref() == Some(nodes[j].path.as_str()) { picked = Some(j); break; }
                if pending.target_path.is_none() || picked.is_none() || pending.prefer_last {
                    picked = Some(j);
                    if pending.target_path.is_none() && !pending.prefer_last { break; }
                }
            }
        }
        picked.map(|j| (nodes[j].path.to_string(), first_link_in(&nodes[j]), pending.ring))
    }

    #[inline(never)]
    fn is_input_focused(&self, nodes: &[Node], p: &str) -> bool {
        any_node_at_path(&self.tree.path_ids, &self.tree.node_index, nodes, p, |j, n| {
            self.locally_focusable(n)
                && n.cold.get().and_then(|c| c.rare.get()).and_then(|r| r.input.as_deref()).is_some_and(|i| i.access.is_none() || i.edit.focused)
                && !n.inert() && !ancestor_disabled(nodes, j)
        }) || self.commit.virtual_inputs.get(p).is_some_and(|i| i.edit.focused)
    }

    #[cold] #[inline(never)]
    fn was_input_focused(&self, edit: &crate::edit::TextEdit, path: &str, summary_ready: bool, old_present_len: usize, input_focused: bool) -> bool {
        let matches_old = |old: &Node| {
            old.cold.get().and_then(|c| c.rare.get()).and_then(|r| r.input.as_deref())
                .is_some_and(|i| i.edit.focused && (old.path == path || i.edit.same_model(edit)))
        };
        let in_old = if summary_ready {
            self.commit.prev_summary_inputs().iter().any(|&i| matches_old(self.tree.node(i)))
                || (old_present_len..self.tree.live_len()).any(|i| matches_old(self.tree.node(i)))
        } else {
            self.tree.walk_nodes().any(|(_, n)| matches_old(n))
        };
        in_old || (input_focused && self.kbd.was_unmounted_focused(edit))
    }

    /// Selects the lexicographically smallest offscreen focused input path so hash iteration
    /// never decides between simultaneous requests.
    #[cold] #[inline(never)]
    fn min_virtual_focus_request(&self, only_new: Option<(bool, usize, bool)>) -> Option<&str> {
        self.commit.virtual_inputs.iter()
            .filter(|(_, i)| i.edit.focused)
            .filter(|(p, i)| match only_new {
                None => true,
                Some((summary_ready, old_present_len, input_focused)) => {
                    !self.kbd.focus.is(p.as_str())
                        && !self.was_input_focused(&i.edit, p.as_str(), summary_ready, old_present_len, input_focused)
                }
            })
            .map(|(p, _)| p.as_str())
            .min()
    }

    #[inline(never)]
    fn can_keep_focus_path(&self, nodes: &[Node], new_geom: types::NodeGeom<'_>, p: &str) -> bool {
        any_node_at_path(&self.tree.path_ids, &self.tree.node_index, nodes, p, |j, n| {
            (self.locally_focusable(n)
                || (!n.focus.disabled && !n.hidden()
                    && n.handlers.get().is_some_and(|h| h.modal.is_some())
                    && self.kbd.modal_holds(p)))
                && n.input.as_ref().is_none_or(|inp| inp.access.is_none() || inp.edit.focused)
                && (node_sized(nodes, new_geom, j) || n.input.is_some())
                && node_visible(nodes, j) && !ancestor_disabled(nodes, j)
        }) || self.commit.virtual_inputs.get(p).is_some_and(|i| i.edit.focused)
            || self.virtual_focus_can_keep_in(nodes, new_geom, p)
    }

    #[cold] #[inline(never)]
    fn resolve_focus_rescue(&self, nodes: &[Node], new_geom: types::NodeGeom<'_>, old_geom: types::NodeGeom<'_>, kbd_active: bool) -> Option<(String, bool)> {
        self.focus_fallback(nodes, new_geom, old_geom).map(|p| (p, kbd_active))
    }

    #[cold] #[inline(never)]
    fn build_pending_focus_step(&self, step: (String, bool, bool), lost_from: Option<String>) -> (String, bool, bool, Option<String>, Option<String>, Option<String>) {
        let (scope, backward, ring) = step;
        let lost_layer = lost_from.as_ref().and_then(|_| {
            self.active_key_layer().filter(|&l| self.focus_inside_layer(l)).map(|l| self.tree.node(l).path.to_string())
        });
        let lost_modal = lost_from.as_ref().and_then(|_| {
            self.focused_modal_layer().map(|m| self.tree.node(m).path.to_string())
        });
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
    fn prune_drag_and_virtual_focus(&mut self, nodes: &[Node]) {
        if self.edit.input_click.dragging_path().is_some_and(|p| {
            !any_node_at_path(&self.tree.path_ids, &self.tree.node_index, nodes, p, |_, n| !n.inert() && n.input.is_some())
        }) {
            self.edit.drop_input_drag();
        }
        if self.commit.virtual_focus.as_deref().is_some_and(|vf| {
            self.kbd.focus.path() != Some(vf.path.as_str())
                || any_node_at_path(&self.tree.path_ids, &self.tree.node_index, nodes, &vf.path, |_, _| true)
        }) {
            self.commit.virtual_focus = None;
        }
    }

    /// In a group whose selection follows focus, focus follows selection too: when the app
    /// selects another item (a shortcut, say), focus in that group moves to it.
    #[doc(hidden)] pub fn sync_follows(&mut self, app: &mut dyn AppDriver) -> bool {
        let Some(i) = self.focused_index() else { return false };
        if self.tree.node(i).input.is_some()
            || self.tree.node(i).focus.selected
            || self.tree.node(i).focus.follows == crate::el::FocusFollows::Never
        {
            return false;
        }
        let Some(g) = self
            .focus_group(i)
            .filter(|&g| self.tree.node(g).focus.follows == crate::el::FocusFollows::Always)
        else {
            return false;
        };
        let Some(j) = self.tree.walk_present().find(|&j| {
            self.tree.node(j).focus.selected
                && self.tree.node(j).focus.follows != crate::el::FocusFollows::Never
                && self.focus_group(j) == Some(g)
                && self.can_focus(j)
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
        self.modal_scope = scope;
    }

    #[allow(clippy::too_many_arguments)]
    #[inline(never)]
    #[doc(hidden)] pub fn record_unmounted_focused(
        &mut self,
        old_nodes: &[Node],
        old_inputs: Option<(&[usize], usize)>,
        new_nodes: &[Node],
        new_inputs: &[usize],
        path_ids: &HashMap<types::NodePath, NodeId>,
        node_index: &NodeIndex,
        virtual_inputs: &HashMap<String, Box<InputSpec>>,
    ) {
        let mut check = |old: &Node| {
            if let Some(input) = old.cold.get().and_then(|c| c.rare.get()).and_then(|r| r.input.as_deref())
                && input.edit.focused
                && !any_node_at_path(path_ids, node_index, new_nodes, old.path.as_str(), |_, n| n.input.is_some())
                && !new_inputs.iter().any(|&j| {
                    new_nodes[j].cold.get().and_then(|c| c.rare.get()).and_then(|r| r.input.as_deref()).is_some_and(|i| i.edit.same_model(&input.edit))
                })
                && !virtual_inputs.values().any(|i| i.edit.same_model(&input.edit))
                && !self.unmounted_focused.iter().any(|w| input.edit.matches_history(w))
            {
                self.unmounted_focused.push(input.edit.weak_history());
            }
        };
        if let Some((inputs, present_len)) = old_inputs {
            for &i in inputs {
                check(&old_nodes[i]);
            }
            for old in &old_nodes[present_len..] {
                check(old);
            }
        } else {
            for old in old_nodes {
                check(old);
            }
        }
    }

    #[inline]
    #[doc(hidden)] pub fn was_unmounted_focused(&self, edit: &crate::edit::TextEdit) -> bool {
        self.unmounted_focused.iter().any(|w| edit.matches_history(w))
    }

    #[inline(never)]
    #[doc(hidden)] pub fn prune_unmounted_focused(
        &mut self,
        new_nodes: &[Node],
        new_inputs: &[usize],
        virtual_inputs: &HashMap<String, Box<InputSpec>>,
    ) {
        self.unmounted_focused.retain(|w| {
            w.strong_count() > 0
                && !new_inputs.iter().any(|&j| new_nodes[j].input.as_ref().is_some_and(|i| i.edit.matches_history(w)))
                && !virtual_inputs.values().any(|i| i.edit.matches_history(w))
        });
    }
}

#[cfg(any(test, feature = "test-helpers"))]
rune_core::tls::thread_local! { static FOCUS_SWAP_TOPO_REBUILDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }
#[cfg(any(test, feature = "test-helpers"))] #[doc(hidden)] pub fn count_focus_swap_topo_rebuilds<R>(f: impl FnOnce() -> R) -> (R, usize) {
    FOCUS_SWAP_TOPO_REBUILDS.with(|c| c.set(0)); (f(), FOCUS_SWAP_TOPO_REBUILDS.with(std::cell::Cell::get))
}
