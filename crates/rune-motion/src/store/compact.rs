//! Rest-time and active-loop compaction of dormant track and lane arrays.

use core::num::NonZeroU32;

use super::{AnimationStore, Extra, FxMap, MotionEvent, NONE, Pending, TrackId};
use crate::curve::Curve;
use crate::layer::Layer;

fn shrink_vec<T>(v: &mut Vec<T>, floor: usize) {
    let cap = (v.len().saturating_mul(2)).max(floor);
    if v.capacity() > cap {
        v.shrink_to(cap);
    }
}

fn shrink_map<K: Eq + core::hash::Hash, V>(m: &mut FxMap<K, V>, floor: usize) {
    let target = (m.len().saturating_mul(2)).max(floor);
    if m.capacity() > target.saturating_mul(2) {
        m.shrink_to(target);
    }
}

struct PackedLanes {
    l_target: Vec<f32>,
    l_origin: Vec<f32>,
    l_value: Vec<f32>,
    l_vel: Vec<f32>,
    l_layer: Vec<Layer>,
    l_more: Vec<u32>,
    l_pending: Vec<u32>,
    l_pending_tail: Vec<u32>,
    l_curve: Vec<Curve>,
    extra: Vec<Extra>,
    pending: Vec<Pending>,
}

impl PackedLanes {
    fn with_capacity(live_lanes: usize) -> Self {
        Self {
            l_target: Vec::with_capacity(live_lanes),
            l_origin: Vec::with_capacity(live_lanes),
            l_value: Vec::with_capacity(live_lanes),
            l_vel: Vec::with_capacity(live_lanes),
            l_layer: Vec::with_capacity(live_lanes),
            l_more: Vec::with_capacity(live_lanes),
            l_pending: Vec::with_capacity(live_lanes),
            l_pending_tail: Vec::with_capacity(live_lanes),
            l_curve: Vec::with_capacity(live_lanes),
            extra: Vec::new(),
            pending: Vec::new(),
        }
    }

    fn copy_track(&mut self, store: &AnimationStore, old_t: usize) -> u32 {
        let old_l0 = store.t_lane0[old_t] as usize;
        let n = store.t_n[old_t] as usize;
        let new_l0 = self.l_target.len() as u32;
        let old_lanes = old_l0..old_l0 + n;
        self.l_target.extend_from_slice(&store.l_target[old_lanes.clone()]);
        self.l_origin.extend_from_slice(&store.l_origin[old_lanes.clone()]);
        self.l_value.extend_from_slice(&store.l_value[old_lanes.clone()]);
        self.l_vel.extend_from_slice(&store.l_vel[old_lanes.clone()]);
        self.l_layer.extend_from_slice(&store.l_layer[old_lanes.clone()]);
        self.l_curve.extend_from_slice(&store.l_curve[old_lanes.clone()]);
        for l in old_lanes {
            let mut m_head = NONE;
            let mut m_tail = NONE;
            let mut cur = store.l_more[l];
            while cur != NONE {
                let e = store.extra[cur as usize];
                let idx = self.extra.len() as u32;
                self.extra.push(Extra { layer: e.layer, next: NONE });
                if m_head == NONE {
                    m_head = idx;
                } else {
                    self.extra[m_tail as usize].next = idx;
                }
                m_tail = idx;
                cur = e.next;
            }
            self.l_more.push(m_head);
            let mut p_head = NONE;
            let mut p_tail = NONE;
            let mut cur = store.l_pending[l];
            while cur != NONE {
                let p = store.pending[cur as usize];
                let idx = self.pending.len() as u32;
                self.pending.push(Pending { next: NONE, ..p });
                if p_head == NONE {
                    p_head = idx;
                } else {
                    self.pending[p_tail as usize].next = idx;
                }
                p_tail = idx;
                cur = p.next;
            }
            self.l_pending.push(p_head);
            self.l_pending_tail.push(p_tail);
        }
        new_l0
    }

    fn install(self, store: &mut AnimationStore) {
        store.l_target = self.l_target;
        store.l_origin = self.l_origin;
        store.l_value = self.l_value;
        store.l_vel = self.l_vel;
        store.l_layer = self.l_layer;
        store.l_more = self.l_more;
        store.l_pending = self.l_pending;
        store.l_pending_tail = self.l_pending_tail;
        store.l_curve = self.l_curve;
        for free in &mut store.lane_free {
            *free = Vec::new();
        }
        store.extra = self.extra;
        store.extra_free = NONE;
        store.pending = self.pending;
        store.pending_free = NONE;
    }
}

