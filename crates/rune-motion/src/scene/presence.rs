//! Structure and presence: nodes mount, enter, leave and revive, and the presence progress
//! that blends a node's transition effect toward identity. Each change is one `phase::step`,
//! carried out here in the order it asks for.
use super::*;

impl Scene {
    /// A keyed node appears. On `Mount::Animated` it enters with its transition's insertion
    /// effect; on `Mount::Initial` (or under an entering ancestor when it uses only the plain
    /// default fade, or under an exiting ancestor) it rides without playing its own entrance.
    /// A child with its own entrance (scale, offset, blur, reveal, draw, a delay, or a custom
    /// opacity window) still plays it when its parent mounts in the same commit; if an entering
    /// ancestor is already fading in below half presence, an un-delayed child without a custom
    /// opacity curve or window drops its own fade so nested fades do not multiply.
    /// If the key is still exiting, `Mount::Animated` revives it from exactly where it is and
    /// `Mount::Initial` lands it present, at rest on `spec.frame`.
    pub fn insert(&mut self, id: NodeId, spec: NodeSpec, mount: Mount) {
        self.insert_delayed(id, spec, mount, 0.0);
    }

    /// Returns the internal node slot for `id` if mounted in this scene, allowing tree-order
    /// callers to pass it directly to [`Self::insert_resting_child`] for descendants.
    #[inline]
    pub fn slot_of(&self, id: NodeId) -> Option<u32> {
        self.index.get(&id.0).copied()
    }

