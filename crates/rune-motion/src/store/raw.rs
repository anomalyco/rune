//! The untyped track core the scene, keyframes and choreography drive: creating a track's
//! lanes, writing them outright, and starting motion on them.
use super::{AnimationStore, Meta, MotionEvent, NONE, Pending, TrackId, next_generation};
use crate::curve::{Anim, Curve, Velocity};
use crate::layer::Layer;
use crate::props::{NodeId, PropClass, PropId};
use crate::value::MAX_LANES;

impl AnimationStore {
    /// Returns `(track_index, created)` where `created` is `true` when a new track was allocated.
    pub(crate) fn ensure(&mut self, node: NodeId, prop: PropId, class: PropClass, init: &[f32]) -> (u32, bool) {
        if let Some(&t) = self.index.get(&(node.0, prop.0)) {
            self.check_lanes(t as usize, init.len());
            return (t, false);
        }
        let n = init.len();
        assert!(n > 0 && n <= MAX_LANES);
        let l0 = if let Some(l0) = self.lane_free[n].pop() {
            let range = l0 as usize..l0 as usize + n;
            self.l_target[range.clone()].copy_from_slice(init);
            self.l_origin[range.clone()].copy_from_slice(init);
            self.l_value[range.clone()].copy_from_slice(init);
            self.l_vel[range.clone()].fill(0.0);
            self.l_layer[range.clone()].fill(Layer::REST);
            self.l_more[range.clone()].fill(NONE);
            self.l_pending[range.clone()].fill(NONE);
            self.l_pending_tail[range.clone()].fill(NONE);
            self.l_curve[range].fill(Curve::Instant);
            l0
        } else {
            let l0 = self.l_target.len();
            let end = l0 + n;
            self.l_target.extend_from_slice(init);
            self.l_origin.extend_from_slice(init);
            self.l_value.extend_from_slice(init);
            self.l_vel.resize(end, 0.0);
            self.l_layer.resize(end, Layer::REST);
            self.l_more.resize(end, NONE);
            self.l_pending.resize(end, NONE);
            self.l_pending_tail.resize(end, NONE);
            self.l_curve.resize(end, Curve::Instant);
            l0 as u32
        };
        let head = self.node_head.get(&node.0).copied().unwrap_or(NONE);
        let clock = if self.node_clock.is_empty() { 0 } else { self.node_clock.get(&node.0).copied().unwrap_or(0) };
        let t = match self.track_free.pop() {
            Some(t) => {
                let t = t as usize;
                let generation = next_generation(self.t_meta[t].generation);
                self.t_meta[t] = Meta::new(node, prop, class, generation, head);
                self.t_lane0[t] = l0;
                self.t_n[t] = n as u8;
                self.t_settle_at[t] = f64::NEG_INFINITY;
                self.t_next_due[t] = f64::INFINITY;
                self.t_slot[t] = NONE;
                self.t_clock[t] = clock;
                self.resample(t);
                t as u32
            }
            None => {
                self.t_meta.push(Meta::new(node, prop, class, self.min_generation, head));
                self.t_lane0.push(l0);
                self.t_n.push(n as u8);
                self.t_settle_at.push(f64::NEG_INFINITY);
                self.t_next_due.push(f64::INFINITY);
                self.t_slot.push(NONE);
                self.t_clock.push(clock);
                self.t_held.push(false);
                (self.t_meta.len() - 1) as u32
            }
        };
        if self.index.insert((node.0, prop.0), t).is_none() {
            self.note_prop_insert(prop);
        }
        self.node_head.insert(node.0, t);
        (t, true)
    }

    #[inline]
    pub(crate) fn has_raw(&self, node: NodeId, prop: PropId) -> bool {
        self.has_prop_bucket(prop) && self.index.contains_key(&(node.0, prop.0))
    }

    #[inline]
    pub(crate) fn set_scene_owned(&mut self, id: TrackId, owned: bool) {
        if self.contains(id) {
            self.t_meta[id.index as usize].set_scene_owned(owned);
        }
    }

    #[inline]
    pub(crate) fn is_scene_owned(&self, id: TrackId) -> bool {
        self.contains(id) && self.t_meta[id.index as usize].is_scene_owned()
    }

    /// Marks a dormant track as touched so the next `tick` reports it to `Scene::frame`.
    #[inline]
    pub(crate) fn mark_set_touched(&mut self, t: usize) {
        self.set_touched.push(self.id_of(t));
    }

