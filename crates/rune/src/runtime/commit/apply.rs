//! Applying a completed measurement pass to `Scene`, growth stacks, reveals, scroll viewports,
//! live bindings and retained exits.
use super::*;

mod exits;
mod growth;
mod node;
mod pass;
mod unkeyed;

use pass::{ApplyPass, PassOutput};

/// Whether a text or field keeps its secret concealed this commit. Concealing is a security
/// boundary: old geometry must not disclose a revealed line count through a height spring, a
/// displaced sibling or a lingering scroll glide.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum SecureText {
    /// Nothing to conceal.
    Plain,
    /// A secret shown on purpose: a field the person revealed, or a revealed redacted text.
    Revealed,
    /// A concealed field (a hidden multi-line one included) or a redacted text.
    Hidden,
}

impl SecureText {
    /// What a field is doing with its secret this commit.
    fn of_input(edit: &crate::edit::TextEdit) -> Self {
        if edit.masking() == crate::edit::Masking::Shown {
            Self::Revealed
        } else if edit.is_hidden_multiline() {
            Self::Hidden
        } else {
            Self::Plain
        }
    }

    /// What a text is doing with its secret this commit.
    fn of_text(spec: &crate::el::TextSpec) -> Self {
        if !spec.redacted {
            Self::Plain
        } else if spec.cold.secure_revealed {
            Self::Revealed
        } else {
            Self::Hidden
        }
    }

    /// What a node's text or field is doing with its secret this commit.
    fn of(n: &Node) -> Self {
        if let Some(input) = &n.input {
            Self::of_input(&input.edit)
        } else if let Some(spec) = &n.text {
            Self::of_text(spec)
        } else {
            Self::Plain
        }
    }

    fn is_revealed(self) -> bool { matches!(self, Self::Revealed) }
    fn is_hidden(self) -> bool { matches!(self, Self::Hidden) }
}

/// What this commit mounts, unmounts or re-measures, and whether it lands at once.
#[derive(Clone, Copy)]
pub(super) struct Landing {
    /// The runtime's first commit.
    first: bool,
    /// A secure field conceals this commit: nothing may animate the geometry that hides it.
    concealing: bool,
    /// Layout and exits land at once (an instant commit, the first frame, or concealment).
    instant: bool,
    /// What this commit mounts or unmounts, and rows new to a growth stack, appear and go at
    /// once when no input caused it (`Tx::unprompted`); what stays keeps its motion.
    cut: bool,
}

impl Landing {
    fn of(tx: &Tx, first: bool, concealing: bool) -> Self {
        let instant = tx.commit.snaps() || first || concealing;
        Self { first, concealing, instant, cut: instant || tx.unprompted }
    }
}

