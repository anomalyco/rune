//! The per-node diff: presence, motion, paint and text for one node of this commit.
use super::*;

impl ApplyPass<'_> {
    /// Diffs node `i` against the last build.
    pub(super) fn apply_node(&mut self, i: usize, last: &mut paint_tracks::Finder) {
        let Landing { first, concealing, instant, cut } = self.landing;
        let tx = self.tx;
        let (now, time_scaled) = (self.now, self.time_scaled);
        if self.live_row.is_some_and(|(root, _)| self.nodes[i].parent.is_none_or(|p| p < root)) { self.live_row = None; }
        let id = self.nodes[i].id;
        let mut scene_rect = self.nodes[i].local;
        let parent_virtual = if self.has_virtuals {
            self.nodes[i].parent.and_then(|p| self.rt.commit.virtuals.get(&self.nodes[p].path))
        } else {
            None
        };
        let (has_parent_virtual, parent_uses_growth) = (parent_virtual.is_some(), parent_virtual.is_none_or(crate::el::virtual_list::VirtualList::uses_growth_rows));
        if let Some(v) = parent_virtual && v.uses_growth_rows() { scene_rect.y -= v.before; }
        if !self.live_by_id.is_empty() && let Some(&row) = self.live_by_id.get(&id) { self.live_row = Some((i, row)); }
        let shift = self.live_row.and_then(|(_, row)| row.shift);
        let riding = self.live_row.is_some_and(|(_, row)| row.ink && row.shift.is_some()) && !self.nodes[i].instant_changes;
        // An inked live row carries its contents' exits whether it moves or only changes in
        // place (a Pending label leaving a row a new neighbour joins); geometry alone lands them.
        if self.live_row.is_some_and(|(_, row)| row.ink) && !self.nodes[i].instant_changes && self.nodes[i].vis.child_exit.is_some() { self.exit_parents.insert(id); }
        let old = last.find(&self.rt.tree.nodes, id);
        if self.can_skip_apply
            && self.slid.is_empty()
            && self.top_moved.is_empty()
            && paint_tracks::unchanged_node_resting(&self.rt.tree, &self.rt.scene, &self.rt.motion, &self.nodes[..], i, old, scene_rect, parent_virtual, || self.rt.reorder_jump(&self.nodes[..], i))
        {
            return;
        }
        // Past the resting fast path, read this node's bindings once for the whole diff.
        let owned = paint_tracks::LiveOwned::of(&self.nodes[i]);
        let is_virtual = self.has_virtuals && self.rt.commit.virtuals.contains_key(&self.nodes[i].path);
        let parent_id = self.nodes[i].parent.map(|p| self.nodes[p].id);
        let (spring_l, anim_l) = tx.motion.map_or_else(
            || { let spring = self.nodes[i].motion; (spring, spring.into()) },
            |m| (m.spring(), m.anim()),
        );
        let spring_c = tx.color_motion.unwrap_or(self.nodes[i].motion);
        // Text leads its background so theme crossfades never dip through zero contrast; a
        // colour change asked to land at once lands at once on text too.
        let spring_tc = if spring_c == Spring::NONE { spring_c } else { Spring::new((spring_c.duration * 0.5).max(0.1), spring_c.bounce) };
        let row_like = self.nodes[i].in_row == RowLayout::Snaps || self.nodes[i].parent.is_some_and(|p| self.nodes[p].growth.is_some()) || has_parent_virtual;
        // An `El::instant_changes` element lands its changes, and those of what it holds;
        // its own entrance and exit, and colours, stay with the commit, as do the entrances of
        // an `El::animated_changes` subtree inside it. `El::enter_in_instant` lets a new
        // element's entrance play during a `Tx::instant` commit while layout and exits still
        // snap, and first frames, `Tx::settle`, concealing and unprompted commits still land.
        let cut_for_enter = if self.nodes[i].enter_in_instant {
            first || concealing || tx.commit.lands() || tx.unprompted
        } else {
            cut
        };
        let enters_at_once = cut_for_enter || (self.nodes[i].parent.is_some_and(|p| self.nodes[p].instant_changes) && self.nodes[i].instant_changes);
        let lands = instant || self.nodes[i].instant_changes;
        let layout_instant = lands || row_like || tx.relayout || is_virtual
            || (!self.rt.tree.aspect_snap.is_empty() && self.rt.tree.aspect_snap.contains(&id));

        let was_present = self.rt.scene.contains(id);
        let was_exiting = self.rt.is_exiting(id);
        if was_present && !was_exiting && !enters_at_once && !self.unseen_ids.is_empty() { self.rt.reenter_unseen_row(&self.nodes[..], i, &self.unseen_ids); }
        if let Some((key, _)) = &self.nodes[i].matched {
            self.arrivals.push((key.clone(), i, !was_present || was_exiting));
        }
        if !was_present || was_exiting {
            // Presence belongs to the transition. Layout tuning must not replace
            // the caller's enter/exit springs when this node mounts or revives.
            let tr = self.nodes[i].transition.as_deref().copied().unwrap_or_else(Transition::opacity);
            // Revive presence first, then let this transaction own the layout retarget.
            // Scene::insert otherwise starts its default .4 s reflow before our .25 s
            // menu curve; the equal target makes the intended retarget a no-op.
            let mount_rect = if was_exiting {
                self.rt.scene.store().target(id, prop::FRAME).unwrap_or(scene_rect)
            } else { scene_rect };
            let mut spec = NodeSpec::new(mount_rect)
                .opacity(self.nodes[i].vis.opacity)
                .radius(Corners(self.nodes[i].vis.radii()))
                .transition(tr);
            if let Some(pid) = parent_id {
                spec = spec.parent(pid);
            }
            // Growth carries a row's entrance; an explicit transition adds to it. Under
            // `animate_layout`, contents new to a row already in place enter on their own.
            if !was_present {
                if self.mounted.is_empty() { self.mounted.resize(self.nodes.len(), false); }
                self.mounted[i] = true;
            }
            let rides_row = row_like || (self.nodes[i].in_row == RowLayout::Horizontal && self.nodes[i].parent.is_some_and(|p| self.mounted.get(p).copied().unwrap_or(false)));
            let quiet_row = rides_row
                && self.nodes[i].transition.as_ref().is_none_or(|t| t.insertion == rune_motion::Effect::IDENTITY)
                && !was_exiting
                && !self.rt.reduced_motion;
            let mount = if enters_at_once || self.nodes[i].instant_entrances || self.nodes[i].virtual_mount || quiet_row || self.rt.enters_unseen(&self.nodes[..], &self.unseen, i) { Mount::Initial } else { Mount::Animated };
            match self.nodes[i].transition_motion.as_deref() {
                Some(&(enter, exit)) => self.rt.scene.set_transition_motion(id, enter, exit),
                None => self.rt.scene.clear_transition_motion(id),
            }
            self.rt.scene.insert_delayed(id, spec, mount, self.nodes[i].vis.enter_delay);
        } else if tx.commit.lands() { self.rt.scene.land_waiting(id); }
        self.rt.scene.set_ride_trailing(id, self.nodes[i].vis_flags.ride_trailing());
        let rides_i = self.rides_y.get(i).copied().unwrap_or(false);
        if self.fit_ride != 0.0 || !self.anchor_unchanged {
            self.rt.scene.set_ride_vertical(id, if rides_i { self.fit_ride } else { 0.0 });
        }
        if rides_i && !self.rt.motion.flying.is_empty()
            && let Some(p) = self.nodes[i].parent
            && let Some(&dh) = self.parent_dh.get(p)
            && dh != 0.0
        {
            let shift_y = dh * self.fit_ride;
            for f in &mut self.rt.motion.flying {
                if f.0 == id { f.1.y += shift_y; }
            }
        }
        // How far a growth or virtual row's place jumps in this commit (drawn minus new).
        let (mut row_jump, mut reorder_jump) = (0.0, 0.0);
        if was_present && !was_exiting && !lands
            && self.flight_landings.contains(&id)
            && self.rt.motion.flying.iter().any(|f| f.0 == id && (f.1 != self.nodes[i].local || self.nodes[i].parent.is_some_and(|p| self.slid.get(p).copied().unwrap_or(false))))
        {
            let tracing = self.rt.tracing();
            self.rt.motion.land_flight(&mut self.rt.scene, id, tracing);
            self.landed = true;
        }
        if was_present {
            // As in SwiftUI, a node leaves with the transition of its last render.
            if !was_exiting {
                self.rt.scene.set_transition(id, self.nodes[i].transition.as_deref().copied().unwrap_or_else(Transition::opacity));
                match self.nodes[i].transition_motion.as_deref() {
                    Some(&(enter, exit)) => self.rt.scene.set_transition_motion(id, enter, exit),
                    None => self.rt.scene.clear_transition_motion(id),
                }
            }
            let stack_row = (self.nodes[i].parent.is_some_and(|p| self.nodes[p].growth.is_some()) && parent_uses_growth)
                || (is_virtual && self.rt.commit.virtuals.get(&self.nodes[i].path).is_none_or(crate::el::virtual_list::VirtualList::uses_growth_rows))
                || (self.nodes[i].in_row == RowLayout::Horizontal && (self.rt.tree.aspect_snap.is_empty() || !self.rt.tree.aspect_snap.contains(&id)));
            // A window's own resize step moves content at rest with the window; motion
            // already running retargets on its spring.
            let follows_window = tx.window_step && !self.rt.motion.flying.iter().any(|f| f.0 == id)
                && !self.rt.scene.store().is_animating(id, prop::FRAME);
            // Out of sight before and after: nobody would see it move.
            let out_of_sight = self.unseen.get(i).copied().unwrap_or(false) && self.nodes[i].matched.is_none()
                && !self.rt.motion.flying.iter().any(|f| f.0 == id);
            if !out_of_sight && !self.nodes[i].instant_changes && self.live_row.is_some_and(|(root, _)| root == i) {
                reorder_jump = shift.unwrap_or(0.0);
            }
            let live_rect = owned.has(crate::live::Property::Rect);
            let frame_motion = self.nodes[i].frame_motion.as_deref().copied();
            let horiz_stream = self.nodes[i].in_row == RowLayout::Horizontal
                && self.nodes[i].animated_changes
                && !self.nodes[i].instant_changes
                && !tx.commit.lands()
                && !first
                && !self.rt.reduced_motion;
            let layout_anim = if out_of_sight || self.held.get(i).copied().unwrap_or(false) || self.unkeyed_snap.get(i).copied().unwrap_or(false) {
                LayoutAnim::INSTANT
            } else if stack_row && (!lands || horiz_stream) && !tx.relayout && !follows_window {
                // Growth and virtual windows own a row's vertical place; its horizontal place
                // still springs, or a re-centred column jumps against its moving parent. So
                // do `animate_layout` contents inside the row.
                // A flying row's path restarts from where it is drawn, with no slide on top.
                if !self.rt.motion.flying.iter().any(|f| f.0 == id) {
                    if !live_rect && let Some(drawn) = self.rt.scene.get(id, prop::FRAME) { row_jump = drawn.y - scene_rect.y; }
                    reorder_jump = self.rt.reorder_jump(&self.nodes[..], i);
                }
                if let Some(anim) = frame_motion {
                    LayoutAnim::axes(anim, Anim::INSTANT)
                } else {
                    let mut la = LayoutAnim::axes(anim_l, Anim::INSTANT);
                    if tx.motion.is_none() && self.nodes[i].width_leads {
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
                    if let Some((lead, trail)) = self.nodes[i].lead {
                        la = la.lead(lead, trail);
                    } else if self.nodes[i].width_leads {
                        la = la.width_leads();
                    }
                }
                la
            };
            // An instant change that leaves a flying node's own layout as it was (a click
            // placing a caret elsewhere, say) keeps its flight on its path, as it keeps
            // other motion an earlier change set going.
            let flying = if self.rt.motion.flying.is_empty() { None }
                else if lands { self.rt.motion.flying.iter().position(|f| f.0 == id && f.1 == self.nodes[i].local).filter(|_| self.keeps_flights && !self.nodes[i].instant_changes) }
                else { self.rt.motion.flying.iter().position(|f| f.0 == id) };
            // A growth row lays out its contents at once. When the top of a parent's contents
            // moves in it (a padding, gap or margin above its first child changed), they all
            // slide from where they were drawn; a sibling's new size still moves the ones
            // under it at once, as the row's growth reveals it. A `live_rect` node's scene
            // frame comes from its live binding rather than layout, so it neither measures
            // nor rides a layout top shift.
            if self.nodes[i].in_row == RowLayout::Snaps && !stack_row && !live_rect && (!lands || (shift.is_some() && !self.nodes[i].instant_changes)) && !tx.relayout && !follows_window && !out_of_sight
                && let Some(p) = self.nodes[i].parent
            {
                let rides_bottom = self.nodes[i].cold.get().is_some_and(|c| c.ride_bottom.is_some());
                if i == p + 1 && flying.is_none() && !rides_bottom && let Some(drawn) = self.rt.scene.get(id, prop::FRAME) {
                    let dy = drawn.y - scene_rect.y;
                    if dy.abs() > 1.0 / 64.0 {
                        if self.top_moved.is_empty() { self.top_moved.resize(self.nodes.len(), 0.0); }
                        self.top_moved[p] = dy;
                    }
                }
                let tm = self.top_moved.get(p).copied().unwrap_or(0.0);
                if tm.abs() > 1.0 / 64.0 && flying.is_none() && !rides_bottom {
                    let left = self.rt.motion.slide_with_row(&self.nodes[..], p, id, tm);
                    (row_jump, reorder_jump) = (left, left);
                    // Sliding with its row, it still slid: a flight under it lands or re-aims.
                    if left == 0.0 {
                        if self.slid.is_empty() { self.slid.resize(self.nodes.len(), false); }
                        self.slid[i] = true;
                    }
                }
            }
            if let Some(f) = flying {
                // Keep a matched flight on its one screen path, even where a growth row
                // owns its place; retarget it only if its layout moved, or an ancestor's
                // under a slide its path doesn't ride, so an unrelated commit doesn't re-time it.
                if self.rt.motion.flying[f].1 != self.nodes[i].local || self.nodes[i].parent.is_some_and(|p| self.slid.get(p).copied().unwrap_or(false)) {
                    self.rt.motion.flying[f].1 = self.nodes[i].local;
                    // A growth row's instant vertical place would land the whole flight.
                    let la = if let Some(&anim) = self.nodes[i].matched_motion.as_deref() {
                        LayoutAnim::new(anim)
                    } else if layout_anim.x == Anim::INSTANT || layout_anim.y == Anim::INSTANT {
                        LayoutAnim::new(anim_l)
                    } else {
                        layout_anim
                    };
                    let [drawn, speed] = self.rt.motion.launches_mut().restart(&self.rt.scene, id);
                    self.rt.scene.retarget_drawn(id, scene_rect, la.screen(), drawn, speed);
                }
            } else if !live_rect {
                // Springing to a new place, it slides from where it was drawn: a flight
                // under it, headed for its target, lands or re-aims.
                let was = self.rt.scene.store().target(id, prop::FRAME).or_else(|| self.rt.scene.get(id, prop::FRAME));
                // An anchored overlay's drawn (x, y) comes from its anchor in `anchored_inh_at`,
                // never from `prop::FRAME`. When size (w, h) is unchanged and not already
                // animating, land immediately so a commit after scroll neither starts a phantom
                // frame spring (marking descendants `ANCESTOR_ANIMATED`) nor sets `self.slid[i]`.
                let frame_anim = if self.nodes[i].above.is_some()
                    && !self.rt.scene.store().is_animating(id, prop::FRAME)
                    && was.is_some_and(|r| r.w == scene_rect.w && r.h == scene_rect.h)
                {
                    LayoutAnim::INSTANT
                } else {
                    layout_anim
                };
                let ry = if self.fit_ride != 0.0 && (i == 0 || rides_i) { self.fit_ride } else { 0.0 };
                if was.is_some_and(|r| {
                    (frame_anim.x != Anim::INSTANT && r.x != scene_rect.x)
                        || (frame_anim.y != Anim::INSTANT && if ry == 0.0 {
                            r.y != scene_rect.y
                        } else {
                            ((r.y + r.h * ry) - (scene_rect.y + scene_rect.h * ry)).abs() > 1e-4
                        })
                }) {
                    if self.slid.is_empty() { self.slid.resize(self.nodes.len(), false); }
                    self.slid[i] = true;
                }
                if self.fit_ride != 0.0 && (i == 0 || rides_i) && let Some(prev) = was && prev.h != scene_rect.h {
                    if self.parent_dh.is_empty() { self.parent_dh.resize(self.nodes.len(), 0.0); }
                    self.parent_dh[i] = scene_rect.h - prev.h;
                }
                self.rt.scene.set_frame(id, scene_rect, frame_anim);
            }
            let quiet = (lands && !riding) || out_of_sight;
            let joins = self.live_row.is_some_and(|(_, row)| row.joins) && !self.nodes[i].instant_changes;
            self.rt.set_or_anim(id, prop::RADIUS, Corners(self.nodes[i].vis.radii()), spring_l, (lands && !riding && !joins) || out_of_sight);
            if owned.has(crate::live::Property::Opacity) {
                // The live source owns this property, including across unrelated commits.
            } else if !quiet && let Some(&anim) = self.nodes[i].opacity_motion.as_deref() {
                // Only a new target: an anim with its own velocity would restart each commit,
                // and would run on an element that mounted where it rests.
                let rest = self.rt.scene.store().target(id, prop::OPACITY).or_else(|| self.rt.scene.get(id, prop::OPACITY));
                if rest != Some(self.nodes[i].vis.opacity) {
                    self.rt.scene.animate(id, prop::OPACITY, self.nodes[i].vis.opacity, anim);
                }
            } else {
                self.rt.set_or_anim(id, prop::OPACITY, self.nodes[i].vis.opacity, spring_l, quiet);
            }
        }
        let rest_quiet = (lands && !riding) || !was_present || was_exiting || self.rt.reduced_motion;
        let shift = self.nodes[i].vis.offset;
        if !self.slid.is_empty() && self.nodes[i].parent.is_some_and(|p| self.slid[p]) { self.slid[i] = true; }
        // A moving sequence plays on top of `El::offset` and `El::rotate`; between plays they
        // aim at its resting pose so a change still springs (`step_loops_into_scene`). While
        // the sequence actively plays, `step_loops_into_scene` owns both channels so an
        // unrelated commit doesn't start a spring back toward `rest`.
        let sequence_rest = match self.nodes[i].looping.as_deref().map(|l| l.kind) {
            Some(rune_motion::LoopKind::Sequence(q)) if q.moves() => Some(q.rest()),
            _ => None,
        };
        let sequence_playing = sequence_rest.is_some()
            && !self.rt.reduced_motion
            && self.rt.motion.loop_active(id, self.rt.scene.store().node_time(id));
        if (self.nodes[i].looping.is_none() || (sequence_rest.is_some() && !sequence_playing)) && !owned.has(crate::live::Property::Offset)
            && (shift != [0.0; 2] || reorder_jump != 0.0 || (was_present && self.rt.scene.store().has(id, prop::OFFSET)))
        {
            let lift = sequence_rest.map_or([0.0; 2], |b| b.translate);
            let to = rune_motion::Vec2::new(shift[0] + lift[0], shift[1] + lift[1]);
            if rest_quiet && reorder_jump == 0.0 {
                self.rt.scene.set(id, prop::OFFSET, to);
            } else if self.rt.scene.store().target(id, prop::OFFSET).unwrap_or(rune_motion::Vec2::ZERO) != to {
                if row_jump != 0.0 {
                    // The row starts from where it was drawn: a reordered row that drops its
                    // offset slides into its new place.
                    let now = self.rt.scene.get(id, prop::OFFSET).unwrap_or(rune_motion::Vec2::ZERO);
                    self.rt.scene.set(id, prop::OFFSET, rune_motion::Vec2::new(now.x, now.y + row_jump));
                    if self.slid.is_empty() { self.slid.resize(self.nodes.len(), false); }
                    self.slid[i] = true;
                }
                self.rt.scene.animate(id, prop::OFFSET, to, self.nodes[i].vis.offset_motion.as_deref().copied().unwrap_or_else(|| spring_l.into()));
            } else if reorder_jump != 0.0 {
                self.rt.slide_reordered(id, reorder_jump, to, anim_l);
                if self.slid.is_empty() { self.slid.resize(self.nodes.len(), false); }
                self.slid[i] = true;
            }
        }
        // Held at its landing width, it starts where its anchor child was drawn.
        if let Some(&(_, dx)) = self.holds.iter().find(|h| h.0 == i)
            && self.nodes[i].looping.is_none()
            && !owned.has(crate::live::Property::Offset)
        {
            let now = self.rt.scene.get(id, prop::OFFSET).unwrap_or(rune_motion::Vec2::ZERO);
            self.rt.scene.set(id, prop::OFFSET, rune_motion::Vec2::new(now.x + dx, now.y));
            self.rt.scene.animate(id, prop::OFFSET, rune_motion::Vec2::new(shift[0], shift[1]), self.nodes[i].vis.offset_motion.as_deref().copied().unwrap_or_else(|| spring_l.into()));
            if self.slid.is_empty() { self.slid.resize(self.nodes.len(), false); }
            self.slid[i] = true;
        }
        self.nodes[i].group_fade = set_group_rest(&mut self.rt.scene, id, self.nodes[i].vis.group_opacity, self.nodes[i].opacity_motion.as_deref().copied(), spring_l, rest_quiet);
        let k = self.nodes[i].static_scale;
        let prev_scale_track = old.map_or_else(
            || was_present && self.rt.scene.store().has(id, P_SCALE),
            |o| self.rt.tree.nodes[o].scale_track,
        );
        self.nodes[i].scale_track = k != 1.0 || prev_scale_track;
        if self.nodes[i].scale_track {
            let motion = self.nodes[i].vis.scale_motion.as_deref().copied();
            let anim = motion.unwrap_or_else(|| spring_l.into());
            let starting = !rest_quiet && anim.curve != rune_motion::Curve::Instant
                && self.rt.scene.store().target(id, P_SCALE) != Some(k);
            self.rt.snap_or_animate(id, P_SCALE, k, rest_quiet, 1.0, motion, spring_l);
            if starting && !owned.has(crate::live::Property::Scale) {
                let target = self.rt.scene.store().target(id, P_SCALE).unwrap_or(k);
                self.rt.paint.record_static_scale_target(id, target);
            }
        }
        let turn = self.nodes[i].vis.rotate + sequence_rest.map_or(0.0, |b| b.rotate);
        if !sequence_playing
            && !owned.has(crate::live::Property::Rotation)
            && (turn != 0.0 || (was_present && self.rt.scene.store().has(id, prop::ROTATION)))
        {
            self.rt.snap_or_animate(id, prop::ROTATION, turn, rest_quiet, 0.0, self.nodes[i].vis.rotate_motion.as_deref().copied(), spring_l);
        }
        // A joined row's neighbour only rounds its corner (above); its paint lands with the commit.
        let (instant, vis) = ((instant && !riding) || self.rt.enters_unseen(&self.nodes[..], &self.unseen, i), &self.nodes[i].vis);
        if !owned.has(crate::live::Property::Blur)
            && (vis.blur != 0.0 || (was_present && self.rt.scene.store().has(id, prop::BLUR)))
        {
            if !instant && was_present && let Some(&anim) = vis.blur_motion.as_deref() {
                self.rt.scene.animate(id, prop::BLUR, vis.blur, anim);
            } else { self.rt.set_or_anim(id, prop::BLUR, vis.blur, spring_l, instant || !was_present); }
        }
        let (prev_fill, prev_border, prev_text, prev_hover, prev_press, prev_cold) = match paint_tracks::prev_node(&self.rt.tree.nodes, &self.nodes[..], old, i) {
            Some(o) => (Some(o.vis.fill), Some(o.vis.border()), paint_tracks::text_color(o), Some(o.vis.hover()), Some(o.vis.press()), !o.vis.cold.is_empty()),
            None => (None, None, None, None, None, false),
        };
        let live_colors = owned.colors();
        if !live_colors.fill {
            paint_tracks::commit_paint(&mut self.rt.scene, id, P_FILL, prev_fill, vis.fill, spring_c, instant);
        }
        if vis.border_width() > 0.0 {
            let had_bottom = was_present && self.rt.scene.store().has(id, P_BORDER_BOTTOM);
            if vis.border_bottom.is_some() && !had_bottom
                && let Some(c) = self.rt.scene.get(id, P_BORDER).or(prev_border)
            {
                // A solid border's bottom springs into the gradient rather than jumping.
                self.rt.scene.set(id, P_BORDER_BOTTOM, c);
            }
            if !live_colors.border {
                paint_tracks::commit_paint(&mut self.rt.scene, id, P_BORDER, prev_border, vis.border(), spring_c, instant);
            }
            if vis.border_bottom.is_some() || had_bottom {
                self.rt.set_or_anim(id, P_BORDER_BOTTOM, vis.border_bottom.unwrap_or(vis.border()), spring_c, instant);
            }
        }
        if !live_colors.text && let Some(c) = paint_tracks::text_color(&self.nodes[i]) {
            paint_tracks::commit_paint(&mut self.rt.scene, id, P_TEXT, prev_text, c, spring_tc, instant);
        }
        if vis.cold.get().is_some_and(|c| c.icon.is_some()) && (vis.icon_turn != 0.0 || (was_present && self.rt.scene.store().has(id, P_ICON_TURN))) {
            if was_present && !self.rt.scene.store().has(id, P_ICON_TURN) {
                self.rt.scene.set(id, P_ICON_TURN, 0.0);
            }
            self.rt.set_or_anim(id, P_ICON_TURN, vis.icon_turn, spring_l, instant || !was_present);
        }
        if vis.hover().a > 0.0 || prev_hover.is_some_and(|h| h.a > 0.0) || (instant && was_present && self.rt.scene.store().has(id, P_HOVER_C)) {
            paint_tracks::commit_paint(&mut self.rt.scene, id, P_HOVER_C, prev_hover, vis.hover(), spring_c, instant);
        }
        if vis.press().a > 0.0 || prev_press.is_some_and(|p| p.a > 0.0) || (instant && was_present && self.rt.scene.store().has(id, P_PRESS_C)) {
            paint_tracks::commit_paint(&mut self.rt.scene, id, P_PRESS_C, prev_press, vis.press(), spring_c, instant);
        }
        if !vis.cold.is_empty() || prev_cold {
            paint_tracks::commit_cold_paint(&mut self.rt.scene, &self.rt.tree.nodes, id, vis, old, live_colors, spring_c, spring_l, instant);
        }

        // Streaming word reveal.
        if let Some(spec) = &self.nodes[i].text
            && spec.reveal >= 0.0
        {
            let content = spec.content.as_str();
            let now = if time_scaled { self.rt.scene.store().node_time(id) } else { now };
            let fade = if self.rt.reduced_motion { spec.reveal.min(0.15) } else { spec.reveal };
            let snapped = (tx.commit.snaps() && !matches!(tx.commit, Commit::Unprompted)) || first || concealing || self.rt.enters_unseen(&self.nodes[..], &self.unseen, i);
            self.rt.motion.commit_reveal(id, content, fade, now, time_scaled, was_present, snapped, tx.unprompted, self.nodes[i].virtual_mount, self.rt.reduced_motion);
        }
    }
}
