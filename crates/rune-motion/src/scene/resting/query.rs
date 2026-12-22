//! Read-only world-pose, [`Presented`], scroll-pose, resting-target, and base-property queries
//! over lazy [`super::RestingNode`] entries (zero allocation on typical tree depths).

use super::*;

/// Compact pose returned by [`Scene::rigid_child_pose_with_parent_origin`] for
/// `RigidTranslate` reconciliation without copying a 160-byte [`Presented`] for resting nodes.
/// When `is_resting` is `false`, callers fetch the full [`Presented`] via [`Scene::presented`].
#[derive(Clone, Copy, Debug)]
#[doc(hidden)]
pub struct RigidChildPose {
    pub rect: Rect,
    pub anchor: Vec2,
    pub opacity: f32,
    pub radius: Corners,
    pub fill: Color,
    pub flags: u32,
    pub has_rest: bool,
    pub is_resting: bool,
}

/// Compact pose summary of a materialized ancestor (active or resting) used to seed exact `f64`
/// world origins, rest offsets, cascaded intent bits, and settled-stationarity checks for an
/// external implicit-static descendant tier.
#[derive(Clone, Copy, Debug)]
#[doc(hidden)]
pub struct AncestorPose {
    pub origin: [f64; 2],
    pub rest: [f64; 2],
    pub anc_moving: bool,
    pub anc_intent: u32,
    pub settled_stationary: bool,
    pub is_active: bool,
    pub parent_id: NodeId,
}

impl Scene {
    /// Returns the exact root-space ancestor pose for `slot` when `slot` is bound to a presented
    /// active or resting node, or `None` when unbound or unpresented.
    #[inline]
    #[doc(hidden)]
    pub fn ancestor_pose_by_slot(&self, slot: ExternalSlot) -> Option<AncestorPose> {
        self.ancestor_pose_slot(self.slot_ref_by_ext(slot)?)
    }

    /// Returns the exact root-space ancestor pose for `id` when `id` is a presented active or
    /// resting node, or `None` when absent or unpresented.
    #[inline]
    #[doc(hidden)]
    pub fn ancestor_pose(&self, id: NodeId) -> Option<AncestorPose> {
        self.ancestor_pose_slot(self.slot_ref(id)?)
    }

    #[inline]
    fn ancestor_pose_slot(&self, slot: SlotRef) -> Option<AncestorPose> {
        match slot {
            SlotRef::Active(a) => {
                let n = &self.nodes[a];
                if !n.last.is_presented() {
                    return None;
                }
                let ar = &self.rests[a];
                let anc_intent = n.last.cascaded_intent_bits();
                let settled_stationary = self.is_active_pose_settled(a, n.id)
                    && anc_intent == 0
                    && ar.origin_x.to_bits() == ar.rest_x.to_bits()
                    && ar.origin_y.to_bits() == ar.rest_y.to_bits()
                    && ar.origin_x.is_finite()
                    && ar.origin_y.is_finite();
                Some(AncestorPose {
                    origin: [ar.origin_x, ar.origin_y],
                    rest: [ar.rest_x, ar.rest_y],
                    anc_moving: ar.moving,
                    anc_intent,
                    settled_stationary,
                    is_active: true,
                    parent_id: n.id,
                })
            }
            SlotRef::Resting(r) => {
                let pose = self.resting_world_pose(r)?;
                let rn = &self.resting.nodes[r];
                let anc_intent = if rn.ancestor_presented() { pose.anc_parent_intent } else { 0 };
                let settled_stationary = !pose.anc_moving
                    && anc_intent == 0
                    && pose.origin_x64.to_bits() == pose.rest_x64.to_bits()
                    && pose.origin_y64.to_bits() == pose.rest_y64.to_bits()
                    && pose.origin_x64.is_finite()
                    && pose.origin_y64.is_finite();
                Some(AncestorPose {
                    origin: [pose.origin_x64, pose.origin_y64],
                    rest: [pose.rest_x64, pose.rest_y64],
                    anc_moving: pose.anc_moving,
                    anc_intent,
                    settled_stationary,
                    is_active: false,
                    parent_id: rn.id,
                })
            }
        }
    }
    /// Accumulates only the unquantized root-space `(origin_x64, origin_y64)` of a presented
    /// resting node, avoiding `Rest`/flag loads and `rest_x/y` math when only origin is needed.
    #[inline]
    pub(in crate::scene) fn resting_world_origin_f64(&self, r: usize) -> Option<(f64, f64)> {
        let nodes = self.resting.nodes.as_slice();
        let rn = &nodes[r];
        if !self.resting.is_presented(rn) {
            return None;
        }
        match decode_slot(rn.parent) {
            None => Some((0.0 + f64::from(rn.frame.x), 0.0 + f64::from(rn.frame.y))),
            Some(SlotRef::Active(ap)) => {
                if !self.nodes[ap].last.is_presented() {
                    return None;
                }
                let ar = &self.rests[ap];
                Some((ar.origin_x + f64::from(rn.frame.x), ar.origin_y + f64::from(rn.frame.y)))
            }
            Some(SlotRef::Resting(pr)) => self.resting_world_origin_f64_chain(r as u32, pr as u32),
        }
    }