impl RuntimeCore {
    /// The mutation phase cannot accept an El or an unfinished measurement pass.
    /// Returns whether `sync_modals` or `sync_follows` ran a focus-change callback that dirtied
    /// state (or latched a follow-up focus request), so `commit` can reflect it in the same frame.
    pub(in crate::runtime) fn apply(&mut self, app: &mut dyn AppDriver, measured: Measured, tx: &Tx) -> bool {
        let _apply_time = crate::frame::profile::Scope::new(crate::frame::profile::Phase::Apply);
        let Measured { kind, layout: mut taffy, mut nodes, reduced_motion, time_scale, defaults, titlebar, caret_read, window_size_read, wm_state_read, primary_pointer_read, app_drag_read, memo_flattened, memo_reused, taken_paths, above_fit_styles, .. } = measured;
        let rebound_press = self.rebound_press_path(&nodes);
        self.commit.defaults = defaults;
        if crate::tooling::interaction::active() { self.interaction_reused(&memo_reused); }
        let mut scratch = std::mem::take(&mut self.commit.apply_scratch);
        self.edit.caret_watch = caret_read;
        if let Some(read) = window_size_read { self.commit.set_window_size_read(read); }
        if let Some(read) = wm_state_read { self.host.wm_state_read = read; }
        if let Some(read) = primary_pointer_read { self.host.primary_pointer_read = read; }
        if let Some(read) = app_drag_read { self.pointer.app_drag.preview.note_view_commit(read.mask, read.drag); }
        let reduced_motion_unchanged = reduced_motion == self.reduced_motion;
        if !reduced_motion_unchanged {
            self.reduced_motion = reduced_motion;
            self.scene.set_reduced_motion(reduced_motion);
        }
        self.time_scale = time_scale;
        if tx.commit.lands() { self.motion.clear_flights(); }
        let scale = self.env.scale;
        // Culling is not a model removal. Retire offscreen scene/growth state immediately;
        // re-entering historical rows mount settled and don't replay streaming words.
        self.apply_virtual_culling(&mut scratch);
        // A path reused by a non-virtual element is no longer a virtual list; drop its stale
        // metadata before the node pass shifts child frames or skips spans against `v.before`.
        // Lists removed from `nodes` stay until their exiting node prunes.
        self.apply_virtual_windows(&mut nodes);
        let first = self.count_commit(kind);
        let mut concealed = std::mem::take(&mut scratch.concealed);
        let concealing = self.concealment_mask(&nodes, &mut concealed);
        let landing = Landing::of(tx, first, concealing);
        let Landing { instant, .. } = landing;
        if self.tracing() {
            self.commit.note_commit_kind(tx.commit.trace_name(tx.unprompted));
        }
        if tx.commit.snaps() && !first { self.commit.commit_why |= crate::runtime::CommitWhy::INSTANT; }
        // An instant change lands what it changes; motion an earlier change set going keeps on.
        let keeps_flights = tx.commit.snaps() && !tx.commit.lands() && !first && !concealing;
        self.scene.keep_flights(keeps_flights);
        let now = self.t;
        let prev_anchor = self.host.committed_resize_anchor;
        if let Some(a) = tx.cold().and_then(|c| c.resize_anchor) { self.host.resize_anchor = a; }
        let anchor = self.host.resize_anchor;
        let anchor_unchanged = anchor == prev_anchor;
        self.host.committed_resize_anchor = anchor;
        let fit_ride = if self.host.content_sizing.fits_height() && !self.host.native_overlay && self.host.page.is_none() {
            anchor.vertical_fraction()
        } else {
            0.0
        };
        let old_fit_offset = self.tree.nodes.first().map_or(0.0, |r| self.fit_anchor_offset_for(r.local.h, prev_anchor));
        let new_fit_offset = nodes.first().map_or(0.0, |r| self.fit_anchor_offset_for(r.local.h, anchor));
        let fit_shift = old_fit_offset - new_fit_offset;
        if self.host.content_sizing.fits_any() && let Some(root) = nodes.first() { self.fit_window((root.local.w, root.local.h), tx, first); }
        let mut held = std::mem::take(&mut scratch.held);
        let holds = self.motion.landing_holds(&nodes, &self.tree.nodes, self.paint.seen(), &self.scene, !instant && !tx.relayout && !tx.window_step, self.reduced_motion, &mut held);

        // What drew nothing last frame has no exit to show (`unseen_presence.rs`).
        let any_gone = self.tree.nodes.iter().any(|o| !self.tree.node_index.contains_key(&o.id));
        let any_replaced = self.commit.virtuals.values().any(crate::el::virtual_list::VirtualList::replaced_view);
        let drew_nothing = if any_gone || any_replaced { self.drew_nothing() } else { Vec::new() };
        let unseen_ids: HashSet<NodeId> = if self.commit.virtuals.is_empty() || drew_nothing.is_empty() { HashSet::default() } else {
            self.tree.nodes.iter().zip(&drew_nothing).filter(|&(_, &u)| u).map(|(n, _)| n.id).collect()
        };

        let mut live_by_id = HashMap::default();
        let mut exit_parents = HashSet::default();
        // Growth stacks: rows of a stack that existed before grow; a new stack mounts settled.
        if let Some(start) = nodes.iter().position(|n| n.cold.get().is_some_and(|nd| nd.growth.is_some())) {
            let mut rows = growth::GrowthPass {
                landing,
                held: &held[..],
                unseen_ids: &unseen_ids,
                live_by_id: &mut live_by_id,
                exit_parents: &mut exit_parents,
                now,
                scale,
            };
            for c in start..nodes.len() {
                if nodes[c].cold.get().is_none_or(|nd| nd.growth.is_none()) { continue }
                self.apply_growth_stack(c, &nodes, &taffy, tx, &mut scratch, &mut rows);
            }
        }

        // Put nodes on their subtree's clock before this commit animates them.
        let time_scaled = self.motion.time_scaled() || nodes.iter().any(|n| n.time_scale != 1.0);
        let mut time_scales = std::mem::take(&mut scratch.time_scales);
        time_scales.clear();
        if time_scaled { self.motion.sync_time_scales(&mut self.scene, &nodes, &mut time_scales, false); }

        let can_skip_apply = !first && !tx.commit.lands() && !concealing && reduced_motion_unchanged && anchor_unchanged && !self.scene.tracing();
        let mut skip_spans = std::mem::take(&mut self.commit.memo.skip_scratch);
        self.commit.clean_apply_spans(&self.tree, &self.scene, &self.motion, &nodes, &memo_reused, can_skip_apply && fit_ride == 0.0, |i| self.reorder_jump(&nodes, i), &mut skip_spans);
        let unseen = self.unseen_before_and_after(&nodes, &skip_spans, &mut scratch.unseen);
        let mut unkeyed_snap = std::mem::take(&mut scratch.unkeyed_snap);
        unkeyed_snap.clear();
        if !first && !matches!(kind, relayout::CommitKind::Relayout) {
            let old_present_len = self.commit.memo.present_len.min(self.tree.nodes.len());
            unkeyed::check_unkeyed_shifts(
                &self.tree.nodes[..old_present_len], &nodes, &self.tree.node_index, &taffy,
                &mut self.commit.key_warnings, &mut scratch.old_unkeyed, &mut scratch.new_unkeyed,
                &mut unkeyed_snap,
            );
        }
        // `El::matched` elements of this tree: (id, index, newly mounted).
        let mut arrivals = std::mem::take(&mut scratch.arrivals);
        arrivals.clear();
        let mut mounted = std::mem::take(&mut scratch.mounted);
        mounted.clear();
        // A flight this commit would re-aim that has as good as landed lands instead and rides
        // its parent, rather than set off again on a path that doesn't.
        let flight_landings = if self.motion.flying.is_empty() { Vec::new() } else { self.motion.landing_flights(&self.scene, self.env.scale) };
        // Nodes this commit slid from where they were drawn, or under an ancestor that slid.
        let mut slid = std::mem::take(&mut scratch.slid);
        slid.clear();
        // How far the top of each node's contents moved down in its growth row (drawn less new).
        let mut top_moved = std::mem::take(&mut scratch.top_moved);
        top_moved.clear();
        let has_virtuals = !self.commit.virtuals.is_empty();
        // Bottom/centre-anchored fitted window: children ride their parent's anchored vertical
        // edge recursively so content whose distance to the anchored edge is unchanged stays still.
        let mut rides_y = std::mem::take(&mut scratch.rides_y);
        rides_y.clear();
        let mut parent_dh = std::mem::take(&mut scratch.parent_dh);
        parent_dh.clear();
        if fit_ride != 0.0 && nodes.len() > 1 {
            rides_y.resize(nodes.len(), false);
            for idx in 1..nodes.len() {
                let Some(p) = nodes[idx].parent else { continue };
                if (p == 0 || rides_y[p])
                    && nodes[p].growth.is_none()
                    && (!has_virtuals || !self.commit.virtuals.contains_key(&nodes[p].path))
                    && nodes[idx].in_row != RowLayout::Snaps
                    && nodes[idx].above.is_none()
                {
                    rides_y[idx] = true;
                }
            }
        }
        if fit_ride != 0.0 || !anchor_unchanged {
            for (idx, node) in nodes.iter().enumerate().skip(1) {
                let id = node.id;
                if self.scene.contains(id) {
                    let factor = if rides_y.get(idx).copied().unwrap_or(false) { fit_ride } else { 0.0 };
                    self.scene.set_ride_vertical(id, factor);
                }
            }
        }
        if !first && fit_shift != 0.0 && let Some(root) = nodes.first() && self.scene.contains(root.id) && !self.is_exiting(root.id) {
            self.scene.translate_root_y(root.id, fit_shift);
        }

        let output = {
            let mut pass = ApplyPass {
                rt: &mut *self,
                tx,
                landing,
                nodes: &mut nodes[..],
                now,
                time_scaled,
                unseen,
                unseen_ids,
                skip_spans: &skip_spans[..],
                live_by_id,
                exit_parents,
                flight_landings,
                rides_y,
                parent_dh,
                held,
                holds,
                can_skip_apply,
                unkeyed_snap,
                arrivals,
                mounted,
                slid,
                top_moved,
                has_virtuals,
                fit_ride,
                anchor_unchanged,
                keeps_flights,
                landed: false,
                live_row: None,
            };
            pass.drive_nodes();
            pass.into_parts()
        };
        let PassOutput { landed, mut arrivals, mounted, slid, top_moved, rides_y, parent_dh, held, unseen, unkeyed_snap, exit_parents } = output;

        if !arrivals.is_empty() || self.motion.has_matched() {
            let old_root_dy = if self.host.page.is_some() { -self.page_offset() } else { old_fit_offset };
            self.motion.match_elements(&self.tree, &self.paint, &mut self.scene, &mut self.commit, &nodes, &arrivals, tx, instant, self.reduced_motion, old_root_dy);
        }
        arrivals.clear();
        if self.motion.launches().pending() {
            let tracing = self.tracing();
            self.motion.launch_elements(&self.tree, &self.paint, &mut self.scene, &nodes, tx, instant, now, self.env.scale, self.reduced_motion, tracing);
        }

        // Scroll viewports: a new sticky viewport opens at the end.
        self.apply_scroll_viewports(&nodes, &concealed, tx);

        // Removed nodes stay mounted in `Scene` until their exit transition settles at opacity 0.
        let present_len = nodes.len();
        let mut old_nodes = std::mem::take(&mut self.tree.nodes);
        self.tree.nodes_changed();
        exits::carry_live_bindings(&self.tree.node_index, &mut self.scene, &mut nodes, &old_nodes, tx);
        if !any_gone {
            old_nodes = apply_scratch::clear_old_nodes(old_nodes, &memo_reused, &mut scratch.moved_spans);
        } else {
            let mut pruned = Vec::new();
            exits::retire_removed_nodes(
                exits::Retirement {
                    node_index: &mut self.tree.node_index,
                    scene: &mut self.scene,
                    taffy: &taffy,
                    virtuals: &self.commit.virtuals,
                    flying: &self.motion.flying,
                    text: &mut self.text,
                    scale: self.env.scale,
                    reduced_motion: self.reduced_motion,
                    present_len,
                    tx,
                    instant,
                    exit_parents: &exit_parents,
                },
                &mut nodes,
                &mut old_nodes,
                &drew_nothing,
                &mut scratch,
                &mut pruned,
            );
            for old in &pruned { self.hover_pruned(old); }
        }
        self.tree.spare_nodes = old_nodes;

        if time_scaled {
            // Exits keep following their present ancestors' scale, so one under a frozen subtree
            // finishes once it resumes.
            self.motion.sync_time_scales(&mut self.scene, &nodes, &mut time_scales, true);
            self.motion.set_time_scaled(time_scales.iter().any(|&k| k != 1.0));
        }
        scratch.concealed = concealed;
        scratch.time_scales = time_scales;
        scratch.arrivals = arrivals;
        scratch.mounted = mounted;
        scratch.slid = slid;
        scratch.top_moved = top_moved;
        scratch.rides_y = rides_y;
        scratch.parent_dh = parent_dh;
        scratch.held = held;
        scratch.unkeyed_snap = unkeyed_snap;
        scratch.unseen.unseen = unseen;
        self.commit.apply_scratch = scratch;
        self.tree.nodes = nodes;
        self.commit.memo.commit_flattened(&self.tree.nodes, present_len, memo_flattened, memo_reused, taken_paths);
        skip_spans.clear();
        self.commit.memo.skip_scratch = skip_spans;
        self.find_app_root();
        self.commit.commit_gen = self.commit.commit_gen.wrapping_add(1);
        let any_loop = self.prune_detached_tables(true);
        if self.tree.nodes.len() > present_len || !self.motion.flying.is_empty() || landed || self.tree.has_sticky || self.tree.has_raise || self.tree.has_paint_order || self.tree.has_above { self.update_layer_paint_order(); }
        else { self.paint.clear_layer_paint_order(); }
        self.tree.built = false;
        self.subscribe_live();
        if let Some(path) = rebound_press { self.pointer.rebind_press_path(&path); }
        let modal_cb = self.sync_modals(app);
        self.sync_held_drag();
        let follows_cb = self.sync_follows(app);
        self.motion.sync_loops(&self.tree.nodes, &self.scene, self.t, self.clock, self.time_scale, time_scaled, any_loop, tx.commit.lands() || self.reduced_motion);
        taffy.compact_if_sparse(|me, slot| self.tree.nodes[me as usize].taffy = slot);
        self.commit.layout = taffy;
        self.commit.reuse.built(self.env.scale, self.cx_window_size(), self.paint.srgb_blend(), above_fit_styles);
        self.text.end_commit();
        self.commit.text_epoch = self.text.text_epoch();
        self.commit.dirty = false;
        self.commit.relayout = false;
        self.clear_a11y_activation_build();
        self.tree.aspect_snap.clear();
        self.commit.viewport_stepped = false;
        self.commit.clear_settle();
        // After the commit: a new height changes the insets, which the next frame's view reads.
        self.set_titlebar(titlebar);
        modal_cb || follows_cb || self.kbd.focus_request.is_some()
    }