    /// Fast-path mount for a brand-new resting node (`Mount::Initial`, `delay = 0.0`) whose parent
    /// slot hint in [`Scene`] is already known from [`Self::slot_of`] or an earlier call, returning
    /// the newly allocated slot `u32` for descendants.
    ///
    /// `parent_slot` is validated against `parent`'s [`NodeId`] (falling back to an index lookup on
    /// mismatch) so free-list reuse or compaction can never alias another parent. Produces
    /// bit-for-bit identical [`Scene`] state to [`Self::insert_delayed`] with `Mount::Initial` and
    /// `delay = 0.0`, followed by [`Self::set_ride_trailing`] and [`Self::set_ride_vertical`]. If
    /// `id` is already mounted or a custom transition mounts while another presence transition is
    /// active, falls back to [`Self::insert_delayed`].
    #[allow(clippy::too_many_arguments)]
    pub fn insert_resting_child(
        &mut self,
        id: NodeId,
        parent: Option<NodeId>,
        parent_slot: Option<u32>,
        frame: Rect,
        opacity: f32,
        radius: Corners,
        fill: Color,
        transition: Option<Transition>,
        ride_trailing: bool,
        ride_vertical: f32,
    ) -> u32 {
        let parent = self.resolve_active_parent(parent, parent_slot);
        if transition.is_some() && self.presences.live_len() > 0 {
            return self.insert_resting_fallback(
                id,
                parent,
                frame,
                opacity,
                radius,
                fill,
                transition,
                ride_trailing,
                ride_vertical,
            );
        }
        let inserted = if self.index.contains_key(&id.0) {
            None
        } else {
                self.mutation_gen = self.mutation_gen.wrapping_add(1);
                self.presence_gen = self.presence_gen.wrapping_add(1);
                let (transition_id, presence, custom_anchor, custom_reveal) = match transition {
                    None => (
                        self.transitions.intern_default_fresh(id),
                        PresenceSlot::LandedTransition,
                        None,
                        None,
                    ),
                    Some(t) => {
                        let tid = self.transitions.intern(id, t);
                        let ins = t.insertion.kit_rules(false);
                        let pres = if storage::fx_bits_eq(&phase::fx_of(&ins), &phase::FX_ID) {
                            PresenceSlot::LandedIdentity
                        } else {
                            PresenceSlot::LandedTransition
                        };
                        let anc = (!is_default_anchor(ins.anchor)).then_some(ins.anchor);
                        (tid, pres, anc, ins.reveal)
                    }
                };
                let visual = self.visuals.intern_fresh(id, radius, fill);
                let mut node = Node {
                    id,
                    parent,
                    first_child: NONE,
                    last_child: NONE,
                    next_sibling: NONE,
                    prev_sibling: NONE,
                    frame,
                    opacity,
                    transition: transition_id,
                    visual,
                    presence,
                    generation: 0,
                    hot_slot: NONE,
                    track_mask: 0,
                    node_flags: FLAG_ALIVE,
                    world: Rect::ZERO,
                    origin: Vec2::ZERO,
                    last: LastPose::NONE,
                };
                if ride_trailing {
                    node.set_ride_trailing(true);
                }
                let birth = self.alloc_birth();
                let i = match self.free.pop() {
                    Some(i) => {
                        self.nodes[i as usize] = node;
                        self.rests[i as usize] = REST_ZERO;
                        self.node_births[i as usize] = birth;
                        i
                    }
                    None => {
                        self.nodes.push(node);
                        self.rests.push(REST_ZERO);
                        self.node_births.push(birth);
                        (self.nodes.len() - 1) as u32
                    }
                };
                // Link as the last child (siblings keep insertion order).
                let tail = if parent == NONE { self.root_tail } else { self.nodes[parent as usize].last_child };
                self.nodes[i as usize].prev_sibling = tail;
                if tail == NONE {
                    if parent == NONE {
                        self.root_head = i;
                    } else {
                        self.nodes[parent as usize].first_child = i;
                    }
                } else {
                    self.nodes[tail as usize].next_sibling = i;
                }
                if parent == NONE {
                    self.root_tail = i;
                } else {
                    self.nodes[parent as usize].last_child = i;
                }
                debug_assert_eq!(self.active_ext.get(i as usize).copied().unwrap_or(SCENE_NONE), SCENE_NONE);
                self.index.insert(id.0, i);
                Some((i, custom_anchor, custom_reveal))
        };
        let Some((i, custom_anchor, custom_reveal)) = inserted else {
            return self.insert_resting_fallback(
                id,
                parent,
                frame,
                opacity,
                radius,
                fill,
                transition,
                ride_trailing,
                ride_vertical,
            );
        };
        if let Some(a) = custom_anchor {
            self.set_node_anchor(i as usize, a);
        }
        if custom_reveal.is_some() {
            self.set_node_reveal(i as usize, custom_reveal);
        }
        let rv = if ride_vertical.is_finite() { ride_vertical.clamp(0.0, 1.0) } else { 0.0 };
        if rv != 0.0 {
            self.set_node_ride_vertical(i as usize, rv);
        }
        self.order_dirty = true;
        self.mark_dirty(i as usize);
        self.bind_existing_store_tracks(i as usize);
        if self.node_track(i as usize, prop::PRESENCE.id).is_some() {
            self.track_set(i as usize, prop::PRESENCE, 1.0);
        }
        i
    }

    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn insert_resting_fallback(
        &mut self,
        id: NodeId,
        parent: u32,
        frame: Rect,
        opacity: f32,
        radius: Corners,
        fill: Color,
        transition: Option<Transition>,
        ride_trailing: bool,
        ride_vertical: f32,
    ) -> u32 {
        let mut spec = NodeSpec::new(frame).opacity(opacity).radius(radius).fill(fill);
        if parent != NONE {
            spec = spec.parent(self.nodes[parent as usize].id);
        }
        if let Some(t) = transition {
            spec = spec.transition(t);
        }
        self.insert_delayed(id, spec, Mount::Initial, 0.0);
        self.set_ride_trailing(id, ride_trailing);
        self.set_ride_vertical(id, ride_vertical);
        self.index.get(&id.0).copied().unwrap_or(NONE)
    }