    #[inline(never)]
    fn resting_world_origin_f64_chain(&self, r: u32, first_parent: u32) -> Option<(f64, f64)> {
        let nodes = self.resting.nodes.as_slice();
        let mut stack = [0u32; 32];
        stack[0] = r;
        let mut len = 1usize;
        let mut overflow: Vec<u32> = Vec::new();
        let mut cur = first_parent;
        let active_anc = loop {
            if len < stack.len() {
                stack[len] = cur;
                len += 1;
            } else {
                overflow.push(cur);
            }
            match decode_slot(nodes[cur as usize].parent) {
                None => break None,
                Some(SlotRef::Active(ap)) => break Some(ap),
                Some(SlotRef::Resting(pr)) => cur = pr as u32,
            }
        };
        let (mut ox, mut oy) = match active_anc {
            None => (0.0, 0.0),
            Some(ap) => {
                if !self.nodes[ap].last.is_presented() {
                    return None;
                }
                let ar = &self.rests[ap];
                (ar.origin_x, ar.origin_y)
            }
        };
        if !overflow.is_empty() {
            for &slot in overflow.iter().rev() {
                let f = nodes[slot as usize].frame;
                ox += f64::from(f.x);
                oy += f64::from(f.y);
            }
        }
        for &slot in stack[..len].iter().rev() {
            let f = nodes[slot as usize].frame;
            ox += f64::from(f.x);
            oy += f64::from(f.y);
        }
        Some((ox, oy))
    }

    #[inline]
    pub(in crate::scene) fn resting_world_pose(&self, r: usize) -> Option<RestingPose> {
        let nodes = self.resting.nodes.as_slice();
        let rn = &nodes[r];
        if !self.resting.is_presented(rn) {
            return None;
        }
        match decode_slot(rn.parent) {
            None => {
                let fx = 0.0 + f64::from(rn.frame.x);
                let fy = 0.0 + f64::from(rn.frame.y);
                Some(RestingPose {
                    origin_x64: fx,
                    origin_y64: fy,
                    rest_x64: fx,
                    rest_y64: fy,
                    moving: false,
                    anc_moving: false,
                    anc_parent_intent: 0,
                })
            }
            Some(SlotRef::Active(ap)) => {
                let an = &self.nodes[ap];
                if !an.last.is_presented() {
                    return None;
                }
                let ar = &self.rests[ap];
                let fx = f64::from(rn.frame.x);
                let fy = f64::from(rn.frame.y);
                let ox = ar.origin_x + fx;
                let oy = ar.origin_y + fy;
                let (rx, ry, moving) = if ar.moving {
                    let rx = ar.rest_x + fx;
                    let ry = ar.rest_y + fy;
                    (rx, ry, (rx as f32) != (ox as f32) || (ry as f32) != (oy as f32))
                } else {
                    (ox, oy, false)
                };
                Some(RestingPose {
                    origin_x64: ox,
                    origin_y64: oy,
                    rest_x64: rx,
                    rest_y64: ry,
                    moving,
                    anc_moving: ar.moving,
                    anc_parent_intent: an.last.cascaded_intent_bits(),
                })
            }
            Some(SlotRef::Resting(pr)) => self.resting_world_pose_chain(r as u32, pr as u32),
        }
    }

    #[inline(never)]
    fn resting_world_pose_chain(&self, r: u32, first_parent: u32) -> Option<RestingPose> {
        let nodes = self.resting.nodes.as_slice();
        let mut stack = [0u32; 32];
        stack[0] = r;
        let mut len = 1usize;
        let mut overflow: Vec<u32> = Vec::new();
        let mut cur = first_parent;
        let mut intent_broken = false;
        let active_anc = loop {
            if len < stack.len() {
                stack[len] = cur;
                len += 1;
            } else {
                overflow.push(cur);
            }
            intent_broken |= !nodes[cur as usize].ancestor_presented();
            match decode_slot(nodes[cur as usize].parent) {
                None => break None,
                Some(SlotRef::Active(ap)) => break Some(ap),
                Some(SlotRef::Resting(pr)) => cur = pr as u32,
            }
        };
        let (mut ox, mut oy, mut rx, mut ry, anc_moving, anc_parent_intent) = match active_anc {
            None => (0.0, 0.0, 0.0, 0.0, false, 0),
            Some(ap) => {
                let an = &self.nodes[ap];
                if !an.last.is_presented() {
                    return None;
                }
                let ar = &self.rests[ap];
                let anc_intent = if intent_broken { 0 } else { an.last.cascaded_intent_bits() };
                (ar.origin_x, ar.origin_y, ar.rest_x, ar.rest_y, ar.moving, anc_intent)
            }
        };
        if anc_moving {
            if !overflow.is_empty() {
                for &slot in overflow.iter().rev() {
                    let f = nodes[slot as usize].frame;
                    let fx = f64::from(f.x);
                    let fy = f64::from(f.y);
                    ox += fx;
                    oy += fy;
                    rx += fx;
                    ry += fy;
                }
            }
            for &slot in stack[..len].iter().rev() {
                let f = nodes[slot as usize].frame;
                let fx = f64::from(f.x);
                let fy = f64::from(f.y);
                ox += fx;
                oy += fy;
                rx += fx;
                ry += fy;
            }
        } else {
            if !overflow.is_empty() {
                for &slot in overflow.iter().rev() {
                    let f = nodes[slot as usize].frame;
                    ox += f64::from(f.x);
                    oy += f64::from(f.y);
                }
            }
            for &slot in stack[..len].iter().rev() {
                let f = nodes[slot as usize].frame;
                ox += f64::from(f.x);
                oy += f64::from(f.y);
            }
            rx = ox;
            ry = oy;
        }
        let moving = anc_moving && ((rx as f32) != (ox as f32) || (ry as f32) != (oy as f32));
        Some(RestingPose {
            origin_x64: ox,
            origin_y64: oy,
            rest_x64: rx,
            rest_y64: ry,
            moving,
            anc_moving,
            anc_parent_intent,
        })
    }