    /// Retires scene and growth state for rows culled offscreen. Re-entering rows mount settled,
    /// so a culled row does not replay streaming words when it scrolls back.
    fn apply_virtual_culling(&mut self, scratch: &mut apply_scratch::ApplyScratch) {
        if self.commit.virtual_culled.is_empty() { return; }
        scratch.culled.clear();
        scratch.culled.resize(self.tree.nodes.len(), false);
        for (i, n) in self.tree.nodes.iter().enumerate() {
            if self.commit.virtual_culled.contains(&n.path) || n.parent.is_some_and(|p| scratch.culled[p]) {
                scratch.culled[i] = true;
                self.scene.unmount(n.id);
                self.motion.grows.remove(&n.id);
            }
        }
        for path in &self.commit.virtual_culled {
            if let Some(id) = self.tree.path_ids.get(path) {
                self.scene.unmount(*id);
                self.motion.grows.remove(id);
            }
        }
    }

    /// Drops virtual-list metadata a reused path no longer backs, republishes what each list
    /// shows, and passes a remounting row's `virtual_mount` down its subtree.
    fn apply_virtual_windows(&mut self, nodes: &mut [Node]) {
        if !self.commit.virtuals.is_empty() {
            let Self { commit, tree, .. } = self;
            commit.virtuals.retain(|path, _| {
                !tree.path_ids.get(path)
                    .and_then(|id| tree.node_index.get(id))
                    .and_then(|&i| nodes.get(i))
                    .is_some_and(|n| !n.virtual_list)
            });
        }
        for v in self.commit.virtuals.values_mut() {
            v.commit_mounted();
        }
        self.commit.virtual_items.commit_staged();
        // A row scrolled into view mounts settled with its subtree. Content added later under a
        // row already on screen is a live change and keeps its own entrance.
        // Parents precede children, so a remounting row passes its flag down its whole subtree.
        for i in 0..nodes.len() {
            if let Some(p) = nodes[i].parent {
                nodes[i].virtual_mount |= nodes[p].virtual_mount && !self.scene.contains(nodes[p].id);
            }
        }
    }