    /// [`insert`](Self::insert), with a new node's entrance held `delay` seconds of its own
    /// clock: it waits whole at its insertion effect (offset, scale, blur, opacity and reveal
    /// together), then plays the entrance on the transition's enter spring. A node that mounts
    /// at once, rides an exiting ancestor or revives mid-exit ignores the delay, and
    /// [`land_waiting`](Self::land_waiting) lands it. Removed while it waits, it unmounts at
    /// once if its insertion effect is invisible, or else leaves from that effect.
    pub fn insert_delayed(&mut self, id: NodeId, spec: NodeSpec, mount: Mount, delay: f32) {
        self.bump_mutation_gen();
        if let Some(i) = self.active_or_promote(id) {
            self.set_node_transition(i, spec.transition);
            let exiting = self.presence_exiting(i);
            if exiting && mount == Mount::Initial {
                self.present_now(i);
                // Also lands motion toward an unchanged frame and ends screen travel.
                self.set_frame(id, spec.frame, LayoutAnim::INSTANT);
                return;
            }
            if exiting {
                if self.exit_waiting(i) {
                    self.present_now(i);
                } else {
                    self.revive(i);
                }
            }
            if self.nodes[i].frame != spec.frame && !self.nodes[i].has_path() {
                self.set_frame(id, spec.frame, LayoutAnim::new(crate::tokens::REFLOW));
            }
            return;
        }
        self.bump_presence_gen();
        // A parent removed since the app asked to insert: the node roots, as it would have on
        // its own, rather than aborting the app for a stale id.
        let parent = match spec.parent.and_then(|p| self.active_or_promote(p)) {
            Some(i) => i as u32,
            None => NONE,
        };
        // A plain-fade child rides an entering ancestor that is still mostly to come (< 0.5
        // presence), walking past parents that rode in themselves so nested default fades do not
        // multiply. Past half its entrance (and in the ~0.7 s presence tail after it has visibly
        // arrived), riding would pop the child in, so it fades in on its own.
        // A child with its own entrance (scale, offset, blur, reveal, draw, custom opacity window,
        // or delay) still plays that entrance when its parent mounts in the same commit; only an
        // exiting ancestor suppresses it. If an entering ancestor is already fading in below half
        // presence, an un-delayed child without a custom opacity curve or window drops its own
        // fade so nested fades do not multiply (and under Reduce Motion rides that fade outright).
        let base_enter = if !self.transition_motion.is_empty()
            && let Some(&(enter, _)) = self.transition_motion.get(&id.0)
        {
            enter
        } else {
            Anim::from(spec.transition.springs.enter)
        };
        let base_fx_enter = if !self.transition_opacity_motion.is_empty() {
            self.transition_opacity_motion.get(&id.0).map(|&(enter, _)| enter)
        } else {
            None
        };
        let base_delay = if base_enter.delay.is_finite() { base_enter.delay.max(0.0) } else { 0.0 };
        let base_fx_delay = base_fx_enter.map_or(0.0, |a| if a.delay.is_finite() { a.delay.max(0.0) } else { 0.0 });
        let extra_delay = if delay.is_finite() { delay.max(0.0) } else { 0.0 };
        let total_delay = base_delay + extra_delay;
        let has_delay = total_delay > 0.0 || base_fx_delay > 0.0;
        let mut ins = spec.transition.insertion.kit_rules(false);
        let plain = !has_delay
            && ins.is_opacity_only()
            && ins.opacity == 0.0
            && ins.opacity_window == (0.0, 1.0);
        let reduced = self.store.reduced_motion();
        let mut rides_parent = false;
        let mut ancestor_fading = false;
        let mut a = parent;
        while a != NONE {
            match self.nodes[a as usize].presence {
                PresenceSlot::LandedIdentity | PresenceSlot::LandedTransition => a = self.nodes[a as usize].parent,
                PresenceSlot::Active(idx) => match *self.presences.get(idx) {
                    Presence::Present { .. } => a = self.nodes[a as usize].parent,
                    Presence::Entering { at0, at1 } => {
                        let p = self.presence_now(a as usize);
                        let p_fx = self.presence_opacity_now(a as usize, p);
                        let early = p.min(p_fx) < 0.5;
                        if plain {
                            rides_parent = early;
                            break;
                        }
                        if early
                            && p_fx < 0.5
                            && at0[0] < 1.0
                            && at0[0] <= ins.opacity
                            && sample_fx_split(&at0, &at1, p, p_fx, reduced)[0] < 0.5
                        {
                            ancestor_fading = true;
                        }
                        a = self.nodes[a as usize].parent;
                    }
                    Presence::Exiting { .. } => {
                        rides_parent = true;
                        break;
                    }
                },
            }
        }
        if !plain
            && !rides_parent
            && ancestor_fading
            && !has_delay
            && base_fx_enter.is_none()
            && ins.opacity < 1.0
            && ins.opacity_window == (0.0, 1.0)
        {
            ins.opacity = 1.0;
            if reduced {
                rides_parent = true;
            }
        }
        // An entrance that changes nothing on screen (an identity insertion) has nothing to play.
        let animate = mount == Mount::Animated && !rides_parent && !ins.shows_nothing();
        let mut entrance = Anim { delay: total_delay, ..base_enter };
        if !ins.is_opacity_only() {
            entrance.preserve_reduced_easing = false;
        }
        let fx_entrance = base_fx_enter.map(|base_fx| {
            let mut a = Anim { delay: base_fx_delay + extra_delay, ..base_fx };
            if !ins.is_opacity_only() {
                a.preserve_reduced_easing = false;
            }
            a
        });
        let mut generation = 0;
        let mut presence = Presence::LANDED;
        let acts = phase::step(&mut presence, &mut generation, PhaseEvent::Mount { ins, animate, entrance, fx_entrance });
        let transition = self.transitions.intern(id, spec.transition);
        let visual = self.visuals.intern(id, spec.radius, spec.fill);
        let presence = self.alloc_presence_slot(presence, transition, id);
        let node = Node {
            id,
            parent,
            first_child: NONE,
            last_child: NONE,
            next_sibling: NONE,
            prev_sibling: NONE,
            frame: spec.frame,
            opacity: spec.opacity,
            transition,
            visual,
            presence,
            generation,
            hot_slot: NONE,
            track_mask: 0,
            node_flags: FLAG_ALIVE,
            world: Rect::ZERO,
            origin: Vec2::ZERO,
            last: LastPose::NONE,
        };
        let birth = self.alloc_birth();
        let i = match self.free.pop() {
            Some(i) => {
                self.nodes[i as usize] = node;
                self.rests[i as usize] = REST_ZERO;
                self.node_births[i as usize] = birth;
                i
            }
            None => {
                self.nodes.push(node);
                self.rests.push(REST_ZERO);
                self.node_births.push(birth);
                (self.nodes.len() - 1) as u32
            }
        };
        if !is_default_anchor(ins.anchor) {
            self.set_node_anchor(i as usize, ins.anchor);
        }
        if ins.reveal.is_some() {
            self.set_node_reveal(i as usize, ins.reveal);
        }
        // Link as the last child (siblings keep insertion order).
        let tail = if parent == NONE { self.root_tail } else { self.nodes[parent as usize].last_child };
        self.nodes[i as usize].prev_sibling = tail;
        if tail == NONE {
            if parent == NONE { self.root_head = i; } else { self.nodes[parent as usize].first_child = i; }
        } else {
            self.nodes[tail as usize].next_sibling = i;
        }
        if parent == NONE { self.root_tail = i; } else { self.nodes[parent as usize].last_child = i; }
        debug_assert_eq!(self.active_ext.get(i as usize).copied().unwrap_or(SCENE_NONE), SCENE_NONE);
        self.index.insert(id.0, i);
        self.order_dirty = true;
        self.mark_dirty(i as usize);
        self.bind_existing_store_tracks(i as usize);
        self.apply(i as usize, acts);
    }