    #[inline]
    fn build_presented_resting(
        &self,
        rn: &RestingNode,
        parent: Option<NodeId>,
        origin_x64: f64,
        origin_y64: f64,
        anc_parent_intent: u32,
    ) -> Presented {
        let disp = rn.display_frame();
        let shown = Rect::new(origin_x64 as f32, origin_y64 as f32, disp.w, disp.h);
        let (radius, fill) = self.visuals.get(rn.visual, rn.id);
        let fl = if rn.ancestor_presented() {
            flags::ANCESTOR_ANIMATED | (anc_parent_intent << 16)
        } else {
            flags::ANIMATED
        };
        Presented {
            node: rn.id,
            parent,
            rect: self.presented_snap.snap_rect(shown),
            opacity: rn.opacity.clamp(0.0, 1.0),
            transform: Transform {
                translate: Vec2::ZERO,
                scale: Vec2::new(1.0, 1.0),
                rotate: 0.0,
            },
            anchor: Vec2::new(shown.x + 0.5 * shown.w, shown.y + 0.5 * shown.h),
            blur: 0.0,
            radius,
            fill,
            mask: Mask::default(),
            phase: Phase::Present,
            in_flow: true,
            flags: fl,
            draw: 1.0,
        }
    }

    pub(in crate::scene) fn presented_resting(&self, r: usize) -> Option<Presented> {
        let pose = self.resting_world_pose(r)?;
        let rn = &self.resting.nodes[r];
        let parent = match decode_slot(rn.parent) {
            None => None,
            Some(SlotRef::Active(ap)) => Some(self.nodes[ap].id),
            Some(SlotRef::Resting(pr)) => Some(self.resting.nodes[pr].id),
        };
        Some(self.build_presented_resting(rn, parent, pose.origin_x64, pose.origin_y64, pose.anc_parent_intent))
    }

    #[inline]
    pub(in crate::scene) fn resting_is_presented(&self, r: usize) -> bool {
        let nodes = self.resting.nodes.as_slice();
        let rn = &nodes[r];
        if !self.resting.is_presented(rn) {
            return false;
        }
        let mut parent = decode_slot(rn.parent);
        while let Some(slot) = parent {
            match slot {
                SlotRef::Active(ap) => return self.nodes[ap].last.is_presented(),
                SlotRef::Resting(pr) => parent = decode_slot(nodes[pr].parent),
            }
        }
        true
    }

    /// Whether every live node in this scene currently resides in the lazy resting tier (zero
    /// promoted active `Scene::nodes`).
    #[inline]
    pub fn is_all_resting(&self) -> bool {
        self.nodes.len() == self.free.len()
    }

    /// Whether `id` currently resides in the lazy resting tier (zero active tracks, transforms,
    /// blur, or presence animations).
    #[inline]
    pub fn is_resting(&self, id: NodeId) -> bool {
        matches!(self.slot_ref(id), Some(SlotRef::Resting(_)))
    }

    /// Direct-index [`Self::is_resting`] via an [`ExternalSlot`], skipping `SceneIndex`.
    #[inline]
    pub fn is_resting_by_slot(&self, slot: ExternalSlot) -> bool {
        matches!(self.slot_ref_by_ext(slot), Some(SlotRef::Resting(_)))
    }