    pub(crate) fn id_of(&self, t: usize) -> TrackId {
        TrackId { index: t as u32, generation: self.t_meta[t].generation }
    }

    #[inline]
    pub(super) fn check_lanes(&self, t: usize, n: usize) {
        if self.t_n[t] as usize != n {
            self.lanes_mismatch(t, n);
        }
    }

    /// Out-of-line panic for `check_lanes`, so the formatting stays off every typed access.
    #[cold]
    #[inline(never)]
    fn lanes_mismatch(&self, t: usize, n: usize) -> ! {
        panic!(
            "property {:?} of {:?} was created with {} lanes, used with {}",
            self.t_meta[t].prop, self.t_meta[t].node, self.t_n[t], n
        )
    }

    pub(crate) fn lane_targets_4(&self, t: usize) -> [f32; 4] {
        let l0 = self.t_lane0[t] as usize;
        core::array::from_fn(|i| self.final_target(l0 + i))
    }

    /// True when track `t` is actively animating on a [`Curve::Decay`] lane (whose resting
    /// endpoint is derived from velocity rather than the caller's target).
    pub(crate) fn is_active_decay(&self, t: usize) -> bool {
        if self.t_slot[t] == NONE {
            return false;
        }
        let l0 = self.t_lane0[t] as usize;
        let n = self.t_n[t] as usize;
        self.l_curve[l0..l0 + n].iter().any(|c| matches!(c, Curve::Decay(_)))
    }

    /// Active completion token on track `id` (`0` when absent, settled, or untokened).
    #[inline]
    pub(crate) fn active_token(&self, id: TrackId) -> u64 {
        if self.contains(id) && self.t_slot[id.index as usize] != NONE {
            self.t_meta[id.index as usize].token
        } else {
            0
        }
    }

    /// Attaches `token` to an active track that does not already carry one.
    #[inline]
    pub(crate) fn attach_active_token(&mut self, id: TrackId, token: u64) {
        if self.contains(id) && self.t_slot[id.index as usize] != NONE {
            let m = &mut self.t_meta[id.index as usize];
            if m.token == 0 {
                m.token = token;
            }
        }
    }

    /// Clears any completion token from an active track without emitting a cancellation event.
    #[inline]
    pub(crate) fn clear_active_token(&mut self, id: TrackId) {
        if self.contains(id) && self.t_slot[id.index as usize] != NONE {
            self.t_meta[id.index as usize].token = 0;
        }
    }

    pub(super) fn lane_values(&self, t: usize) -> &[f32] {
        let l0 = self.t_lane0[t] as usize;
        &self.l_value[l0..l0 + self.t_n[t] as usize]
    }

    pub(crate) fn set_raw(&mut self, t: u32, values: &[f32]) {
        let t = t as usize;
        let l0 = self.t_lane0[t] as usize;
        let range = l0..l0 + values.len();
        for l in range.clone() {
            self.cancel_pending(l);
            self.free_extra(l);
        }
        self.l_layer[range.clone()].fill(Layer::REST);
        self.l_target[range.clone()].copy_from_slice(values);
        self.l_origin[range.clone()].copy_from_slice(values);
        self.l_value[range.clone()].copy_from_slice(values);
        self.l_vel[range.clone()].fill(0.0);
        self.l_curve[range].fill(Curve::Instant);
        self.t_next_due[t] = f64::INFINITY;
        self.t_settle_at[t] = f64::NEG_INFINITY;
        self.take_token(t, false);
        self.t_meta[t].epoch = self.t_meta[t].epoch.wrapping_add(1);
        if self.t_slot[t] != NONE {
            let slot = self.t_slot[t] as usize;
            self.deactivate(t, slot);
        }
        self.mark_set_touched(t);
    }