    /// A present node's transition from its latest render: the removal effect and exit spring it
    /// leaves with, and how it enters if it revives. An entrance already running keeps its look;
    /// an exiting node keeps the transition it is leaving with.
    pub fn set_transition(&mut self, id: NodeId, transition: Transition) {
        if let Some(slot) = self.slot_ref(id) {
            self.set_transition_slot(slot, transition);
        }
    }

    /// Direct-index [`Self::set_transition`] via an [`ExternalSlot`], skipping `SceneIndex`.
    #[inline]
    pub fn set_transition_by_slot(&mut self, slot: ExternalSlot, transition: Transition) {
        if let Some(slot_ref) = self.slot_ref_by_ext(slot) {
            self.set_transition_slot(slot_ref, transition);
        }
    }

    fn set_transition_slot(&mut self, slot: SlotRef, transition: Transition) {
        match slot {
            SlotRef::Active(i) => {
                if !self.presence_exiting(i) {
                    self.set_node_transition(i, transition);
                }
            }
            SlotRef::Resting(r) => self.set_resting_transition(r, transition),
        }
    }

    /// Overrides the enter and exit curves for `id`'s presence transitions, accepting any
    /// [`Anim`] (including timed curves) in place of [`Transition::springs`].
    ///
    /// Call before [`insert`](Self::insert) / [`insert_delayed`](Self::insert_delayed) so the
    /// initial entrance uses `enter`, or on a present node so its next exit or revive uses them.
    /// An entrance or exit already running is left undisturbed. Reduce Motion continues to apply
    /// to presence tracks as usual; chain
    /// [`AnimExt::preserve_reduced_easing`](crate::AnimExt::preserve_reduced_easing) on `enter` to
    /// keep a monotonic tween easing on an opacity-only entrance (still capped at 0.18 s). Exits
    /// and non-opacity-only entrances always reduce via
    /// [`PropClass::reduce`](crate::PropClass::reduce).
    ///
    /// ```
    /// use rune_motion::{Curve, Easing, Mount, NodeId, NodeSpec, Rect, Scene, Transition};
    ///
    /// let mut scene = Scene::new();
    /// let id = NodeId(1);
    /// scene.set_transition_motion(
    ///     id,
    ///     Curve::tween(0.16, Easing::EASE_OUT),
    ///     Curve::tween(0.11, Easing::EASE_IN),
    /// );
    /// scene.insert(id, NodeSpec::new(Rect::new(0.0, 0.0, 100.0, 40.0)).transition(Transition::opacity()), Mount::Animated);
    /// ```
    pub fn set_transition_motion(&mut self, id: NodeId, enter: impl Into<Anim>, exit: impl Into<Anim>) {
        self.transition_motion.insert(id.0, (enter.into(), exit.into()));
    }

