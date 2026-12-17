//! Per-node sub-clocks: scaled or paused time domains that tracks can run on independently of
//! the store's own clock.

use super::{AnimationStore, FxMap, NONE, SubClock};
use crate::props::NodeId;

const CLOCK_FLOOR: usize = 16;

impl AnimationStore {
    /// Runs every track of `node`, and any it creates later, at `scale` times the store's speed:
    /// each `set_time` advances them by `dt × scale`. At 0 they hold exactly where they are,
    /// pending delays included, and [`running`](Self::running) ignores them. Changing the scale
    /// keeps every running animation at its exact place. 1 is the store's own clock.
    pub fn set_node_time_scale(&mut self, node: NodeId, scale: f32) {
        let scale = if scale.is_finite() { scale.max(0.0) } else { 1.0 };
        let old = self.node_clock.get(&node.0).copied().unwrap_or(0);
        let old_scale = self.clock_scale(old);
        if old_scale == scale {
            return;
        }
        let was_frozen = old_scale == 0.0;
        let new = if scale == 1.0 { 0 } else { self.clock_at(scale) };
        let delta = self.clock_time(new) - self.clock_time(old);
        if new == 0 {
            self.node_clock.remove(&node.0);
        } else {
            self.clocks[new as usize].nodes += 1;
            self.node_clock.insert(node.0, new);
        }
        let mut t = self.node_head.get(&node.0).copied().unwrap_or(NONE);
        while t != NONE {
            let idx = t as usize;
            self.rebase(idx, delta);
            self.t_clock[idx] = new;
            // `rebase(idx, 0.0)` is a no-op to keep `Mode::Waiting` held; unfreezing must still resample.
            if was_frozen {
                self.resample(idx);
            }
            t = self.t_meta[idx].node_next;
        }
        self.release_clock(old);
    }

    /// The scale `node`'s tracks run at relative to the store's (1 unless set).
    pub fn node_time_scale(&self, node: NodeId) -> f32 {
        if self.node_clock.is_empty() {
            return 1.0;
        }
        self.clock_scale(self.node_clock.get(&node.0).copied().unwrap_or(0))
    }

    /// The time `node`'s tracks are sampled at: `now()` unless its time is scaled.
    pub fn node_time(&self, node: NodeId) -> f64 {
        if self.node_clock.is_empty() {
            return self.now;
        }
        self.clock_time(self.node_clock.get(&node.0).copied().unwrap_or(0))
    }

    /// The live clock running at `scale`, or a new one reading `now`.
    fn clock_at(&mut self, scale: f32) -> u32 {
        if let Some(c) = self.clocks.iter().skip(1).position(|c| c.nodes > 0 && c.scale == scale) {
            return c as u32 + 1;
        }
        if self.clocks.is_empty() {
            self.clocks.push(SubClock { time: 0.0, scale: 1.0, nodes: 0 });
        }
        let clock = SubClock { time: self.now, scale, nodes: 0 };
        match self.clock_free.pop() {
            Some(c) => {
                self.clocks[c as usize] = clock;
                c
            }
            None => {
                self.clocks.push(clock);
                self.clocks.len() as u32 - 1
            }
        }
    }

    pub(super) fn release_clock(&mut self, c: u32) {
        if c == 0 {
            return;
        }
        let clock = &mut self.clocks[c as usize];
        clock.nodes -= 1;
        if clock.nodes == 0 {
            self.clock_free.push(c);
        }
    }

    pub(super) fn clock_scale(&self, c: u32) -> f32 {
        if c == 0 { 1.0 } else { self.clocks[c as usize].scale }
    }

    pub(super) fn clock_time(&self, c: u32) -> f64 {
        if c == 0 { self.now } else { self.clocks[c as usize].time }
    }

    #[inline]
    pub(crate) fn time_of(&self, t: usize) -> f64 {
        self.clock_time(self.t_clock[t])
    }

    #[inline]
    pub(super) fn frozen(&self, t: usize) -> bool {
        let c = self.t_clock[t];
        c != 0 && self.clocks[c as usize].scale == 0.0
    }

    fn clock_sparsity(&self) -> (usize, bool, bool) {
        let live_clocks = self.clocks.iter().skip(1).filter(|c| c.nodes > 0).count();
        let floor = (live_clocks + 1).saturating_mul(2).max(CLOCK_FLOOR);
        let vec_sparse = self.clocks.capacity() > floor || self.clock_free.capacity() > CLOCK_FLOOR;
        let map_target = self.node_clock.len().saturating_mul(2).max(CLOCK_FLOOR);
        let map_sparse = self.node_clock.capacity() > map_target.saturating_mul(2);
        (live_clocks, vec_sparse, map_sparse)
    }

    pub(super) fn clocks_sparse(&self) -> bool {
        if self.node_clock.is_empty() {
            return self.clocks.capacity() > 0
                || self.clock_free.capacity() > 0
                || self.node_clock.capacity() > 0;
        }
        let (_, vec_sparse, map_sparse) = self.clock_sparsity();
        vec_sparse || map_sparse
    }

    pub(super) fn compact_clocks(&mut self) {
        if self.node_clock.is_empty() {
            if self.clocks.capacity() > 0 {
                self.clocks = Vec::new();
            }
            if self.clock_free.capacity() > 0 {
                self.clock_free = Vec::new();
            }
            if self.node_clock.capacity() > 0 {
                self.node_clock = FxMap::default();
            }
            return;
        }
        let (live_clocks, vec_sparse, map_sparse) = self.clock_sparsity();
        if vec_sparse {
            let mut remap = vec![0u32; self.clocks.len()];
            let mut packed = Vec::with_capacity(live_clocks + 1);
            packed.push(SubClock { time: 0.0, scale: 1.0, nodes: 0 });
            for (old, &clock) in self.clocks.iter().enumerate().skip(1) {
                if clock.nodes == 0 {
                    continue;
                }
                remap[old] = packed.len() as u32;
                packed.push(clock);
            }
            for slot in self.node_clock.values_mut() {
                *slot = remap[*slot as usize];
            }
            for (t, meta) in self.t_meta.iter().enumerate() {
                if meta.is_alive() {
                    let c = self.t_clock[t];
                    if c != 0 {
                        self.t_clock[t] = remap[c as usize];
                    }
                }
            }
            self.clocks = packed;
            self.clock_free = Vec::new();
        }
        if map_sparse {
            let target = self.node_clock.len().saturating_mul(2).max(CLOCK_FLOOR);
            self.node_clock.shrink_to(target);
        }
    }

    /// Shifts every absolute time of track `t` by `delta`. Non-finite or zero offsets are ignored.
    pub(crate) fn rebase(&mut self, t: usize, delta: f64) {
        if !delta.is_finite() || delta == 0.0 {
            return;
        }
        self.resample(t);
        let l0 = self.t_lane0[t] as usize;
        for l in l0..l0 + self.t_n[t] as usize {
            self.l_layer[l].t0 += delta;
            self.l_layer[l].end += delta;
            let mut m = self.l_more[l];
            while m != NONE {
                let e = &mut self.extra[m as usize];
                e.layer.t0 += delta;
                e.layer.end += delta;
                m = e.next;
            }
            let mut p = self.l_pending[l];
            while p != NONE {
                self.pending[p as usize].at += delta;
                p = self.pending[p as usize].next;
            }
        }
        self.t_settle_at[t] += delta;
        self.t_next_due[t] += delta;
        self.t_meta[t].logical_at += delta;
    }
}