impl AnimationStore {
    pub(crate) fn is_animating_any(&self) -> bool {
        !self.active.is_empty()
    }

    #[cfg(test)]
    pub(crate) fn lane_capacity(&self) -> usize {
        self.l_target.capacity()
    }

    /// Shrinks overshot transient per-frame buffers without moving live track or lane indices.
    /// Safe to call while tracks are actively animating (for example during a continuous loop).
    pub(crate) fn shrink_transient(&mut self) {
        shrink_vec(&mut self.touched, 64);
        shrink_vec(&mut self.set_touched, 64);
        shrink_vec(&mut self.starts, 64);
        shrink_vec(&mut self.ticked_starts, 64);
        self.events.shrink();
        shrink_vec(&mut self.clock_free, 16);
    }

    fn live_lane_count(&self) -> usize {
        let mut live_lanes = 0usize;
        for (t, meta) in self.t_meta.iter().enumerate() {
            if meta.is_alive() {
                live_lanes += self.t_n[t] as usize;
            }
        }
        live_lanes
    }

    fn lane_slabs_sparse(&self, live_tracks: usize) -> (bool, bool, bool) {
        let lane_floor = (live_tracks.saturating_mul(8)).max(256);
        let lanes_sparse = (self.l_target.capacity() > lane_floor
            && (self.lane_free.iter().any(|v| !v.is_empty())
                || self.l_target.capacity() > (self.l_target.len().saturating_mul(2)).max(256)))
            || self.lane_free.iter().any(|v| v.capacity() > 64);
        let extra_sparse = (self.extra_free != NONE && self.extra.capacity() > 64)
            || self.extra.capacity() > (self.extra.len().saturating_mul(2)).max(64);
        let pending_sparse = (self.pending_free != NONE && self.pending.capacity() > 64)
            || self.pending.capacity() > (self.pending.len().saturating_mul(2)).max(64);
        (lanes_sparse, extra_sparse, pending_sparse)
    }

    fn bump_min_generation(&mut self) -> NonZeroU32 {
        let max_gen = self.t_meta.iter().fold(self.min_generation, |acc, m| acc.max(m.generation));
        let next = super::next_generation(max_gen);
        self.min_generation = next;
        next
    }

    /// Compacts dead lane runs, `extra` layers, `pending` entries, sub-clocks, and trailing dead
    /// `t_meta` slots in place while keeping every live track index fixed so external `TrackId`
    /// handles held by `Choreography`, `PhaseAnimator`, `FrameClock`, or app callers stay valid
    /// while animating or holding.
    fn compact_active_lanes(&mut self) {
        let live_tracks = self.index.len();
        let (lanes_sparse, extra_sparse, pending_sparse) = self.lane_slabs_sparse(live_tracks);
        if lanes_sparse || extra_sparse || pending_sparse {
            let live_lanes = self.live_lane_count();
            let mut packed = PackedLanes::with_capacity(live_lanes);
            // In place, no `t_lane0` clone: `copy_track` reads only `t_lane0[t]`, before it is
            // overwritten here, and never another track's.
            for t in 0..self.t_meta.len() {
                if !self.t_meta[t].is_alive() {
                    continue;
                }
                self.t_lane0[t] = packed.copy_track(self, t);
            }
            packed.install(self);
        }
        self.compact_clocks();
        let track_floor = (live_tracks.saturating_mul(2)).max(64);
        if self.t_meta.capacity() > track_floor {
            let new_len = self.t_meta.iter().rposition(|m| m.is_alive()).map_or(0, |i| i + 1);
            if new_len < self.t_meta.len() {
                self.bump_min_generation();
                self.t_lane0.truncate(new_len);
                self.t_n.truncate(new_len);
                self.t_settle_at.truncate(new_len);
                self.t_next_due.truncate(new_len);
                self.t_slot.truncate(new_len);
                self.t_meta.truncate(new_len);
                self.t_clock.truncate(new_len);
                self.t_held.truncate(new_len);
                self.track_free.retain(|&t| (t as usize) < new_len);
                shrink_vec(&mut self.t_lane0, 64);
                shrink_vec(&mut self.t_n, 64);
                shrink_vec(&mut self.t_settle_at, 64);
                shrink_vec(&mut self.t_next_due, 64);
                shrink_vec(&mut self.t_slot, 64);
                shrink_vec(&mut self.t_meta, 64);
                shrink_vec(&mut self.t_clock, 64);
                shrink_vec(&mut self.t_held, 64);
                shrink_vec(&mut self.track_free, 64);
            }
        }
        shrink_map(&mut self.index, 64);
        shrink_map(&mut self.node_head, 64);
        shrink_vec(&mut self.active, 64);
        self.shrink_transient();
    }