    /// Removes any curve override installed by [`set_transition_motion`](Self::set_transition_motion)
    /// for `id`, falling back to [`Transition::springs`].
    pub fn clear_transition_motion(&mut self, id: NodeId) {
        if !self.transition_motion.is_empty() {
            self.transition_motion.remove(&id.0);
        }
    }

    /// Overrides the enter and exit curves for `id`'s non-spatial transition effects (`opacity`,
    /// including [`Effect::opacity_window`], and `blur`), leaving spatial lanes (`scale`, `offset`,
    /// `offset_fraction`, `reveal`, and `draw`) on [`Transition::springs`] or
    /// [`set_transition_motion`](Self::set_transition_motion).
    ///
    /// Call before [`insert`](Self::insert) / [`insert_delayed`](Self::insert_delayed) so the
    /// initial entrance uses `enter`, or on a present node so its next exit or revive uses them.
    /// An entrance or exit already running is left undisturbed. Entrances stay in
    /// [`Phase::Entering`] until both spatial and effects tracks settle; exits retire once opacity
    /// drops below `1 / 255` (sampled from the effects track) or once both presence tracks settle.
    pub fn set_transition_opacity_motion(&mut self, id: NodeId, enter: impl Into<Anim>, exit: impl Into<Anim>) {
        self.transition_opacity_motion.insert(id.0, (enter.into(), exit.into()));
    }

    /// Removes any effects curve override installed by
    /// [`set_transition_opacity_motion`](Self::set_transition_opacity_motion) for `id`, so future
    /// phases fall back to the spatial presence curve.
    pub fn clear_transition_opacity_motion(&mut self, id: NodeId) {
        if !self.transition_opacity_motion.is_empty() {
            self.transition_opacity_motion.remove(&id.0);
        }
    }

    pub(super) fn enter_opacity_anim(&self, i: usize) -> Option<Anim> {
        if !self.transition_opacity_motion.is_empty() {
            self.transition_opacity_motion.get(&self.nodes[i].id.0).map(|&(enter, _)| enter)
        } else {
            None
        }
    }

    pub(super) fn exit_opacity_anim(&self, i: usize) -> Option<Anim> {
        if !self.transition_opacity_motion.is_empty() {
            self.transition_opacity_motion.get(&self.nodes[i].id.0).map(|&(_, exit)| exit)
        } else {
            None
        }
    }

    #[inline]
    pub(super) fn presence_opacity_track(&self, i: usize) -> Option<TrackId> {
        if self.presence_opacity_tracks.is_empty() {
            None
        } else {
            self.presence_opacity_tracks.get(&self.nodes[i].id.0).copied()
        }
    }

    #[inline]
    pub(super) fn presence_opacity_value(&self, i: usize, spatial_p: f32) -> f32 {
        self.presence_opacity_track(i)
            .and_then(|t| self.store.values_of(t))
            .map_or(spatial_p, |v| v[0])
    }

    #[inline]
    pub(super) fn presence_opacity_now(&self, i: usize, spatial_p: f32) -> f32 {
        self.presence_opacity_track(i)
            .and_then(|t| self.sample(t))
            .map_or(spatial_p, |(x, _)| x[0])
    }

    pub(super) fn enter_anim(&self, i: usize) -> Anim {
        if !self.transition_motion.is_empty()
            && let Some(&(enter, _)) = self.transition_motion.get(&self.nodes[i].id.0)
        {
            enter
        } else {
            Anim::from(self.node_transition(i).springs.enter)
        }
    }

