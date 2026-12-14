//! Read-only world-pose, [`Presented`], scroll-pose, resting-target, and base-property queries
//! over lazy [`super::RestingNode`] entries (zero allocation on typical tree depths).

use super::*;

impl Scene {
    pub(in crate::scene) fn resting_world_pose(&self, r: usize) -> Option<RestingPose> {
        let rn = &self.resting.nodes[r];
        if !self.resting.is_presented(rn) {
            return None;
        }
        let mut stack = [0u32; 32];
        let mut len = 0usize;
        let mut overflow: Vec<u32> = Vec::new();
        let mut cur = r as u32;
        let active_anc = loop {
            if len < stack.len() {
                stack[len] = cur;
                len += 1;
            } else {
                overflow.push(cur);
            }
            match decode_slot(self.resting.nodes[cur as usize].parent) {
                None => break None,
                Some(SlotRef::Active(ap)) => break Some(ap),
                Some(SlotRef::Resting(pr)) => cur = pr as u32,
            }
        };
        let (mut ox, mut oy, mut rx, mut ry, anc_moving, anc_flags, anc_parent_intent) =
            match active_anc {
                None => (0.0, 0.0, 0.0, 0.0, false, 0, 0),
                Some(ap) => {
                    let an = &self.nodes[ap];
                    if !an.last.is_presented() {
                        return None;
                    }
                    let ar = &self.rests[ap];
                    (
                        ar.origin_x,
                        ar.origin_y,
                        ar.rest_x,
                        ar.rest_y,
                        ar.moving,
                        an.last.flags,
                        an.last.parent_intent_bits(),
                    )
                }
            };
        for &slot in overflow.iter().rev().chain(stack[..len].iter().rev()) {
            let f = self.resting.nodes[slot as usize].frame;
            let fx = f64::from(f.x);
            let fy = f64::from(f.y);
            ox += fx;
            oy += fy;
            rx += fx;
            ry += fy;
        }
        let moving = anc_moving && ((rx as f32) != (ox as f32) || (ry as f32) != (oy as f32));
        Some(RestingPose {
            origin_x64: ox,
            origin_y64: oy,
            rest_x64: rx,
            rest_y64: ry,
            moving,
            anc_flags,
            anc_parent_intent,
        })
    }

    pub(in crate::scene) fn presented_resting(&self, r: usize) -> Option<Presented> {
        let pose = self.resting_world_pose(r)?;
        let rn = &self.resting.nodes[r];
        let shown = Rect::new(pose.origin_x64 as f32, pose.origin_y64 as f32, rn.frame.w, rn.frame.h);
        let (radius, fill) = self.visuals.get(rn.visual, rn.id);
        let parent = match decode_slot(rn.parent) {
            None => None,
            Some(SlotRef::Active(ap)) => Some(self.nodes[ap].id),
            Some(SlotRef::Resting(pr)) => Some(self.resting.nodes[pr].id),
        };
        let mut fl = 0u32;
        if (pose.anc_flags & (flags::ANIMATED | flags::ANCESTOR_ANIMATED)) != 0
            && pose.anc_parent_intent != 0
        {
            fl |= flags::ANCESTOR_ANIMATED | (pose.anc_parent_intent << 16);
        }
        Some(Presented {
            node: rn.id,
            parent,
            rect: snap_rect(shown, self.presented_scale),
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
        })
    }

    #[inline]
    pub(in crate::scene) fn resting_exact_rect(&self, r: usize) -> Option<Rect> {
        let pose = self.resting_world_pose(r)?;
        let f = self.resting.nodes[r].frame;
        Some(Rect::new(pose.origin_x64 as f32, pose.origin_y64 as f32, f.w, f.h))
    }

    #[inline]
    pub(in crate::scene) fn resting_exact_origin_f64(&self, r: usize) -> Option<(f64, f64)> {
        let pose = self.resting_world_pose(r)?;
        Some((pose.origin_x64, pose.origin_y64))
    }

    #[inline]
    pub(in crate::scene) fn resting_exact_scroll_pose(&self, r: usize) -> Option<(Rect, f64, f32)> {
        let pose = self.resting_world_pose(r)?;
        let f = self.resting.nodes[r].frame;
        Some((
            Rect::new(pose.origin_x64 as f32, pose.origin_y64 as f32, f.w, f.h),
            pose.origin_y64,
            0.5,
        ))
    }

    #[inline]
    pub(in crate::scene) fn resting_rest(&self, r: usize) -> Option<Rect> {
        let pose = self.resting_world_pose(r)?;
        if !pose.moving {
            return None;
        }
        let f = self.resting.nodes[r].frame;
        let shown = Rect::new(pose.origin_x64 as f32, pose.origin_y64 as f32, f.w, f.h);
        let rest_r = Rect::new(pose.rest_x64 as f32, pose.rest_y64 as f32, f.w, f.h);
        let target = snap_rect(rest_r, self.presented_scale);
        (target != snap_rect(shown, self.presented_scale)).then_some(target)
    }

    #[inline]
    pub(in crate::scene) fn resting_exact_rest(&self, r: usize) -> Option<(Rect, f64)> {
        let pose = self.resting_world_pose(r)?;
        if !pose.moving {
            return None;
        }
        let f = self.resting.nodes[r].frame;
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
            x if x == prop::FRAME.id => l[..4].copy_from_slice(&rn.frame.edges()),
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