    /// Top-down `O(1)` resting [`Presented`] lookup given the parent node's exact unquantized
    /// root-space `f64` origin `[origin_x64, origin_y64]`.
    ///
    /// Returns `Some((presented, [origin_x64, origin_y64]))` when `id` is a presented resting
    /// node whose scene parent is root (`None`) or another resting node; returns `None` when `id`
    /// is promoted active, unpresented, or has an active parent (caller falls back to
    /// [`Self::presented`]). Callers must only pass `parent_origin_f64` accumulated from an
    /// all-resting ancestor chain so `f64` addition order and `anc_parent_intent == 0` match
    /// [`Self::presented`] bit-for-bit.
    #[inline]
    pub fn presented_resting_with_parent_origin(
        &self,
        id: NodeId,
        parent_origin_f64: [f64; 2],
    ) -> Option<(Presented, [f64; 2])> {
        let SlotRef::Resting(r) = self.slot_ref(id)? else {
            return None;
        };
        let rn = &self.resting.nodes[r];
        if !self.resting.is_presented(rn) {
            return None;
        }
        let (parent, ox64, oy64) = match decode_slot(rn.parent) {
            None => (None, 0.0 + f64::from(rn.frame.x), 0.0 + f64::from(rn.frame.y)),
            Some(SlotRef::Resting(pr)) => (
                Some(self.resting.nodes[pr].id),
                parent_origin_f64[0] + f64::from(rn.frame.x),
                parent_origin_f64[1] + f64::from(rn.frame.y),
            ),
            Some(SlotRef::Active(_)) => return None,
        };
        let presented = self.build_presented_resting(rn, parent, ox64, oy64, 0);
        Some((presented, [ox64, oy64]))
    }

    /// Unified `O(1)` top-down [`Presented`] lookup across active prefixes and resting subtrees
    /// given the immediate parent's exact unquantized root-space `f64` origin
    /// `[origin_x64, origin_y64]` and cascaded ancestor intent bits (`parent_anc_intent`).
    ///
    /// Returns `Some((presented, [origin_x64, origin_y64], child_anc_intent))` matching
    /// [`Self::presented`] bit-for-bit. `child_anc_intent` seeds lookups for `id`'s direct resting
    /// children (preserving `0.0 + fx` at resting roots and clearing `child_anc_intent` whenever
    /// `!rn.ancestor_presented()`, matching `resting_world_pose_chain`). On any parent mismatch or
    /// gap (portals, skipped parents, subtree roots, or ancestor-stack overflow), resolves `id`
    /// once via `resting_world_pose_chain` / `presented_slot` and returns the fresh origin and
    /// intent to re-seed the caller's stack.
    ///
    /// Callers passing `parent_id = Some(pid)` must supply the `(origin, child_anc_intent)`
    /// returned by an earlier call to this method for `pid` on the same unmodified scene state.
    #[inline]
    #[doc(hidden)]
    pub fn presented_with_parent_origin(
        &self,
        id: NodeId,
        parent_id: Option<NodeId>,
        parent_origin_f64: [f64; 2],
        parent_anc_intent: u32,
    ) -> Option<(Presented, [f64; 2], u32)> {
        self.presented_with_parent_origin_slot(self.slot_ref(id)?, parent_id, parent_origin_f64, parent_anc_intent)
    }

    /// Direct-index [`Self::presented_with_parent_origin`] via an [`ExternalSlot`], skipping `SceneIndex`.
    #[inline]
    #[doc(hidden)]
    pub fn presented_with_parent_origin_by_slot(
        &self,
        slot: ExternalSlot,
        parent_id: Option<NodeId>,
        parent_origin_f64: [f64; 2],
        parent_anc_intent: u32,
    ) -> Option<(Presented, [f64; 2], u32)> {
        self.presented_with_parent_origin_slot(
            self.slot_ref_by_ext(slot)?,
            parent_id,
            parent_origin_f64,
            parent_anc_intent,
        )
    }

    #[inline]
    fn presented_with_parent_origin_slot(
        &self,
        slot: SlotRef,
        parent_id: Option<NodeId>,
        parent_origin_f64: [f64; 2],
        parent_anc_intent: u32,
    ) -> Option<(Presented, [f64; 2], u32)> {
        match slot {
            SlotRef::Active(a) => self.presented_active_with_origin(a),
            SlotRef::Resting(r) => {
                let rn = &self.resting.nodes[r];
                if !self.resting.is_presented(rn) {
                    return None;
                }
                let (parent, ox64, oy64, anc_intent) = match decode_slot(rn.parent) {
                    None => (None, 0.0 + f64::from(rn.frame.x), 0.0 + f64::from(rn.frame.y), 0),
                    Some(SlotRef::Active(ap)) => {
                        let an = &self.nodes[ap];
                        if !an.last.is_presented() {
                            return None;
                        }
                        let ar = &self.rests[ap];
                        (
                            Some(an.id),
                            ar.origin_x + f64::from(rn.frame.x),
                            ar.origin_y + f64::from(rn.frame.y),
                            an.last.cascaded_intent_bits(),
                        )
                    }
                    Some(SlotRef::Resting(pr)) => {
                        let pr_id = self.resting.nodes[pr].id;
                        if parent_id == Some(pr_id) {
                            (
                                Some(pr_id),
                                parent_origin_f64[0] + f64::from(rn.frame.x),
                                parent_origin_f64[1] + f64::from(rn.frame.y),
                                parent_anc_intent,
                            )
                        } else {
                            let pose = self.resting_world_pose_chain(r as u32, pr as u32)?;
                            (Some(pr_id), pose.origin_x64, pose.origin_y64, pose.anc_parent_intent)
                        }
                    }
                };
                let presented = self.build_presented_resting(rn, parent, ox64, oy64, anc_intent);
                let child_intent = if rn.ancestor_presented() { anc_intent } else { 0 };
                Some((presented, [ox64, oy64], child_intent))
            }
        }
    }

