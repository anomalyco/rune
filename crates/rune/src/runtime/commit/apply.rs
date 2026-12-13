//! Applying a completed measurement pass to `Scene`, growth stacks, reveals, scroll viewports,
//! live bindings and retained exits.
use super::*;

mod exits;
mod finalize;
mod growth;
pub(in crate::runtime::commit) use growth::{resolve_margin_len, resolve_stack_margins};
mod keep_epoch;
pub(in crate::runtime) mod scan;
mod unkeyed;

#[inline]
fn is_revealed_node(n: &Node) -> bool {
    n.input.as_ref().is_some_and(|input| input.edit.masking() == crate::edit::Masking::Shown)
        || (n.input.is_none() && n.text().is_some_and(|t| t.redacted && t.cold.secure_revealed))
}

impl RuntimeCore {
    /// The mutation phase cannot accept an El or an unfinished measurement pass.
    /// Returns whether `sync_modals` or `sync_follows` ran a focus-change callback that dirtied
    /// state (or latched a follow-up focus request), so `commit` can reflect it in the same frame.
    pub(in crate::runtime) fn apply(&mut self, app: &mut dyn AppDriver, measured: Measured, tx: &Tx) -> bool {
        let _apply_time = crate::frame::profile::Scope::new(crate::frame::profile::Phase::Apply);
        let Measured { kind, layout: taffy, mut nodes, reduced_motion, time_scale, defaults, titlebar, caret_read, window_size_read, wm_state_read, primary_pointer_read, edr_headroom_read, shader_status_reads, network_status_read, clock_generation_read, view_wall_wake, app_drag_read, memo_flattened, memo_reused, above_fit_styles, root_authored_height, retained_rebuilt, retained_region_reads, #[cfg(debug_assertions)] retained_snapshots, .. } = measured;
        let rebound_press = self.rebound_press_path(&nodes);
        let unfroze_ids = std::mem::take(&mut self.edit.selectable.unfroze_ids);
        self.commit.defaults = defaults;
        if crate::tooling::interaction::active() { self.interaction_reused(&memo_reused); }
        let mut scratch = std::mem::take(&mut self.commit.apply_scratch);
        self.edit.caret_watch = caret_read;
        if let Some(read) = window_size_read { self.commit.set_window_size_read(read); }
        if let Some(read) = wm_state_read { self.host.wm_state_read = read; }
        if let Some(read) = primary_pointer_read { self.host.primary_pointer_read = read; }
        if let Some(read) = edr_headroom_read { self.host.edr_headroom_read = read; }
        if let Some(reads) = shader_status_reads { self.host.shader_status_reads = reads; }
        if let Some(read) = network_status_read { self.host.network_status_read = read; }
        if let Some(read) = clock_generation_read { self.host.clock_generation_read = read; }
        if let Some(wake) = view_wall_wake { self.host.base_view_wall_wake = wake; }
        if let Some(read) = app_drag_read { self.pointer.app_drag.preview.note_view_commit(read.mask, read.drag); }
        let reduced_motion_unchanged = reduced_motion == self.reduced_motion && self.scene.store().reduced_motion() == reduced_motion;
        if !reduced_motion_unchanged {
            self.reduced_motion = reduced_motion;
            self.scene.set_reduced_motion(reduced_motion);
        }
        self.time_scale = time_scale;
        if tx.commit.lands() { self.motion.clear_flights(); }
        if tx.commit.lands() || self.reduced_motion { self.motion.launches_mut().clear_recent_sources(); }
        let (scale, tracing) = (self.env.scale, self.tracing());
        // Culling is not a model removal. Retire offscreen scene/growth state immediately;
        // re-entering historical rows mount settled and don't replay streaming words.
        let culled_any = !self.commit.virtual_culled.is_empty();
        if culled_any {
            scan::retire_virtual_culled(
                &self.commit.virtual_culled, &self.tree.nodes, &self.tree.path_ids,
                &mut self.scene, &mut self.motion.grows, &mut scratch.culled, tracing.then_some(&mut self.motion.landed),
            );
        }
        // A path reused by a non-virtual element is no longer a virtual list; drop its stale
        // metadata before `apply` shifts child frames or skips spans against `v.before`.
        // Lists removed from `nodes` stay until their exiting node prunes.
        if !self.commit.virtuals.is_empty() {
            let Self { commit, tree, .. } = self;
            commit.virtuals.retain(|path, _| {
                !tree.path_ids.get(path.as_str())
                    .and_then(|id| tree.node_index.get(id))
                    .and_then(|&i| nodes.get(i))
                    .is_some_and(|n| !n.virtual_list())
            });
        }
        for v in self.commit.virtuals.values_mut() {
            v.commit_mounted();
        }
        let committed_items = self.commit.virtual_items.commit_staged();
        if kind == relayout::CommitKind::Retained && committed_items {
            self.commit.virtual_items.reset_fill();
        }
        // A row scrolled into view mounts settled with its subtree. Content added later under a
        // row already on screen is a live change and keeps its own entrance.
        // Parents precede children, so a remounting row passes its flag down its whole subtree.
        let old_present_len = self.commit.memo.present_len.min(self.tree.nodes.len());
        let prev_summary_valid = scratch.prev_summary.is_ready_for_apply(
            self.tree.nodes_gen(),
            old_present_len,
            self.tree.nodes.len(),
            self.tree.nodes.as_ptr() as usize,
        );
        let mut next_summary = std::mem::take(&mut scratch.next_summary);
        scan::scan_new_tree(
            &mut nodes,
            &self.scene,
            &memo_reused,
            prev_summary_valid.then_some(&scratch.prev_summary),
            !self.commit.virtuals.is_empty(),
            &mut next_summary,
        );
        let next_has_revealed = !next_summary.revealed.is_empty();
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
            relayout::CommitKind::Remount | relayout::CommitKind::Retained => self.stats.remounts += 1,
        }
        // Concealing is a security boundary: old geometry must not disclose the revealed
        // line count through a height spring, displaced siblings, or a lingering scroll glide.
        let mut concealed = apply_scratch::take_cleared(&mut scratch.concealed);
        let concealing = scan::detect_concealing(scratch.has_revealed, kind, &self.tree.nodes, &nodes, &mut concealed);
        let instant = tx.commit.snaps() || first || concealing;
        // What this commit mounts or unmounts, and rows new to a growth stack, appear and go at
        // once when no input caused it (`Tx::unprompted`); what stays keeps its motion.
        let cut = instant || tx.unprompted;
        if tracing { self.commit.note_commit_kind(tx.commit.trace_name(tx.unprompted)); }
        if tx.commit.snaps() && !first { self.commit.commit_why |= crate::runtime::CommitWhy::INSTANT; }
        if self.commit.watch.cause == 0 || (tx.commit.snaps() && tx.commit != Commit::Unprompted && !first) { self.commit.note_a11y_commit_why(crate::runtime::CommitWhy::INSTANT); }
        // An instant change lands what it changes; motion an earlier change set going keeps on.
        let keeps_flights = tx.commit.snaps() && !tx.commit.lands() && !first && !concealing;
        self.scene.keep_flights(keeps_flights);
        let now = self.t;
        let prev_anchor = self.host.committed_resize_anchor;
        if let Some(a) = tx.cold().and_then(|c| c.resize_anchor) { self.host.resize_anchor = a; }
        let anchor = self.host.resize_anchor;
        let anchor_unchanged = anchor == prev_anchor;
        self.host.committed_resize_anchor = anchor;
        let fit_ride = if self.host.content_sizing.fits_height() && !self.host.native_overlay && self.host.page.is_none() { anchor.vertical_fraction() } else { 0.0 };
        let old_fit_offset = self.tree.nodes.first().map_or(0.0, |r| self.fit_anchor_offset_for(r.local.h, prev_anchor));
        let new_fit_offset = nodes.first().map_or(0.0, |r| self.fit_anchor_offset_for(r.local.h, anchor));
        let fit_shift = old_fit_offset - new_fit_offset;
        if self.host.content_sizing.fits_any() && let Some(root) = nodes.first() { self.fit_window((root.local.w, root.local.h), tx, first); }
        scratch.old_finder.reset();
        let mut held = std::mem::take(&mut scratch.held);
        let animated_holds = !instant && !tx.relayout && !tx.window_step;
        let holds = if scan::any_landing_hold_changing(&nodes, &self.scene, &next_summary, animated_holds, self.reduced_motion) {
            self.motion.landing_holds(&nodes, &self.tree.nodes, self.paint.seen(), &self.scene, animated_holds, self.reduced_motion, &mut held, &mut scratch.old_finder)
        } else { held.clear(); Vec::new() };

        // What drew nothing last frame has no exit to show (`unseen_presence.rs`).
        let any_gone = memo_reuse::any_outside_old_spans(
            self.tree.nodes.len(), nodes.len(), &memo_reused, false, &mut scratch.moved_spans,
            |oi| !self.tree.node_index.contains_key(&self.tree.nodes[oi].id),
        );
        let any_replaced = self.commit.virtuals.values().any(crate::el::virtual_list::VirtualList::replaced_view);
        let mut drew_nothing = apply_scratch::take_cleared(&mut scratch.drew_nothing);
        if any_gone || any_replaced { self.drew_nothing_into(&mut drew_nothing); }
        let mut unseen_ids = std::mem::take(&mut scratch.unseen_ids);
        unseen_ids.clear();
        if !self.commit.virtuals.is_empty() && !drew_nothing.is_empty() {
            unseen_ids.extend(self.tree.nodes.iter().zip(&drew_nothing).filter(|&(_, &u)| u).map(|(n, _)| n.id));
        }

        let (mut live_by_id, mut exit_parents) = (std::mem::take(&mut scratch.live_by_id), std::mem::take(&mut scratch.exit_parents));
        debug_assert!(live_by_id.is_empty() && exit_parents.is_empty());
        // Growth stacks: rows of a stack that existed before grow; a new stack mounts settled.
        if !next_summary.growth.is_empty() {
            self.apply_growth_stacks(
                &next_summary.growth, &nodes, &taffy, tx, &mut scratch, &held, &unseen_ids,
                first, concealing, instant, cut, now, scale, &mut live_by_id, &mut exit_parents,
            );
        }

        // Put nodes on their subtree's clock before this commit animates them.
        let time_scaled = self.motion.time_scaled() || !next_summary.time_scale.is_empty();
        let mut time_scales = apply_scratch::take_cleared(&mut scratch.time_scales);
        if time_scaled { self.motion.sync_time_scales(&mut self.scene, &nodes, &mut time_scales, false); }

        // Settling commits (`Commit::Settle`, `SettleKeepScroll`, `SettleAnimated`) are no-ops on
        // resting, `Present`, non-entering nodes with unchanged geometry and visuals;
        // `clean_apply_spans_with_summary` and `unchanged_node_resting` exclude entering,
        // animating, fading, flying, looping and `ride_trailing` nodes so those still land.
        let can_skip_apply = !first && !concealing && reduced_motion_unchanged && anchor_unchanged && !self.scene.tracing();
        if !scratch.entering_ids.is_empty() {
            scratch.entering_ids.retain(|&id| matches!(self.scene.phase(id), Some(p) if p != PresencePhase::Present));
        }
        // Every node in `0..old_present_len` was inserted by the previous `apply`, and matching
        // `last_apply_scene_gen` proves no presence-mutating `Scene` call (including external
        // mutations through `Runtime::scene`) occurred since then.
        let assume_old_present = prev_summary_valid
            && !culled_any
            && self.scene.exiting().is_empty()
            && scratch.last_apply_scene_gen == Some(self.scene.mutation_gen());
        let mut skip_spans = std::mem::take(&mut self.commit.memo.skip_scratch);
        self.commit.clean_apply_spans_with_summary(
            &self.tree, &self.scene, &self.motion, &live_by_id, Some(&next_summary), &scratch.entering_ids, assume_old_present, old_present_len,
            &nodes, &memo_reused, can_skip_apply && fit_ride == 0.0, |i| self.reorder_jump(&nodes, i), &mut skip_spans,
        );
        let unseen_needed = tracing || !instant || !live_by_id.is_empty() || !next_summary.instant_animated.is_empty()
            || (!next_summary.reveal_text.is_empty() && !first && !concealing && (matches!(tx.commit, Commit::Unprompted) || (keeps_flights && !self.motion.reveals_is_empty())))
            || (matches!(tx.commit, Commit::Unprompted) && !first && !concealing && !next_summary.growth.is_empty() && !self.motion.grows.is_empty());
        let unseen = self.unseen_before_and_after(&nodes, &skip_spans, unseen_needed, &mut scratch.unseen, &mut scratch.old_finder);
        let mut unkeyed_snap = apply_scratch::take_cleared(&mut scratch.unkeyed_snap);
        if !first && !matches!(kind, relayout::CommitKind::Relayout) {
            unkeyed::check_unkeyed_shifts_into(
                &self.tree.nodes[..old_present_len], &nodes, &memo_reused, &self.tree.node_index, &taffy,
                &mut self.commit.key_diagnostics.warnings, &mut scratch.old_unkeyed, &mut scratch.new_unkeyed,
                &mut scratch.unkeyed_touched, &mut unkeyed_snap,
            );
        }
        // `El::matched` elements of this tree: (id, index, newly mounted).
        let mut arrivals = apply_scratch::take_cleared(&mut scratch.arrivals);
        let mut mounted = apply_scratch::take_cleared(&mut scratch.mounted);
        // A flight this commit would re-aim that has as good as landed lands instead and rides
        // its parent, rather than set off again on a path that doesn't.
        let landing = if self.motion.flying.is_empty() { Vec::new() } else { self.motion.landing_flights(&self.scene, self.env.scale) };
        let mut landed = false;
        // Nodes this commit slid from where they were drawn, or under an ancestor that slid.
        let mut slid = apply_scratch::take_cleared(&mut scratch.slid);
        // How far the top of each node's contents moved down in its growth row (drawn less new).
        let mut top_moved = apply_scratch::take_cleared(&mut scratch.top_moved);
        let has_virtuals = !self.commit.virtuals.is_empty();
        // Bottom/centre-anchored fitted window: children ride their parent's anchored vertical
        // edge recursively so content whose distance to the anchored edge is unchanged stays still.
        let mut rides_y = apply_scratch::take_cleared(&mut scratch.rides_y);
        let mut parent_dh = apply_scratch::take_cleared(&mut scratch.parent_dh);
        scan::sync_fit_ride(&nodes, &self.commit.virtuals, &mut self.scene, fit_ride, fit_shift, anchor_unchanged, first, &mut rides_y);
        let mut parent_slots = apply_scratch::take_cleared(&mut scratch.parent_slots);
        let last = &mut scratch.old_finder;
        last.rewind();
        let mut skip_cursor = 0usize;
        // A crossing carries its paint and exits; a resizing row carries its inset. Its
        // stationary neighbour only rounds a changed corner, not its opacity or contents.
        let mut live_row = None;
        let mut i = 0usize;
        while i < nodes.len() {
            while skip_cursor < skip_spans.len() && skip_spans[skip_cursor].new_start + skip_spans[skip_cursor].len <= i {
                skip_cursor += 1;
            }
            if let Some(span) = skip_spans.get(skip_cursor).filter(|s| s.new_start == i) {
                scan::sync_scale_tracks_for_span(
                    &self.tree.nodes, &mut nodes, span, prev_summary_valid.then_some(&scratch.prev_summary),
                    &mut next_summary.scale_track,
                );
                last.advance(span.old_start + span.len);
                i += span.len;
                continue;
            }
            let cur_i = i;
            i += 1;
            let i = cur_i;
            if live_row.is_some_and(|(root, _)| nodes[i].parent().is_none_or(|p| p < root)) { live_row = None; }
            let id = nodes[i].id;
            let mut scene_rect = nodes[i].local;
            let parent_virtual = if has_virtuals {
                nodes[i]
                    .parent()
                    .filter(|&p| nodes[p].virtual_list())
                    .and_then(|p| self.commit.virtuals.get(nodes[p].path.as_str()))
            } else {
                None
            };
            let (has_parent_virtual, parent_uses_growth) = (parent_virtual.is_some(), parent_virtual.is_none_or(crate::el::virtual_list::VirtualList::uses_growth_rows));
            if let Some(v) = parent_virtual && v.uses_growth_rows() { scene_rect.y = v.scene_y(scene_rect.y); }
            if !live_by_id.is_empty() && let Some(&row) = live_by_id.get(&id) { live_row = Some((i, row)); }
            let shift = live_row.and_then(|(_, row)| row.shift);
            let riding = live_row.is_some_and(|(_, row)| row.ink && row.shift.is_some()) && !nodes[i].instant_changes();
            // An inked live row carries its contents' exits whether it moves or only changes in
            // place (a Pending label leaving a row a new neighbour joins); geometry alone lands them.
            if live_row.is_some_and(|(_, row)| row.ink) && !nodes[i].instant_changes() && nodes[i].vis.child_exit.is_some() { exit_parents.insert(id); }
            let old = last.find(&self.tree.nodes, id);
            if can_skip_apply
                && slid.is_empty()
                && top_moved.is_empty()
                && paint_tracks::unchanged_node_resting(&self.tree, &self.scene, &self.motion, &nodes, i, old, scene_rect, parent_virtual, || self.reorder_jump(&nodes, i))
            {
                continue;
            }
            let is_virtual = has_virtuals
                && nodes[i].virtual_list()
                && self.commit.virtuals.contains_key(nodes[i].path.as_str());
            let parent_id = nodes[i].parent().map(|p| nodes[p].id);
            let node_motion = self.tree.tables.node_motion(&nodes[i]);
            let (spring_l, anim_l) = tx.motion.map_or_else(
                || (node_motion, node_motion.into()),
                |m| (m.spring(), m.anim()),
            );
            let spring_c = tx.color_motion.unwrap_or(node_motion);
            // Text leads its background so theme crossfades never dip through zero contrast; a
            // colour change asked to land at once lands at once on text too.
            let spring_tc = if spring_c == Spring::NONE { spring_c } else { Spring::new((spring_c.duration * 0.5).max(0.1), spring_c.bounce) };
            let in_growth = nodes[i].parent().is_some_and(|p| nodes[p].growth.is_some());
            let row_like = nodes[i].in_row() == RowLayout::Snaps || in_growth || has_parent_virtual;
            // An `El::instant_changes` element lands its changes, and those of what it holds;
            // its own entrance and exit, and colours, stay with the commit, as do the entrances of
            // an `El::animated_changes` subtree inside it. `El::enter_in_instant` lets a new
            // element's entrance play during a `Tx::instant` commit while layout and exits still
            // snap, and first frames, `Tx::settle`, concealing and unprompted commits still land
            // (except a row actively growing into a live tail).
            let live_growing = in_growth && self.motion.grows.get(&id).is_some_and(|g| g.moving());
            let cut_for_enter = if nodes[i].enter_in_instant { first || concealing || tx.commit.lands() || (tx.unprompted && !live_growing) }
                else if live_growing { first || concealing || (tx.commit.snaps() && tx.commit != Commit::Unprompted) } else { cut };
            let hidden_snap = nodes[i].hidden() || old.is_some_and(|o| self.tree.nodes[o].hidden());
            let instant_child_enter = nodes[i].parent().is_some_and(|p| nodes[p].instant_changes()) && nodes[i].instant_changes();
            let enters_at_once = cut_for_enter || hidden_snap || instant_child_enter;
            let can_reflow = !tx.commit.lands() && !first && !concealing && !hidden_snap && !self.reduced_motion && !nodes[i].instant_changes();
            let reflow = nodes[i].vis.reflow_motion && can_reflow;
            let turn = nodes[i].vis.reflow_turn.as_deref().filter(|axes| {
                reflow && old.and_then(|o| self.tree.nodes[o].vis.reflow_turn.as_deref()).is_some_and(|prev| prev != *axes)
            }).copied();
            let lands = instant || nodes[i].instant_changes() || hidden_snap;
            let layout_instant = lands || row_like || tx.relayout || is_virtual
                || (!self.tree.aspect_snap.is_empty() && self.tree.aspect_snap.contains(&id));

            let existing_slot = self.scene.slot_of(id);
            let was_present = existing_slot.is_some();
            let was_exiting = was_present && self.is_exiting(id);
            let keep_flight = keeps_flights && was_present && !was_exiting && !hidden_snap && !self.reduced_motion;
            if was_present && !was_exiting && !enters_at_once && !unseen_ids.is_empty() {
                self.reenter_unseen_row(&nodes, i, &unseen_ids);
                if self.scene.phase(id) != Some(PresencePhase::Present) { scratch.entering_ids.insert(id); }
            }
            if !nodes[i].hidden() && let Some((key, _)) = &nodes[i].matched {
                arrivals.push((key.clone(), i, !was_present || was_exiting));
            }
            if !was_present || was_exiting {
                // Growth carries a row's entrance; an explicit transition adds to it. Under
                // `animate_layout`, contents new to a row already in place enter on their own.
                if !was_present {
                    if mounted.is_empty() { mounted.resize(nodes.len(), false); }
                    mounted[i] = true;
                }
                let rides_row = row_like || (nodes[i].in_row() == RowLayout::Horizontal && nodes[i].parent().is_some_and(|p| mounted.get(p).copied().unwrap_or(false)));
                let quiet_row = rides_row
                    && nodes[i].transition.as_ref().is_none_or(|t| t.insertion == rune_motion::Effect::IDENTITY)
                    && !was_exiting && !self.reduced_motion;
                let already_initial = enters_at_once || nodes[i].instant_entrances() || nodes[i].virtual_mount() || quiet_row;
                let enters_unseen = if !already_initial || (tracing && !first) { self.mounts_unseen(&nodes, &unseen, i) } else { false };
                let mount = if already_initial || enters_unseen { Mount::Initial } else { Mount::Animated };
                if tracing && !first && (enters_unseen || instant_child_enter) { self.motion.landed.note(id, rune_motion::Intent::TRANSITION | rune_motion::Intent::OPACITY); }
                // An instant entrance can still need a frame spring to follow a moving sibling.
                let join_edge = reflow && !was_present && !tx.relayout && !has_parent_virtual && nodes[i].in_flow();
                if !was_present && old.is_none() && mount == Mount::Initial && self.motion.flying.is_empty()
                    && holds.is_empty() && !self.motion.has_retreating_shadows(id) && apply_scratch::is_plain_resting_mount(&nodes[i])
                {
                    apply_scratch::mount_resting_child(&mut self.scene, &mut parent_slots, &nodes, i, scene_rect, fit_ride, &rides_y);
                    if join_edge {
                        scan::join_reflow_edge(&nodes, i, &mut self.scene);
                    }
                    if !slid.is_empty() && nodes[i].parent().is_some_and(|p| slid[p]) { slid[i] = true; }
                    continue;
                }
                // Presence belongs to the transition. Layout tuning must not replace
                // the caller's enter/exit springs when this node mounts or revives.
                let tr = nodes[i].transition.as_deref().copied().unwrap_or_else(Transition::opacity);
                let mount_rect = if was_exiting { self.scene.store().target(id, prop::FRAME).unwrap_or(scene_rect) } else { scene_rect };
                let mut spec = NodeSpec::new(mount_rect).opacity(nodes[i].vis.opacity).radius(Corners(nodes[i].vis.radii())).transition(tr);
                if let Some(pid) = parent_id { spec = spec.parent(pid); }
                exits::sync_transition_motion(&mut self.scene, id, &nodes[i]);
                self.scene.insert_delayed(id, spec, mount, nodes[i].vis.enter_delay);
                if join_edge {
                    scan::join_reflow_edge(&nodes, i, &mut self.scene);
                }
                if self.scene.phase(id) != Some(PresencePhase::Present) { scratch.entering_ids.insert(id); }
            } else if tx.commit.lands() { self.scene.enter_now(id); }
            if nodes.get(i + 1).and_then(Node::parent) == Some(i)
                && let Some(slot) = existing_slot.or_else(|| self.scene.slot_of(id))
            {
                apply_scratch::push_parent_slot_if_needed(&mut parent_slots, &nodes, i, slot);
            }
            self.scene.set_ride_trailing(id, nodes[i].vis_flags.ride_trailing());
            let rides_i = rides_y.get(i).copied().unwrap_or(false);
            if fit_ride != 0.0 || !anchor_unchanged {
                self.scene.set_ride_vertical(id, if rides_i { fit_ride } else { 0.0 });
            }
            if rides_i && !self.motion.flying.is_empty()
                && let Some(p) = nodes[i].parent()
                && let Some(&dh) = parent_dh.get(p)
                && dh != 0.0
            {
                let shift_y = dh * fit_ride;
                for f in &mut self.motion.flying {
                    if f.0 == id { f.1.y += shift_y; }
                }
            }
            // How far a growth or virtual row's place jumps in this commit (drawn minus new).
            let (mut row_jump, mut reorder_jump) = (0.0, 0.0);
            if was_present && !was_exiting && !lands
                && landing.contains(&id)
                && self.motion.flying.iter().any(|f| f.0 == id && (f.1 != nodes[i].local || nodes[i].parent().is_some_and(|p| slid.get(p).copied().unwrap_or(false))))
            {
                self.motion.land_flight(&mut self.scene, id, tracing);
                landed = true;
            }
            let mut land_reflow = !can_reflow || !was_present || was_exiting;
            if was_present {
                // As in SwiftUI, a node leaves with the transition of its last render.
                if !was_exiting {
                    self.scene.set_transition(id, nodes[i].transition.as_deref().copied().unwrap_or_else(Transition::opacity));
                    exits::sync_transition_motion(&mut self.scene, id, &nodes[i]);
                }
                let stack_row = (nodes[i].parent().is_some_and(|p| nodes[p].growth.is_some()) && parent_uses_growth)
                    || (is_virtual && self.commit.virtuals.get(nodes[i].path.as_str()).is_none_or(crate::el::virtual_list::VirtualList::uses_growth_rows))
                    || (nodes[i].in_row() == RowLayout::Horizontal && (self.tree.aspect_snap.is_empty() || !self.tree.aspect_snap.contains(&id)));
                // A window's own resize step moves content at rest with the window; motion
                // already running retargets on its spring.
                let follows_window = tx.window_step && !self.motion.flying.iter().any(|f| f.0 == id)
                    && !self.scene.store().is_animating(id, prop::FRAME);
                // Out of sight before and after: nobody would see it move.
                let out_of_sight = unseen.get(i).copied().unwrap_or(false) && nodes[i].matched.is_none()
                    && !self.motion.flying.iter().any(|f| f.0 == id);
                if !out_of_sight && !nodes[i].instant_changes() && live_row.is_some_and(|(root, _)| root == i) {
                    reorder_jump = shift.unwrap_or(0.0);
                }
                let live_rect = nodes[i].has_live_rect();
                let frame_motion = nodes[i].frame_motion.as_deref().copied();
                let horiz_stream = nodes[i].in_row() == RowLayout::Horizontal
                    && nodes[i].animated_changes()
                    && !nodes[i].instant_changes()
                    && !tx.commit.lands()
                    && !first
                    && !self.reduced_motion;
                let snap_frame = out_of_sight || hidden_snap || held.get(i).copied().unwrap_or(false)
                    || unkeyed_snap.get(i).copied().unwrap_or(false) || (!unfroze_ids.is_empty() && unfroze_ids.contains(&id));
                land_reflow |= snap_frame;
                let layout_anim = if snap_frame {
                    LayoutAnim::INSTANT
                } else if reflow && !tx.relayout && !follows_window {
                    let anim = frame_motion.unwrap_or(anim_l);
                    if let Some([[x, y], _]) = turn {
                        LayoutAnim::axes(x, y)
                    // A fitted frame keeps its own spring between turns, even if the
                    // row already has room. Plain cards grow with the row itself.
                    } else if nodes[i].vis.reflow_turn.is_none() && nodes[i].vis.growth_card.is_some() && old.is_some_and(|o| {
                        self.paint.drawn.get(o).is_some_and(|r| r[3] <= scene_rect.h * self.paint.drawn_scale_at(o) + 0.5)
                    }) {
                        LayoutAnim::axes(anim, Anim::INSTANT)
                    } else {
                        LayoutAnim::new(anim)
                    }
                } else if stack_row && (!lands || horiz_stream) && !tx.relayout && !follows_window {
                    // Growth and virtual windows own a row's vertical place; its horizontal place
                    // still springs, or a re-centred column jumps against its moving parent. So
                    // do `animate_layout` contents inside the row.
                    // A flying row's path restarts from where it is drawn, with no slide on top.
                    if !self.motion.flying.iter().any(|f| f.0 == id) {
                        if !live_rect && let Some(drawn) = self.scene.get(id, prop::FRAME) { row_jump = drawn.y - scene_rect.y; }
                        reorder_jump = self.reorder_jump(&nodes, i);
                    }
                    if let Some(anim) = frame_motion {
                        LayoutAnim::axes(anim, Anim::INSTANT)
                    } else {
                        let mut la = LayoutAnim::axes(anim_l, Anim::INSTANT);
                        if tx.motion.is_none() && nodes[i].width_leads() {
                            la = la.width_leads();
                        }
                        la
                    }
                } else if layout_instant || follows_window {
                    LayoutAnim::INSTANT
                } else if let Some(anim) = frame_motion {
                    LayoutAnim::new(anim)
                } else {
                    let mut la = LayoutAnim::new(anim_l);
                    if tx.motion.is_none() {
                        if let Some((lead, trail)) = nodes[i].lead {
                            la = la.lead(lead, trail);
                        } else if nodes[i].width_leads() {
                            la = la.width_leads();
                        }
                    }
                    la
                };
                // An instant change that leaves a flying node's own layout as it was (a click
                // placing a caret elsewhere, say) keeps its flight on its path, as it keeps
                // other motion an earlier change set going.
                let flying = if self.motion.flying.is_empty() { None }
                    else if lands { self.motion.flying.iter().position(|f| f.0 == id && f.1 == nodes[i].local).filter(|_| keeps_flights && !nodes[i].instant_changes()) }
                    else { self.motion.flying.iter().position(|f| f.0 == id) };
                // A growth row lays out its contents at once. When the top of a parent's contents
                // moves in it (a padding, gap or margin above its first child changed), they all
                // slide from where they were drawn; a sibling's new size still moves the ones
                // under it at once, as the row's growth reveals it. A `live_rect` node's scene
                // frame comes from its live binding rather than layout, so it neither measures
                // nor rides a layout top shift.
                if nodes[i].in_row() == RowLayout::Snaps && !stack_row && !live_rect && (!lands || (shift.is_some() && !nodes[i].instant_changes())) && !tx.relayout && !follows_window && !out_of_sight
                    && let Some(p) = nodes[i].parent()
                {
                    let rides_bottom = nodes[i].cold.get().is_some_and(|c| c.ride_bottom.is_some());
                    if i == p + 1 && flying.is_none() && !rides_bottom && let Some(drawn) = self.scene.get(id, prop::FRAME) {
                        let dy = drawn.y - scene_rect.y;
                        if dy.abs() > 1.0 / 64.0 {
                            if top_moved.is_empty() { top_moved.resize(nodes.len(), 0.0); }
                            top_moved[p] = dy;
                        }
                    }
                    let tm = top_moved.get(p).copied().unwrap_or(0.0);
                    if tm.abs() > 1.0 / 64.0 && flying.is_none() && !rides_bottom {
                        let left = self.motion.slide_with_row(&nodes, p, id, tm);
                        (row_jump, reorder_jump) = (left, left);
                        // Sliding with its row, it still slid: a flight under it lands or re-aims.
                        if left == 0.0 {
                            if slid.is_empty() { slid.resize(nodes.len(), false); }
                            slid[i] = true;
                        }
                    }
                }
                if let Some(f) = flying {
                    // Keep a matched flight on its one screen path, even where a growth row
                    // owns its place; retarget it only if its layout moved, or an ancestor's
                    // under a slide its path doesn't ride, so an unrelated commit doesn't re-time it.
                    if self.motion.flying[f].1 != nodes[i].local || nodes[i].parent().is_some_and(|p| slid.get(p).copied().unwrap_or(false)) {
                        self.motion.flying[f].1 = nodes[i].local;
                        // A growth row's instant vertical place would land the whole flight.
                        let la = if let Some(&anim) = nodes[i].matched_motion.as_deref() {
                            LayoutAnim::new(anim)
                        } else if layout_anim.x == Anim::INSTANT || layout_anim.y == Anim::INSTANT {
                            LayoutAnim::new(anim_l)
                        } else {
                            layout_anim
                        };
                        let [drawn, speed] = self.motion.launches_mut().restart(&self.scene, id);
                        self.scene.retarget_drawn(id, scene_rect, la.screen(), drawn, speed);
                    }
                } else if !live_rect {
                    // Springing to a new place, it slides from where it was drawn: a flight
                    // under it, headed for its target, lands or re-aims.
                    let was = self.scene.store().target(id, prop::FRAME).or_else(|| self.scene.get(id, prop::FRAME));
                    // An anchored overlay's drawn (x, y) comes from its anchor in `anchored_inh_at`,
                    // never from `prop::FRAME`. When size (w, h) is unchanged and not already
                    // animating, land immediately so a commit after scroll neither starts a phantom
                    // frame spring (marking descendants `ANCESTOR_ANIMATED`) nor sets `slid[i]`.
                    let frame_anim = if nodes[i].above.is_some()
                        && !self.scene.store().is_animating(id, prop::FRAME)
                        && was.is_some_and(|r| r.w == scene_rect.w && r.h == scene_rect.h)
                    {
                        LayoutAnim::INSTANT
                    } else {
                        layout_anim
                    };
                    let ry = if fit_ride != 0.0 && (i == 0 || rides_i) { fit_ride } else { 0.0 };
                    if was.is_some_and(|r| {
                        (frame_anim.x != Anim::INSTANT && r.x != scene_rect.x)
                            || (frame_anim.y != Anim::INSTANT && if ry == 0.0 {
                                r.y != scene_rect.y
                            } else {
                                ((r.y + r.h * ry) - (scene_rect.y + scene_rect.h * ry)).abs() > 1e-4
                            })
                    }) {
                        if slid.is_empty() { slid.resize(nodes.len(), false); }
                        slid[i] = true;
                    }
                    if fit_ride != 0.0 && (i == 0 || rides_i) && let Some(prev) = was && prev.h != scene_rect.h {
                        if parent_dh.is_empty() { parent_dh.resize(nodes.len(), 0.0); }
                        parent_dh[i] = scene_rect.h - prev.h;
                    }
                    if tracing && !first && (out_of_sight || nodes[i].instant_changes()) { self.note_landed_frame(id, scene_rect, frame_anim); }
                    // A growth row lays out new changes instantly. That isn't a request to
                    // stop an earlier reflow still heading to the same edges.
                    let reflowing = self.scene.store().is_reflowing(id, prop::FRAME);
                    let changed = was.is_none_or(|r| r.edges() != scene_rect.edges());
                    if reflowing && land_reflow {
                        self.scene.land_frame(id, scene_rect);
                    } else if !reflowing || changed {
                        self.scene.set_frame(id, scene_rect, frame_anim);
                        if reflow && changed { self.scene.store_mut().mark_reflow(id, prop::FRAME); }
                    }
                    if reflow && nodes[i].text().is_some_and(|t| t.wrap)
                        && self.scene.store().is_animating(id, prop::FRAME)
                    {
                        let live = nodes[i].text_spec().is_some_and(|s| s.cold.live.is_some())
                            && nodes[i].cold.get().is_some_and(|c| c.live_text_seen.is_some());
                        self.motion.reflow_widths.insert(id, tracks::ReflowState { width: nodes[i].local.w, live });
                        if nodes[i].vis.glide_wrap && let Some(frame) = self.scene.get(id, prop::FRAME) {
                            self.motion.track_wrap(&nodes[i], old.map(|j| &self.tree.nodes[j]), frame, self.env.scale);
                        }
                    }
                }
                let quiet = (lands && !riding) || out_of_sight || hidden_snap;
                let joins = live_row.is_some_and(|(_, row)| row.joins) && !nodes[i].instant_changes();
                if tracing && !first && (out_of_sight || nodes[i].instant_changes()) { self.note_landed_visuals(&nodes[i], out_of_sight, riding, joins); }
                self.set_or_anim(id, prop::RADIUS, Corners(nodes[i].vis.radii()), spring_l, (lands && !riding && !joins) || out_of_sight || hidden_snap);
                if nodes[i].live.iter().any(|b| b.property == crate::live::Property::Opacity) {
                    // The live source owns this property, including across unrelated commits.
                } else if keep_flight && self.scene.store().is_animating(id, prop::OPACITY)
                    && self.scene.store().target(id, prop::OPACITY) == Some(nodes[i].vis.opacity)
                {
                    // This commit didn't change the running fade.
                } else if !quiet && let Some(&anim) = nodes[i].opacity_motion.as_deref() {
                    // Only a new target: an anim with its own velocity would restart each commit,
                    // and would run on an element that mounted where it rests.
                    let rest = self.scene.store().target(id, prop::OPACITY).or_else(|| self.scene.get(id, prop::OPACITY));
                    if rest != Some(nodes[i].vis.opacity) {
                        self.scene.animate(id, prop::OPACITY, nodes[i].vis.opacity, anim);
                    }
                } else {
                    self.set_or_anim(id, prop::OPACITY, nodes[i].vis.opacity, spring_l, quiet);
                }
            }
            if old.is_some_and(|o| !self.tree.nodes[o].is_moved_stub() && self.tree.nodes[o].vis.origin != nodes[i].vis.origin) { exits::cancel_origin_springs(&mut self.scene, id); }
            let rest_base_quiet = (lands && !riding) || hidden_snap || !was_present || was_exiting;
            let transform_quiet = rest_base_quiet && (!reflow || !was_present || was_exiting);
            if nodes[i].vis.cold.get().is_some_and(|c| c.shape_builder.is_some()) {
                let snap = land_reflow && (reflow || self.scene.store().is_reflowing(id, P_SHAPE_MIX));
                self.retarget_shape(&nodes[i], old, transform_quiet || snap, keep_flight && !land_reflow);
            }
            let rest_quiet = rest_base_quiet || self.reduced_motion;
            let shift = nodes[i].vis.offset;
            if !slid.is_empty() && nodes[i].parent().is_some_and(|p| slid[p]) { slid[i] = true; }
            // A moving sequence plays on top of `El::offset` and `El::rotate`; between plays they
            // aim at its resting pose so a change still springs (`step_loops_into_scene`). While
            // the sequence actively plays, `step_loops_into_scene` owns both channels so an
            // unrelated commit doesn't start a spring back toward `rest`.
            let sequence_rest = match nodes[i].looping.as_deref().map(|l| l.kind) {
                Some(rune_motion::LoopKind::Sequence(q)) if q.moves() => Some(q.rest()),
                _ => None,
            };
            let sequence_playing = sequence_rest.is_some()
                && !nodes[i].looping.as_deref().is_some_and(|l| l.held(self.reduced_motion))
                && self.motion.loop_active(id, self.scene.store().node_time(id));
            if tracing && !first && was_present && !was_exiting && nodes[i].instant_changes() && !riding { self.note_landed_transforms(&nodes[i], sequence_rest.map(|b| (b.translate, b.rotate)), sequence_playing, reorder_jump); }
            if (nodes[i].looping.is_none() || (sequence_rest.is_some() && !sequence_playing)) && !nodes[i].live.iter().any(|b| b.property == crate::live::Property::Offset)
                && (shift != [0.0; 2] || reorder_jump != 0.0 || (was_present && self.scene.store().has(id, prop::OFFSET)))
            {
                let lift = sequence_rest.map_or([0.0; 2], |b| b.translate);
                let to = rune_motion::Vec2::new(shift[0] + lift[0], shift[1] + lift[1]);
                if (transform_quiet || self.reduced_motion) && reorder_jump == 0.0 {
                    if rest_base_quiet {
                        self.scene.set(id, prop::OFFSET, to);
                    } else {
                        self.set_or_complete_reduced(id, prop::OFFSET, to, rune_motion::Vec2::ZERO, nodes[i].vis.offset_motion.as_deref().copied());
                    }
                } else if self.scene.store().target(id, prop::OFFSET).unwrap_or(rune_motion::Vec2::ZERO) != to {
                    if row_jump != 0.0 {
                        // The row starts from where it was drawn: a reordered row that drops its
                        // offset slides into its new place.
                        let now = self.scene.get(id, prop::OFFSET).unwrap_or(rune_motion::Vec2::ZERO);
                        self.scene.set(id, prop::OFFSET, rune_motion::Vec2::new(now.x, now.y + row_jump));
                        if slid.is_empty() { slid.resize(nodes.len(), false); }
                        slid[i] = true;
                    }
                    if let Some([_, axes]) = turn {
                        self.scene.animate_offset_axes(id, to, axes);
                    } else {
                        self.scene.animate(id, prop::OFFSET, to, nodes[i].vis.offset_motion.as_deref().copied().unwrap_or_else(|| spring_l.into()));
                    }
                } else if reorder_jump != 0.0 {
                    self.slide_reordered(id, reorder_jump, to, anim_l);
                    if slid.is_empty() { slid.resize(nodes.len(), false); }
                    slid[i] = true;
                }
            }
            // Held at its landing width, it starts where its anchor child was drawn.
            if let Some(&(_, dx)) = holds.iter().find(|h| h.0 == i)
                && nodes[i].looping.is_none()
                && !nodes[i].live.iter().any(|b| b.property == crate::live::Property::Offset)
            {
                let now = self.scene.get(id, prop::OFFSET).unwrap_or(rune_motion::Vec2::ZERO);
                self.scene.set(id, prop::OFFSET, rune_motion::Vec2::new(now.x + dx, now.y));
                self.scene.animate(id, prop::OFFSET, rune_motion::Vec2::new(shift[0], shift[1]), nodes[i].vis.offset_motion.as_deref().copied().unwrap_or_else(|| spring_l.into()));
                if slid.is_empty() { slid.resize(nodes.len(), false); }
                slid[i] = true;
            }
            let fade = set_group_rest(&mut self.scene, id, nodes[i].vis.group_opacity, nodes[i].opacity_motion.as_deref().copied(), spring_l, rest_quiet, keep_flight); nodes[i].set_group_fade(fade);
            let k = nodes[i].static_scale;
            let prev_scale_track = old.map_or_else(
                || was_present && self.scene.store().has(id, P_SCALE),
                |o| self.tree.nodes[o].scale_track(),
            );
            let tracked = k != 1.0 || prev_scale_track;
            nodes[i].set_scale_track(tracked);
            if tracked { next_summary.scale_track.push(i); }
            if nodes[i].scale_track() {
                let motion = nodes[i].vis.scale_motion.as_deref().copied();
                let anim = motion.unwrap_or_else(|| spring_l.into());
                let starting = !transform_quiet && !self.reduced_motion && anim.curve != rune_motion::Curve::Instant
                    && self.scene.store().target(id, P_SCALE) != Some(k);
                self.snap_or_animate(id, P_SCALE, k, transform_quiet, 1.0, motion, spring_l);
                if starting && !nodes[i].live.iter().any(|b| b.property == crate::live::Property::Scale) {
                    let target = self.scene.store().target(id, P_SCALE).unwrap_or(k);
                    self.paint.record_static_scale_target(id, target);
                }
            }
            let turn = nodes[i].vis.rotate + sequence_rest.map_or(0.0, |b| b.rotate);
            if !sequence_playing
                && !nodes[i].live.iter().any(|b| b.property == crate::live::Property::Rotation)
                && (turn != 0.0 || (was_present && self.scene.store().has(id, prop::ROTATION)))
            {
                self.snap_or_animate(id, prop::ROTATION, turn, rest_base_quiet, 0.0, nodes[i].vis.rotate_motion.as_deref().copied(), spring_l);
            }
            for (angle, live_prop, prop_id, motion) in [
                (nodes[i].vis.rotate_y, crate::live::Property::RotateY, P_ROTATE_Y, nodes[i].vis.rotate_y_motion.as_deref().copied()),
                (nodes[i].vis.rotate_x, crate::live::Property::RotateX, P_ROTATE_X, nodes[i].vis.rotate_x_motion.as_deref().copied()),
            ] {
                if !nodes[i].live.iter().any(|b| b.property == live_prop)
                    && (angle != 0.0 || (was_present && self.scene.store().has(id, prop_id)))
                {
                    self.snap_or_animate(id, prop_id, angle, rest_base_quiet, 0.0, motion, spring_l);
                }
            }
            // A joined row's neighbour only rounds its corner (above); its paint lands with the commit.
            let (instant, vis) = ((instant && !riding) || hidden_snap || self.enters_unseen(&nodes, &unseen, i), &nodes[i].vis);
            if !nodes[i].live.iter().any(|b| b.property == crate::live::Property::Blur)
                && (vis.blur != 0.0 || (was_present && self.scene.store().has(id, prop::BLUR)))
            {
                if !instant && was_present && let Some(&anim) = vis.blur_motion.as_deref() {
                    if self.scene.store().target(id, prop::BLUR).or_else(|| self.scene.get(id, prop::BLUR)) != Some(vis.blur) {
                        self.scene.animate(id, prop::BLUR, vis.blur, anim);
                    }
                } else { self.set_or_anim(id, prop::BLUR, vis.blur, spring_l, instant || !was_present); }
            }
            let (prev_fill, prev_border, prev_text, prev_hover, prev_press, prev_cold) = match paint_tracks::prev_node(&self.tree.nodes, &nodes, old, i) {
                Some(o) => (Some(o.vis.fill), Some(o.vis.border()), paint_tracks::text_color(o), Some(o.vis.hover()), Some(o.vis.press()), !o.vis.cold.is_empty()),
                None => (None, None, None, None, None, false),
            };
            let live_colors = paint_tracks::live_colors(&nodes[i]);
            if !live_colors.fill {
                paint_tracks::commit_paint(&mut self.scene, id, P_FILL, prev_fill, vis.fill, spring_c, instant);
            }
            if vis.border_width() > 0.0 {
                let had_bottom = was_present && self.scene.store().has(id, P_BORDER_BOTTOM);
                if vis.border_bottom.is_some() && !had_bottom
                    && let Some(c) = self.scene.get(id, P_BORDER).or(prev_border)
                {
                    // A solid border's bottom springs into the gradient rather than jumping.
                    self.scene.set(id, P_BORDER_BOTTOM, c);
                }
                if !live_colors.border {
                    paint_tracks::commit_paint(&mut self.scene, id, P_BORDER, prev_border, vis.border(), spring_c, instant);
                }
                if vis.border_bottom.is_some() || had_bottom {
                    self.set_or_anim(id, P_BORDER_BOTTOM, vis.border_bottom.unwrap_or(vis.border()), spring_c, instant);
                }
            }
            if !live_colors.text && let Some(c) = paint_tracks::text_color(&nodes[i]) {
                paint_tracks::commit_paint(&mut self.scene, id, P_TEXT, prev_text, c, spring_tc, instant);
            }
            if vis.cold.get().is_some_and(|c| c.icon.is_some()) && (vis.icon_turn != 0.0 || (was_present && self.scene.store().has(id, P_ICON_TURN))) {
                if was_present && !self.scene.store().has(id, P_ICON_TURN) {
                    self.scene.set(id, P_ICON_TURN, 0.0);
                }
                self.set_or_anim(id, P_ICON_TURN, vis.icon_turn, spring_l, instant || !was_present);
            }
            if vis.hover().a > 0.0 || prev_hover.is_some_and(|h| h.a > 0.0) || (instant && was_present && self.scene.store().has(id, P_HOVER_C)) {
                paint_tracks::commit_paint(&mut self.scene, id, P_HOVER_C, prev_hover, vis.hover(), spring_c, instant);
            }
            if vis.press().a > 0.0 || prev_press.is_some_and(|p| p.a > 0.0) || (instant && was_present && self.scene.store().has(id, P_PRESS_C)) {
                paint_tracks::commit_paint(&mut self.scene, id, P_PRESS_C, prev_press, vis.press(), spring_c, instant);
            }
            if (!vis.cold.is_empty() || prev_cold || self.motion.has_retreating_shadows(id))
                && paint_tracks::commit_cold_paint(&mut self.scene, &mut self.motion.retreating_shadows, &self.tree.nodes, id, vis, old, live_colors, spring_c, spring_l, instant, self.reduced_motion)
            { self.paint.record_moved([id]); }

            // Streaming word reveal.
            if let Some(spec) = &nodes[i].text()
                && spec.reveal >= 0.0
            {
                let content = spec.display_str(nodes[i].input.as_deref());
                let now = if time_scaled { self.scene.store().node_time(id) } else { now };
                let fade = if self.reduced_motion { spec.reveal.min(0.15) } else { spec.reveal };
                // Closing a streaming cell or the whole table may only change
                // its line breaks. Keep the same byte frontier through that commit.
                let keep_reveal = keeps_flights && was_present && self.motion.reveal_fading(id)
                    && (reflow || old.is_some_and(|o| self.tree.nodes[o].vis.reflow_motion));
                let snapped = (tx.commit.snaps() && !matches!(tx.commit, Commit::Unprompted) && !keep_reveal)
                    || first || concealing || hidden_snap || self.enters_unseen(&nodes, &unseen, i);
                self.motion.commit_reveal(id, content, fade, spec.reveal_unit, now, time_scaled && self.scene.store().node_time_scale(id) != 1.0, was_present, snapped, tx.unprompted, nodes[i].virtual_mount(), self.reduced_motion);
            }
        }

        if !arrivals.is_empty() || self.motion.has_matched() {
            let old_root_dy = if self.host.page.is_some() { -self.page_offset() } else { old_fit_offset };
            self.motion.match_elements(&self.tree, &self.paint, &mut self.scene, &mut self.commit, &nodes, &arrivals, tx, instant, self.reduced_motion, old_root_dy, self.env.scale);
        }
        arrivals.clear();
        if self.motion.launches().pending() {
            self.motion.launch_elements(&self.tree, &self.paint, &mut self.scene, &nodes, tx, instant, now, self.env.scale, self.reduced_motion, tracing);
        }

        // Scroll viewports: a new sticky viewport opens at the end.
        scan::sync_scroll_viewports(&mut self.scroll.scrolls, &nodes, &next_summary.scroll, &concealed, self.viewport, tx);
        if let Some(ts) = self.pointer.touch_scroll()
            && next_summary.scroll.iter().any(|&si| nodes[si].id == ts.id() && nodes[si].hidden())
        {
            *self.pointer.touch_scroll_mut() = None;
        }

        live_by_id.clear();
        unseen_ids.clear();
        parent_slots.clear();
        (scratch.concealed, scratch.arrivals, scratch.mounted, scratch.unseen_ids, scratch.parent_slots) = (concealed, arrivals, mounted, unseen_ids, parent_slots);
        (scratch.slid, scratch.top_moved, scratch.rides_y, scratch.parent_dh) = (slid, top_moved, rides_y, parent_dh);
        (scratch.held, scratch.unkeyed_snap, scratch.has_revealed, scratch.unseen.unseen, scratch.live_by_id) = (held, unkeyed_snap, next_has_revealed, unseen, live_by_id);
        #[cfg(not(feature = "baseline-taffy"))]
        let mut taffy = taffy;
        #[cfg(not(feature = "baseline-taffy"))]
        taffy.clear_box_written();
        self.finalize_apply(
            app,
            tx,
            finalize::FinalizeApply {
                kind,
                taffy,
                nodes,
                titlebar,
                memo_flattened,
                memo_reused,
                above_fit_styles,
                root_authored_height,
                retained_rebuilt,
                retained_region_reads,
                #[cfg(debug_assertions)]
                retained_snapshots,
                rebound_press,
                scratch,
                next_summary,
                first,
                instant,
                tracing,
                prev_summary_valid,
                any_gone,
                drew_nothing,
                exit_parents,
                time_scaled,
                time_scales,
                skip_spans,
                landed,
            },
        )
    }

}

#[cfg(test)]
#[path = "apply_fast_tests.rs"]
mod fast_tests;
#[cfg(test)]
#[path = "settle_overscan_tests.rs"]
mod settle_overscan_tests;