    pub(super) fn exit_anim(&self, i: usize) -> Anim {
        if !self.transition_motion.is_empty()
            && let Some(&(_, exit)) = self.transition_motion.get(&self.nodes[i].id.0)
        {
            exit
        } else {
            Anim::from(self.node_transition(i).springs.exit)
        }
    }

    /// The app removed a keyed node. It stays drawn, plays its removal effect on the exit curve,
    /// and is reported in `exited` only once its presence has settled at 0 (opacity 0).
    pub fn remove(&mut self, id: NodeId) {
        self.remove_delayed(id, 0.0);
    }

    /// [`remove`](Self::remove), with a present node's exit held `delay` seconds of its own clock:
    /// it stays whole at rest (offset, scale, blur, opacity and reveal at identity), then plays
    /// its removal effect on the exit curve as if removed when the delay ended. Non-positive or
    /// non-finite delays start at once. A node already exiting is left undisturbed, a node still
    /// entering ignores the delay so it does not freeze mid-entrance, and re-inserting while it
    /// waits cancels the exit cleanly.
    pub fn remove_delayed(&mut self, id: NodeId, delay: f32) {
        let Some(i) = self.active_or_promote(id) else { return };
        if self.presence_exiting(i) {
            return;
        }
        self.bump_mutation_gen();
        let p = self.presence_now(i);
        let p_fx = self.presence_opacity_now(i, p);
        let rem = self.node_transition(i).removal.kit_rules(true);
        let extra_delay = if self.presence_entering(i) || !delay.is_finite() {
            0.0
        } else {
            delay.max(0.0)
        };
        let mut exit = self.exit_anim(i);
        let base_delay = if exit.delay.is_finite() { exit.delay.max(0.0) } else { 0.0 };
        exit.delay = base_delay + extra_delay;
        exit.preserve_reduced_easing = false;
        let fx_exit = match self.exit_opacity_anim(i) {
            Some(mut a) => {
                let base_fx_delay = if a.delay.is_finite() { a.delay.max(0.0) } else { 0.0 };
                a.delay = base_fx_delay + extra_delay;
                a.preserve_reduced_easing = false;
                Some(a)
            }
            None => self.presence_opacity_track(i).map(|_| exit),
        };
        let acts = self.phase_step(i, PhaseEvent::Exit { p, p_fx, rem, exit, fx_exit });
        self.apply(i, acts);
    }

    /// True while an exiting node's delayed exit has not started moving yet.
    fn exit_waiting(&self, i: usize) -> bool {
        let Some(t) = self.node_track(i, prop::PRESENCE.id) else { return false };
        if !self.store.is_waiting_to_start(t) {
            return false;
        }
        self.presence_opacity_track(i).is_none_or(|fx| self.store.is_waiting_to_start(fx))
    }

    /// The app removed a keyed node with no exit: it and its subtree unmount now and are reported
    /// in the next frame's `exited`.
    pub fn unmount(&mut self, id: NodeId) {
        match self.slot_ref(id) {
            Some(SlotRef::Active(i)) => self.remove_now(i),
            Some(SlotRef::Resting(r)) => self.remove_resting_node(r),
            None => {}
        }
    }

    /// An entering node is present at once, its entrance landed: one nobody saw run.
    pub fn enter_now(&mut self, id: NodeId) {
        if let Some(i) = self.slot(id)
            && self.presence_entering(i)
        {
            self.present_now(i);
        }
    }

    /// An entering node that hasn't started to show (a delayed entrance still waiting) is
    /// present at once. One already under way keeps going.
    pub fn land_waiting(&mut self, id: NodeId) {
        if let Some(i) = self.slot(id)
            && self.presence_entering(i)
        {
            let p = self.presence_now(i);
            if p < 1e-3 && self.presence_opacity_now(i, p) < 1e-3 {
                self.present_now(i);
            }
        }
    }

    /// A present node enters again from nothing, as if just mounted: one nobody saw that a
    /// change brings into view.
    pub fn reenter(&mut self, id: NodeId) {
        if let Some(i) = self.active_or_promote(id)
            && self.presence_resting(i)
        {
            self.bump_mutation_gen();
            self.track_set(i, prop::PRESENCE, 0.0);
            if self.presence_opacity_track(i).is_some() || self.enter_opacity_anim(i).is_some() {
                self.track_set(i, prop::PRESENCE_OPACITY, 0.0);
            }
            self.revive(i);
        }
    }