    #[inline(never)]
    fn presented_active_with_origin(&self, a: usize) -> Option<(Presented, [f64; 2], u32)> {
        let presented = self.presented_slot(a)?;
        let ar = &self.rests[a];
        Some((presented, [ar.origin_x, ar.origin_y], self.nodes[a].last.cascaded_intent_bits()))
    }

    #[inline(never)]
    fn offscreen_rect_active(&self, a: usize) -> Option<([f32; 4], [f64; 2], u32)> {
        let n = &self.nodes[a];
        if !n.last.is_present()
            || n.last.opacity != 1.0
            || n.last.blur != 0.0
            || n.last.rotate != 0.0
            || n.last.scale != 1.0
        {
            return None;
        }
        if n.last.has_extra()
            && self.presented_extras.get(&(a as u32)).is_some_and(|e| !e.mask.is_none())
        {
            return None;
        }
        let shown = Rect::new(n.origin.x, n.origin.y, n.world.w, n.world.h);
        let edges = self.presented_snap.snap_edges_raw(shown.edges());
        let ar = &self.rests[a];
        Some((edges, [ar.origin_x, ar.origin_y], n.last.cascaded_intent_bits()))
    }

    /// Compact `O(1)` top-down lookup returning raw snapped edges `[left, top, right, bottom]`
    /// plus `(origin_f64, child_anc_intent)` for offscreen-skip checks, skipping the 160-byte
    /// [`Presented`] copy and `visuals.get`. Returns `None` when unpresented or when any of
    /// `opacity/blur/mask/rotate/scale.x/phase` differs from its plain resting default.
    #[inline]
    #[doc(hidden)]
    pub fn offscreen_rect_with_parent_origin(
        &self,
        id: NodeId,
        parent_id: Option<NodeId>,
        parent_origin_f64: [f64; 2],
        parent_anc_intent: u32,
    ) -> Option<([f32; 4], [f64; 2], u32)> {
        self.offscreen_rect_with_parent_origin_slot(self.slot_ref(id)?, parent_id, parent_origin_f64, parent_anc_intent)
    }

    /// Direct-index [`Self::offscreen_rect_with_parent_origin`] via an [`ExternalSlot`], skipping `SceneIndex`.
    #[inline]
    #[doc(hidden)]
    pub fn offscreen_rect_with_parent_origin_by_slot(
        &self,
        slot: ExternalSlot,
        parent_id: Option<NodeId>,
        parent_origin_f64: [f64; 2],
        parent_anc_intent: u32,
    ) -> Option<([f32; 4], [f64; 2], u32)> {
        self.offscreen_rect_with_parent_origin_slot(
            self.slot_ref_by_ext(slot)?,
            parent_id,
            parent_origin_f64,
            parent_anc_intent,
        )
    }

    #[inline]
    fn offscreen_rect_with_parent_origin_slot(
        &self,
        slot: SlotRef,
        parent_id: Option<NodeId>,
        parent_origin_f64: [f64; 2],
        parent_anc_intent: u32,
    ) -> Option<([f32; 4], [f64; 2], u32)> {
        match slot {
            SlotRef::Active(a) => self.offscreen_rect_active(a),
            SlotRef::Resting(r) => {
                let rn = &self.resting.nodes[r];
                if !self.resting.is_presented(rn) || rn.opacity.clamp(0.0, 1.0) != 1.0 {
                    return None;
                }
                let (ox64, oy64, anc_intent) = match decode_slot(rn.parent) {
                    None => (0.0 + f64::from(rn.frame.x), 0.0 + f64::from(rn.frame.y), 0),
                    Some(SlotRef::Active(ap)) => {
                        let an = &self.nodes[ap];
                        if !an.last.is_presented() { return None; }
                        let ar = &self.rests[ap];
                        (ar.origin_x + f64::from(rn.frame.x), ar.origin_y + f64::from(rn.frame.y), an.last.cascaded_intent_bits())
                    }
                    Some(SlotRef::Resting(pr)) => {
                        let pr_id = self.resting.nodes[pr].id;
                        if parent_id == Some(pr_id) {
                            (parent_origin_f64[0] + f64::from(rn.frame.x), parent_origin_f64[1] + f64::from(rn.frame.y), parent_anc_intent)
                        } else {
                            let pose = self.resting_world_pose_chain(r as u32, pr as u32)?;
                            (pose.origin_x64, pose.origin_y64, pose.anc_parent_intent)
                        }
                    }
                };
                let disp = rn.display_frame();
                let shown = Rect::new(ox64 as f32, oy64 as f32, disp.w, disp.h);
                let edges = self.presented_snap.snap_edges_raw(shown.edges());
                let child_intent = if rn.ancestor_presented() { anc_intent } else { 0 };
                Some((edges, [ox64, oy64], child_intent))
            }
        }
    }