    /// Counts this commit and its kind, and answers whether it is the runtime's first.
    fn count_commit(&mut self, kind: relayout::CommitKind) -> bool {
        let first = self.commit.commits == 0;
        // The first frame's own reads, for the next launch's first view (`layout_seed`).
        if first { self.commit.layout_first = self.layout_seed(); }
        self.commit.commits += 1;
        if first || self.commit.watch.cause != CommitWhy::VIRTUAL {
            self.commit.non_virtual_commits += 1;
        }
        self.stats.commits = self.commit.commits;
        match kind {
            relayout::CommitKind::Rebuild => self.stats.rebuilds += 1,
            relayout::CommitKind::Relayout => self.stats.relayouts += 1,
            relayout::CommitKind::Remount => self.stats.remounts += 1,
        }
        first
    }

    /// Marks the nodes a concealed secret hides under, and their ancestors, answering whether
    /// this commit conceals anything. A revealed field that hid this commit is the only way a
    /// secret's old geometry can still be on screen.
    fn concealment_mask(&self, nodes: &[Node], concealed: &mut Vec<bool>) -> bool {
        concealed.clear();
        let revealed: HashSet<_> = self.tree.nodes.iter()
            .filter(|n| SecureText::of(*n).is_revealed())
            .map(|n| n.id).collect();
        if revealed.is_empty() { return false; }
        concealed.resize(nodes.len(), false);
        for (i, n) in nodes.iter().enumerate() {
            if SecureText::of(n).is_hidden() && revealed.contains(&n.id) {
                concealed[i] = true;
            }
        }
        mark_ancestors(nodes, concealed);
        concealed.iter().any(|&hidden| hidden)
    }