    /// Compacts dormant storage whenever capacity has grown far beyond live count.
    ///
    /// - While animations are active (`!self.active.is_empty()`) or any live external
    ///   (`!scene_owned`) track exists, compacts dead lanes, `extra` layers, `pending` segments,
    ///   sub-clocks, trailing dead track slots, and maps/transient buffers without renumbering
    ///   live `t_meta` slots (preserving every external [`TrackId`]) and returns `None`.
    /// - Once idle with only scene-owned tracks, also compacts `t_meta` track slots, bumps
    ///   `min_generation` past all discarded generations (wrapping `u32::MAX -> 1` to skip `0`, not
    ///   guaranteeing infinite ABA prevention) and assigns the new generation to relocated tracks,
    ///   invalidates dead `MotionEvent::Settled` handles, and returns `Some(remap)` so `Scene` can
    ///   refresh its cached track handles.
    pub(crate) fn compact_with_remap(&mut self) -> Option<Vec<u32>> {
        let has_external_tracks = self.t_meta.iter().any(|m| m.is_alive() && !m.is_scene_owned());
        if !self.active.is_empty() || has_external_tracks {
            self.compact_active_lanes();
            return None;
        }
        let live_tracks = self.index.len();
        let track_floor = (live_tracks.saturating_mul(2)).max(64);
        let (lanes_sparse, extra_sparse, pending_sparse) = self.lane_slabs_sparse(live_tracks);
        let sparse = self.t_meta.capacity() > track_floor
            || lanes_sparse
            || self.track_free.capacity() > 64
            || extra_sparse
            || pending_sparse
            || self.clocks_sparse()
            || self.active.capacity() > 64
            || self.touched.capacity() > (self.touched.len().saturating_mul(2)).max(64)
            || self.set_touched.capacity() > (self.set_touched.len().saturating_mul(2)).max(64)
            || self.starts.capacity() > (self.starts.len().saturating_mul(2)).max(64)
            || self.ticked_starts.capacity() > (self.ticked_starts.len().saturating_mul(2)).max(64)
            || self.index.capacity() > track_floor
            || self.node_head.capacity() > (self.node_head.len().saturating_mul(2)).max(64);
        if !sparse {
            return None;
        }

        if live_tracks == 0 {
            self.bump_min_generation();
            for ev in self.events.as_mut_slice() {
                if let MotionEvent::Settled { track, .. } = ev {
                    track.index = NONE;
                }
            }
            self.l_target = Vec::new();
            self.l_origin = Vec::new();
            self.l_value = Vec::new();
            self.l_vel = Vec::new();
            self.l_layer = Vec::new();
            self.l_more = Vec::new();
            self.l_pending = Vec::new();
            self.l_pending_tail = Vec::new();
            self.l_curve = Vec::new();
            for free in &mut self.lane_free {
                *free = Vec::new();
            }
            self.t_lane0 = Vec::new();
            self.t_n = Vec::new();
            self.t_settle_at = Vec::new();
            self.t_next_due = Vec::new();
            self.t_slot = Vec::new();
            self.t_meta = Vec::new();
            self.t_clock = Vec::new();
            self.t_held = Vec::new();
            self.track_free = Vec::new();
            self.extra = Vec::new();
            self.extra_free = NONE;
            self.pending = Vec::new();
            self.pending_free = NONE;
            self.active = Vec::new();
            self.touched = Vec::new();
            self.set_touched = Vec::new();
            self.starts = Vec::new();
            self.ticked_starts = Vec::new();
            self.index = FxMap::default();
            self.node_head = FxMap::default();
            debug_assert_eq!(self.prop_mask, 0);
            debug_assert_eq!(self.prop_counts, [0; 128]);
            self.prop_counts = [0; 128];
            self.prop_mask = 0;
            self.events.shrink();
            self.compact_clocks();
            return Some(Vec::new());
        }

        let relocated_gen = self.bump_min_generation();
        let old_len = self.t_meta.len();
        let live_lanes = self.live_lane_count();
        let mut remap = vec![NONE; old_len];
        let mut packed = PackedLanes::with_capacity(live_lanes);

        let mut t_lane0 = Vec::with_capacity(live_tracks);
        let mut t_n = Vec::with_capacity(live_tracks);
        let mut t_settle_at = Vec::with_capacity(live_tracks);
        let mut t_next_due = Vec::with_capacity(live_tracks);
        let mut t_slot = Vec::with_capacity(live_tracks);
        let mut t_meta = Vec::with_capacity(live_tracks);
        let mut t_clock = Vec::with_capacity(live_tracks);
        let mut t_held = Vec::with_capacity(live_tracks);
        let mut index = FxMap::with_capacity_and_hasher(live_tracks, Default::default());
        let mut node_head = FxMap::with_capacity_and_hasher(self.node_head.len(), Default::default());
        let mut prop_counts = [0_u32; 128];
        let mut prop_mask = 0_u128;

        for (old_t, &old) in self.t_meta.iter().enumerate() {
            let mut meta = old;
            if !meta.is_alive() {
                continue;
            }
            let new_t = t_meta.len() as u32;
            if new_t != old_t as u32 {
                meta.generation = relocated_gen;
            }
            remap[old_t] = new_t;
            let new_l0 = packed.copy_track(self, old_t);
            let prev_head = node_head.insert(meta.node.0, new_t).unwrap_or(NONE);
            meta.node_next = prev_head;
            if index.insert((meta.node.0, meta.prop.0), new_t).is_none() {
                let b = (meta.prop.0 & 127) as usize;
                prop_counts[b] += 1;
                prop_mask |= 1_u128 << b;
            }
            t_lane0.push(new_l0);
            t_n.push(self.t_n[old_t]);
            t_settle_at.push(self.t_settle_at[old_t]);
            t_next_due.push(self.t_next_due[old_t]);
            t_slot.push(NONE);
            t_meta.push(meta);
            t_clock.push(self.t_clock[old_t]);
            t_held.push(self.t_held[old_t]);
        }

        let remap_ids = |ids: &mut Vec<TrackId>, old_meta: &[super::Meta]| {
            ids.retain_mut(|id| {
                let old = id.index as usize;
                let Some(&new_t) = remap.get(old) else { return false };
                if new_t == NONE || !old_meta[old].is_alive() || old_meta[old].generation != id.generation {
                    return false;
                }
                id.index = new_t;
                id.generation = t_meta[new_t as usize].generation;
                true
            });
            shrink_vec(ids, 16);
        };
        remap_ids(&mut self.touched, &self.t_meta);
        remap_ids(&mut self.set_touched, &self.t_meta);
        remap_ids(&mut self.starts, &self.t_meta);
        remap_ids(&mut self.ticked_starts, &self.t_meta);
        for ev in self.events.as_mut_slice() {
            if let MotionEvent::Settled { track, .. } = ev {
                let old = track.index as usize;
                if let Some(&new_t) = remap.get(old)
                    && new_t != NONE
                    && self.t_meta[old].is_alive()
                    && self.t_meta[old].generation == track.generation
                {
                    track.index = new_t;
                    track.generation = t_meta[new_t as usize].generation;
                } else {
                    track.index = NONE;
                }
            }
        }

        packed.install(self);
        self.t_lane0 = t_lane0;
        self.t_n = t_n;
        self.t_settle_at = t_settle_at;
        self.t_next_due = t_next_due;
        self.t_slot = t_slot;
        self.t_meta = t_meta;
        self.t_clock = t_clock;
        self.t_held = t_held;
        self.track_free = Vec::new();
        self.active = Vec::new();
        debug_assert_eq!(prop_counts, self.prop_counts);
        debug_assert_eq!(prop_mask, self.prop_mask);
        self.index = index;
        self.node_head = node_head;
        self.prop_counts = prop_counts;
        self.prop_mask = prop_mask;
        self.events.shrink();
        self.compact_clocks();
        Some(remap)
    }
}