    #[inline(never)]
    fn rigid_child_pose_active(&self, a: usize) -> Option<(RigidChildPose, [f64; 2], u32, bool)> {
        let n = &self.nodes[a];
        if !n.last.is_presented() {
            return None;
        }
        let ar = &self.rests[a];
        let shown = Rect::new(n.origin.x, n.origin.y, n.world.w, n.world.h);
        let rect = self.presented_snap.snap_rect(shown);
        let has_rest = ar.moving && self.presented_snap.snap_rect(ar.rect()) != rect;
        Some((
            RigidChildPose {
                rect,
                anchor: Vec2::ZERO,
                opacity: 0.0,
                radius: Corners::ZERO,
                fill: Color::TRANSPARENT,
                flags: 0,
                has_rest,
                is_resting: false,
            },
            [ar.origin_x, ar.origin_y],
            n.last.cascaded_intent_bits(),
            ar.moving,
        ))
    }

    /// Compact `O(1)` top-down pose lookup for `RigidTranslate` reconciliation, returning
    /// `(pose, origin_f64, child_anc_intent, child_anc_moving)` and skipping `Scene::rest`
    /// root-walks whenever `id` is resting and its nearest active ancestor is stationary.
    #[inline]
    #[doc(hidden)]
    pub fn rigid_child_pose_with_parent_origin(
        &self,
        id: NodeId,
        parent_id: Option<NodeId>,
        parent_origin_f64: [f64; 2],
        parent_anc_intent: u32,
        parent_anc_moving: bool,
    ) -> Option<(RigidChildPose, [f64; 2], u32, bool)> {
        self.rigid_child_pose_with_parent_origin_slot(
            self.slot_ref(id)?,
            parent_id,
            parent_origin_f64,
            parent_anc_intent,
            parent_anc_moving,
        )
    }

    /// Direct-index [`Self::rigid_child_pose_with_parent_origin`] via an [`ExternalSlot`], skipping `SceneIndex`.
    #[inline]
    #[doc(hidden)]
    pub fn rigid_child_pose_with_parent_origin_by_slot(
        &self,
        slot: ExternalSlot,
        parent_id: Option<NodeId>,
        parent_origin_f64: [f64; 2],
        parent_anc_intent: u32,
        parent_anc_moving: bool,
    ) -> Option<(RigidChildPose, [f64; 2], u32, bool)> {
        self.rigid_child_pose_with_parent_origin_slot(
            self.slot_ref_by_ext(slot)?,
            parent_id,
            parent_origin_f64,
            parent_anc_intent,
            parent_anc_moving,
        )
    }

    #[inline]
    fn rigid_child_pose_with_parent_origin_slot(
        &self,
        slot: SlotRef,
        parent_id: Option<NodeId>,
        parent_origin_f64: [f64; 2],
        parent_anc_intent: u32,
        parent_anc_moving: bool,
    ) -> Option<(RigidChildPose, [f64; 2], u32, bool)> {
        match slot {
            SlotRef::Active(a) => self.rigid_child_pose_active(a),
            SlotRef::Resting(r) => {
                let rn = &self.resting.nodes[r];
                if !self.resting.is_presented(rn) {
                    return None;
                }
                let (ox64, oy64, anc_intent, anc_moving, rest_xy) = match decode_slot(rn.parent) {
                    None => (0.0 + f64::from(rn.frame.x), 0.0 + f64::from(rn.frame.y), 0, false, None),
                    Some(SlotRef::Active(ap)) => {
                        let an = &self.nodes[ap];
                        if !an.last.is_presented() { return None; }
                        let ar = &self.rests[ap];
                        let (fx, fy) = (f64::from(rn.frame.x), f64::from(rn.frame.y));
                        (ar.origin_x + fx, ar.origin_y + fy, an.last.cascaded_intent_bits(), ar.moving, ar.moving.then_some((ar.rest_x + fx, ar.rest_y + fy)))
                    }
                    Some(SlotRef::Resting(pr)) => {
                        let pr_id = self.resting.nodes[pr].id;
                        if parent_id == Some(pr_id) {
                            (parent_origin_f64[0] + f64::from(rn.frame.x), parent_origin_f64[1] + f64::from(rn.frame.y), parent_anc_intent, parent_anc_moving, None)
                        } else {
                            let pose = self.resting_world_pose_chain(r as u32, pr as u32)?;
                            (pose.origin_x64, pose.origin_y64, pose.anc_parent_intent, pose.anc_moving, Some((pose.rest_x64, pose.rest_y64)))
                        }
                    }
                };
                let disp = rn.display_frame();
                let shown = Rect::new(ox64 as f32, oy64 as f32, disp.w, disp.h);
                let rect = self.presented_snap.snap_rect(shown);
                let has_rest = if !anc_moving {
                    false
                } else if let Some((rx, ry)) = rest_xy {
                    ((rx as f32) != shown.x || (ry as f32) != shown.y)
                        && self.presented_snap.snap_rect(Rect::new(rx as f32, ry as f32, disp.w, disp.h)) != rect
                } else {
                    self.resting_rest(r).is_some()
                };
                let (radius, fill) = self.visuals.get(rn.visual, rn.id);
                let fl = if rn.ancestor_presented() { flags::ANCESTOR_ANIMATED | (anc_intent << 16) } else { flags::ANIMATED };
                let child_intent = if rn.ancestor_presented() { anc_intent } else { 0 };
                Some((
                    RigidChildPose {
                        rect,
                        anchor: Vec2::new(shown.x + 0.5 * shown.w, shown.y + 0.5 * shown.h),
                        opacity: rn.opacity.clamp(0.0, 1.0),
                        radius,
                        fill,
                        flags: fl,
                        has_rest,
                        is_resting: true,
                    },
                    [ox64, oy64],
                    child_intent,
                    anc_moving,
                ))
            }
        }
    }