    /// Opens a new sticky viewport at the end, conceals a hidden secret outright, and lands
    /// slack for a window resize or an instant change.
    fn apply_scroll_viewports(&mut self, nodes: &[Node], concealed: &[bool], tx: &Tx) {
        for (i, n) in nodes.iter().enumerate() {
            let Some(sp) = n.cold.get().and_then(|c| c.scroll) else { continue };
            let e = self.scroll.scrolls.entry(n.id).or_insert(ScrollState { mode: if sp.stick_bottom { ScrollMode::following() } else { ScrollMode::rest() }, ..ScrollState::default() });
            e.x.flow = n.flow;
            if concealed.get(i).copied().unwrap_or(false) {
                e.offset = 0.0;
                e.halt();
                e.max = 0.0;
                e.held = false;
                e.still();
                let _ = e.snap_phase.step(SnapEvent::Concealed);
                e.slack = scroll_bottom::Slack::landed(self.viewport);
                e.x = AxisScroll::default();
            }
            if tx.commit.pins_bottom() && sp.stick_bottom {
                e.pin();
            }
            let instant_slack = n.instant_changes || nodes[i + 1..].iter()
                .take_while(|m| m.parent >= Some(i))
                .find(|m| m.parent == Some(i) && m.cold.get().is_some_and(|c| c.growth.is_some()))
                .is_some_and(|m| m.instant_changes);
            // A window resize, a settle or an instant change lands the slack: the rows go
            // straight to the bottom, not on a glide a moment later.
            if tx.commit.lands() || tx.commit == Commit::Instant || instant_slack || e.slack.window != self.viewport { e.slack = scroll_bottom::Slack::landed(self.viewport); }
            if tx.follow_edge && sp.stick_bottom && !tx.commit.snaps() && !instant_slack { e.slack.follow = true; }
        }
    }