    /// Animates lanes of track `t` toward `targets`. `lane_vel` overrides per-lane start velocity.
    /// False when no lane's target changed, so nothing moves.
    pub(crate) fn animate_raw(&mut self, t: usize, targets: &[f32], mut anim: Anim, lane_vel: Option<&[f32]>) -> bool {
        let now = self.time_of(t);
        if self.t_next_due[t] <= now {
            self.apply_due(t, now);
        }
        let class = self.t_meta[t].class;
        if self.reduced_motion {
            anim.curve = anim.reduce_for(class);
        }
        let rest_within = anim.sanitized_rest_within();
        let eps = anim.eps_for(class, self.pixel_scale);
        let blend = anim.resolved_blend();
        let delay = if anim.delay.is_finite() { anim.delay.max(0.0) } else { 0.0 };
        let l0 = self.t_lane0[t] as usize;
        let mut changed = false;
        let mut max_end = now;
        for (i, &target) in targets.iter().enumerate() {
            let l = l0 + i;
            let vel = match (lane_vel, anim.velocity) {
                (Some(v), _) => Some(v[i]),
                (None, Velocity::Inherit) => None,
                (None, Velocity::Zero) => Some(0.0),
                (None, Velocity::Uniform(u)) => Some(u),
            };
            let decay = matches!(anim.curve, Curve::Decay(_));
            let impulse = lane_vel.is_some() || matches!(anim.velocity, Velocity::Uniform(_));
            if !impulse && !decay && self.final_target(l) == target {
                continue; // unchanged target: keep the running trajectory and any pending due time
            }
            changed = true;
            self.cancel_pending(l);
            if delay > 0.0 {
                self.push_pending(l, Pending {
                    at: now + delay as f64,
                    target,
                    velocity: vel.unwrap_or(f32::NAN),
                    curve: anim.curve,
                    blend,
                    rest_within,
                    next: NONE,
                });
                max_end = max_end.max(now + delay as f64 + anim.curve.logical_duration() as f64);
            } else {
                let before = (self.retarget_audit.is_some() && class == PropClass::Spatial
                    && matches!(anim.curve, Curve::Spring(_)) && vel.is_none()
                    && self.l_layer[l].end > now).then(|| self.sample_lane(l, now).1);
                let dur = self.start_lane(l, now, target, anim.curve, blend, vel, eps);
                max_end = max_end.max(now + dur as f64);
                if let Some(before) = before {
                    let error = (self.sample_lane(l, now).1 - before).abs();
                    if let Some(audit) = self.retarget_audit.as_mut() {
                        audit.lanes += 1;
                        audit.max_velocity_error = audit.max_velocity_error.max(error);
                    }
                }
            }
        }
        if changed {
            self.commit_scheduled(t, max_end, anim.token);
        } else if anim.token != 0 {
            if self.t_slot[t] == NONE {
                let m = self.t_meta[t];
                self.events.push(MotionEvent::Completed { token: anim.token, node: m.node, prop: m.prop, finished: true });
            } else {
                self.take_token(t, false);
                self.t_meta[t].token = anim.token;
            }
        }
        changed
    }

    /// Animates a 2-lane track (`prop::TRAVEL`) with independent per-axis curves and starting
    /// velocities in one pass, avoiding double-starting lane 0 when `anim_x` and `anim_y` are
    /// additive tweens or differ by axis.
    pub(crate) fn animate_axes_2(
        &mut self,
        t: usize,
        targets: [f32; 2],
        anims: [Anim; 2],
        vels: [f32; 2],
    ) {
        let now = self.time_of(t);
        if self.t_next_due[t] <= now {
            self.apply_due(t, now);
        }
        let class = self.t_meta[t].class;
        let l0 = self.t_lane0[t] as usize;
        let mut end = now;
        for (i, (&target, &vel)) in targets.iter().zip(&vels).enumerate() {
            let mut anim = anims[i];
            if self.reduced_motion {
                anim.curve = anim.reduce_for(class);
            }
            let vel = match anim.velocity {
                Velocity::Inherit => vel,
                Velocity::Zero => 0.0,
                Velocity::Uniform(u) => u,
            };
            let rest_within = anim.sanitized_rest_within();
            let eps = anim.eps_for(class, self.pixel_scale);
            let blend = anim.resolved_blend();
            let l = l0 + i;
            let delay = if anim.delay.is_finite() { anim.delay.max(0.0) } else { 0.0 };
            self.cancel_pending(l);
            if delay > 0.0 {
                self.push_pending(l, Pending {
                    at: now + delay as f64,
                    target,
                    velocity: vel,
                    curve: anim.curve,
                    blend,
                    rest_within,
                    next: NONE,
                });
                end = end.max(now + delay as f64 + anim.curve.logical_duration() as f64);
            } else {
                let dur = self.start_lane(l, now, target, anim.curve, blend, Some(vel), eps);
                end = end.max(now + dur as f64);
            }
        }
        let token = if anims[1].token != 0 { anims[1].token } else { anims[0].token };
        self.commit_scheduled(t, end, token);
    }
}