    /// Strict `O(1)` top-down pose query for `PaintBank` stamps across both resting and stationary
    /// active nodes. Returns `(presented, exact_origin_f64, exact_size_f32)` only when `id`'s
    /// immediate scene parent matches `parent_id`, the node (and any active parent boundary) passes
    /// `is_pose_settled` with bit-identical `origin == rest`, finite geometry, and zero cascaded
    /// parent intent bits. Never walks ancestor chains and never rounds `f64` origins through `f32`.
    #[inline]
    #[doc(hidden)]
    pub fn presented_stationary_top_down(
        &self,
        id: NodeId,
        parent_id: Option<NodeId>,
        parent_origin_f64: [f64; 2],
    ) -> Option<(Presented, [f64; 2], [f32; 2])> {
        self.presented_stationary_top_down_slot(self.slot_ref(id)?, parent_id, parent_origin_f64)
    }

    /// Direct-index [`Self::presented_stationary_top_down`] via an [`ExternalSlot`], skipping `SceneIndex`.
    #[inline]
    #[doc(hidden)]
    pub fn presented_stationary_top_down_by_slot(
        &self,
        slot: ExternalSlot,
        parent_id: Option<NodeId>,
        parent_origin_f64: [f64; 2],
    ) -> Option<(Presented, [f64; 2], [f32; 2])> {
        self.presented_stationary_top_down_slot(self.slot_ref_by_ext(slot)?, parent_id, parent_origin_f64)
    }

    #[inline]
    fn presented_stationary_top_down_slot(
        &self,
        slot: SlotRef,
        parent_id: Option<NodeId>,
        parent_origin_f64: [f64; 2],
    ) -> Option<(Presented, [f64; 2], [f32; 2])> {
        match slot {
            SlotRef::Resting(r) => {
                let rn = &self.resting.nodes[r];
                if !self.resting.is_presented(rn) {
                    return None;
                }
                let fx = f64::from(rn.frame.x);
                let fy = f64::from(rn.frame.y);
                let (ox64, oy64) = match decode_slot(rn.parent) {
                    None if parent_id.is_none() => (0.0 + fx, 0.0 + fy),
                    Some(SlotRef::Resting(pr)) if parent_id == Some(self.resting.nodes[pr].id) => {
                        (parent_origin_f64[0] + fx, parent_origin_f64[1] + fy)
                    }
                    Some(SlotRef::Active(ap)) if parent_id == Some(self.nodes[ap].id) => {
                        let ap_id = self.nodes[ap].id;
                        let ar = &self.rests[ap];
                        if !self.is_active_pose_settled(ap, ap_id)
                            || self.nodes[ap].last.cascaded_intent_bits() != 0
                            || ar.origin_x.to_bits() != ar.rest_x.to_bits()
                            || ar.origin_y.to_bits() != ar.rest_y.to_bits()
                            || !ar.origin_x.is_finite()
                            || !ar.origin_y.is_finite()
                        {
                            return None;
                        }
                        (ar.origin_x + fx, ar.origin_y + fy)
                    }
                    _ => return None,
                };
                if !ox64.is_finite() || !oy64.is_finite() {
                    return None;
                }
                let disp = rn.display_frame();
                if !disp.w.is_finite() || !disp.h.is_finite() {
                    return None;
                }
                let presented = self.build_presented_resting(rn, parent_id, ox64, oy64, 0);
                Some((presented, [ox64, oy64], [disp.w, disp.h]))
            }
            SlotRef::Active(a) => {
                if !self.is_active_pose_settled(a, self.nodes[a].id) {
                    return None;
                }
                let an = &self.nodes[a];
                let ar = &self.rests[a];
                if an.last.cascaded_intent_bits() != 0
                    || ar.origin_x.to_bits() != ar.rest_x.to_bits()
                    || ar.origin_y.to_bits() != ar.rest_y.to_bits()
                    || !ar.origin_x.is_finite()
                    || !ar.origin_y.is_finite()
                    || !an.world.w.is_finite()
                    || !an.world.h.is_finite()
                {
                    return None;
                }
                let presented = self.presented_slot(a)?;
                if presented.parent != parent_id {
                    return None;
                }
                Some((presented, [ar.origin_x, ar.origin_y], [an.world.w, an.world.h]))
            }
        }
    }