    /// Sets `prop` to `to` when `quiet`, or animates it from `identity` when its target changed.
    #[allow(clippy::too_many_arguments)]
    fn snap_or_animate<T: rune_motion::Animatable + PartialEq>(
        &mut self, id: NodeId, prop: Prop<T>, to: T, quiet: bool, identity: T, motion: Option<Anim>, spring: Spring,
    ) {
        if quiet {
            self.scene.set(id, prop, to);
        } else if self.scene.store().target(id, prop) != Some(to) {
            if !self.scene.store().has(id, prop) { self.scene.set(id, prop, identity); }
            self.scene.animate(id, prop, to, motion.unwrap_or_else(|| spring.into()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Authored text as the commit sees it.
    fn text_spec() -> crate::el::TextSpec {
        crate::text("secret").text.as_deref().cloned().expect("a text")
    }

    #[test]
    fn a_redacted_text_tells_plain_revealed_and_hidden_apart() {
        let mut spec = text_spec();
        assert_eq!(SecureText::of_text(&spec), SecureText::Plain, "an ordinary text conceals nothing");
        spec.redacted = true;
        assert_eq!(SecureText::of_text(&spec), SecureText::Hidden, "a redacted text starts concealed");
        spec.cold.secure_revealed = true;
        assert_eq!(SecureText::of_text(&spec), SecureText::Revealed, "revealed is the one that may not animate old geometry");
        assert!(SecureText::of_text(&spec).is_revealed() && !SecureText::of_text(&spec).is_hidden());
    }
}