    fn revive(&mut self, i: usize) {
        let p = self.presence_now(i);
        let p_fx = self.presence_opacity_now(i, p);
        let ins = self.node_transition(i).insertion.kit_rules(false);
        let mut entrance = self.enter_anim(i);
        if !ins.is_opacity_only() {
            entrance.preserve_reduced_easing = false;
        }
        let fx_entrance = self
            .enter_opacity_anim(i)
            .or_else(|| self.presence_opacity_track(i).map(|_| entrance))
            .map(|mut a| {
                if !ins.is_opacity_only() {
                    a.preserve_reduced_easing = false;
                }
                a
            });
        let acts = self.phase_step(i, PhaseEvent::Revive { p, p_fx, ins, entrance, fx_entrance });
        self.apply(i, acts);
    }

    /// An exiting node is present again at once: no presence effect, nothing left to settle.
    fn present_now(&mut self, i: usize) {
        let ins = self.node_transition(i).insertion.kit_rules(false);
        let acts = self.phase_step(i, PhaseEvent::Land { ins });
        self.apply(i, acts);
    }

    fn presence_now(&self, i: usize) -> f32 {
        self.node_track(i, prop::PRESENCE.id).and_then(|t| self.sample(t)).map_or(1.0, |(x, _)| x[0])
    }

    fn scale_inherited_velocity(&self, track: Option<TrackId>, mut anim: Anim, scale: f32) -> Anim {
        if scale == 1.0 || anim.velocity != crate::curve::Velocity::Inherit {
            return anim;
        }
        let v = track.and_then(|t| self.sample(t)).map_or(0.0, |(_, v)| v[0]);
        let scaled = v * scale;
        anim.velocity = if scaled == 0.0 || !scaled.is_finite() {
            crate::curve::Velocity::Zero
        } else {
            crate::curve::Velocity::Uniform(scaled)
        };
        anim
    }

    /// Carries out what a phase change asked for, in order.
    pub(super) fn apply(&mut self, i: usize, acts: phase::Acts) {
        let id = self.nodes[i].id;
        for act in acts {
            match act {
                Act::Land(v) => self.track_set(i, prop::PRESENCE, v),
                Act::LandFx(v) => self.track_set(i, prop::PRESENCE_OPACITY, v),
                Act::LandFxIfTracked(v) => {
                    if self.presence_opacity_track(i).is_some() {
                        self.track_set(i, prop::PRESENCE_OPACITY, v);
                    }
                }
                Act::LandIfNeeded(v) => {
                    if !self.at_base(i, prop::PRESENCE, v) {
                        self.track_set(i, prop::PRESENCE, v);
                    }
                }
                Act::Ensure => self.ensure_prop(i, prop::PRESENCE),
                Act::EnsureFx(seed) => {
                    if !self.has_track(i, prop::PRESENCE_OPACITY) {
                        self.track_set(i, prop::PRESENCE_OPACITY, seed);
                    }
                }
                Act::Run { target, anim } => self.track_animate(i, prop::PRESENCE, target, anim),
                Act::RunScaled { target, anim, vel_scale } => {
                    let anim = self.scale_inherited_velocity(self.node_track(i, prop::PRESENCE.id), anim, vel_scale);
                    self.track_animate(i, prop::PRESENCE, target, anim);
                }
                Act::RunFx { target, anim } => self.track_animate(i, prop::PRESENCE_OPACITY, target, anim),
                Act::RunFxScaled { target, anim, vel_scale } => {
                    let anim = self.scale_inherited_velocity(self.presence_opacity_track(i), anim, vel_scale);
                    self.track_animate(i, prop::PRESENCE_OPACITY, target, anim);
                }
                Act::Dirty => self.mark_dirty(i),
                Act::Anchor(a) => {
                    self.snapshot_anchor_before_change(i, a);
                    self.set_node_anchor(i, a);
                }
                Act::Reveal(r) => self.set_node_reveal(i, r),
                Act::Retire => {
                    if !self.nodes[i].is_retiring() {
                        self.nodes[i].set_retiring(true);
                        self.to_remove.push(i as u32);
                    }
                }
                Act::Unmount => self.remove_now(i),
                Act::Intent { bits, seconds } => self.intent(id, bits, seconds),
            }
        }
    }
}

#[cfg(test)]
#[path = "presence_tests.rs"]
mod tests;