    #[inline]
    pub(in crate::scene) fn resting_exact_rect(&self, r: usize) -> Option<Rect> {
        let (ox, oy) = self.resting_world_origin_f64(r)?;
        let f = self.resting.nodes[r].display_frame();
        Some(Rect::new(ox as f32, oy as f32, f.w, f.h))
    }

    #[inline]
    pub(in crate::scene) fn resting_exact_origin_f64(&self, r: usize) -> Option<(f64, f64)> {
        self.resting_world_origin_f64(r)
    }

    #[inline]
    pub(in crate::scene) fn resting_exact_scroll_pose(&self, r: usize) -> Option<(Rect, f64, f32)> {
        let (ox, oy) = self.resting_world_origin_f64(r)?;
        let f = self.resting.nodes[r].display_frame();
        Some((Rect::new(ox as f32, oy as f32, f.w, f.h), oy, 0.5))
    }

    #[inline]
    pub(in crate::scene) fn resting_rest(&self, r: usize) -> Option<Rect> {
        let pose = self.resting_world_pose(r)?;
        if !pose.moving {
            return None;
        }
        let f = self.resting.nodes[r].display_frame();
        let shown = Rect::new(pose.origin_x64 as f32, pose.origin_y64 as f32, f.w, f.h);
        let rest_r = Rect::new(pose.rest_x64 as f32, pose.rest_y64 as f32, f.w, f.h);
        let snap = self.presented_snap;
        let target = snap.snap_rect(rest_r);
        (target != snap.snap_rect(shown)).then_some(target)
    }

    #[inline]
    pub(in crate::scene) fn resting_exact_rest(&self, r: usize) -> Option<(Rect, f64)> {
        let pose = self.resting_world_pose(r)?;
        if !pose.moving {
            return None;
        }
        let f = self.resting.nodes[r].display_frame();
        Some((Rect::new(pose.rest_x64 as f32, pose.rest_y64 as f32, f.w, f.h), pose.rest_y64))
    }

    #[inline]
    pub(in crate::scene) fn resting_world(&self, r: usize) -> Rect {
        match self.resting_exact_rect(r) {
            Some(exact) => snap_rect(exact, self.store.pixel_scale()),
            None => Rect::ZERO,
        }
    }

    pub(in crate::scene) fn resting_presence_scales(&self, r: usize) -> bool {
        if self.store.reduced_motion() {
            return false;
        }
        let rn = &self.resting.nodes[r];
        if rn.landed_identity() {
            return false;
        }
        let ins = self.transitions.get(rn.transition, rn.id).insertion.kit_rules(false);
        (ins.scale - 1.0).abs() > 1e-5
    }

    pub(in crate::scene) fn resting_base<T: Animatable>(&self, r: usize, p: PropId) -> Option<T> {
        let rn = &self.resting.nodes[r];
        let mut l = [0.0; MAX_LANES];
        match p {
            x if x == prop::OPACITY.id => l[0] = rn.opacity,
            x if x == prop::SCALE.id || x == prop::PRESENCE.id || x == prop::PRESENCE_OPACITY.id => {
                l[0] = 1.0;
            }
            x if x == prop::FRAME.id => l[..4].copy_from_slice(&self.resting.target_frame(r).edges()),
            x if x == prop::RADIUS.id => l[..4].copy_from_slice(&self.visuals.get(rn.visual, rn.id).0.0),
            x if x == prop::FILL.id => l = lanes(&self.visuals.get(rn.visual, rn.id).1),
            x if x == prop::OFFSET.id
                || x == prop::ROTATION.id
                || x == prop::BLUR.id
                || x == prop::MASK.id => {}
            _ => return None,
        }
        Some(T::read_lanes(&l[..T::LANES]))
    }

    #[inline]
    pub(in crate::scene) fn resting_at_base<T: Animatable>(&self, r: usize, p: Prop<T>, value: T) -> bool {
        let id = self.resting.nodes[r].id;
        !self.store.has(id, p)
            && self
                .resting_base::<T>(r, p.id)
                .is_some_and(|b| lanes(&b)[..T::LANES] == lanes(&value)[..T::LANES])
    }
}

#[cfg(test)]
#[path = "query_tests.rs"]
mod resting_query_tests;

#[cfg(test)]
#[path = "query_pose_tests.rs"]
mod resting_query_pose_tests;
