//! Which tracks moved in the last tick, and which are set to move.
use super::{AnimationStore, TOUCH_LOG_CAP, TrackId};
use crate::props::{NodeId, PropId};

/// What a track is doing at this frame's time. The one place a hold is decided, so the tick,
/// [`running`](AnimationStore::running) and
/// [`waiting_until`](AnimationStore::waiting_until) can't disagree about whether frames are
/// needed.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Mode {
    /// It moves now: sample it.
    Moving,
    /// Its delayed start is due, but the tick that applies it hasn't run: it moves now, and
    /// still wants frames this instant.
    Due,
    /// It holds until a delayed start comes due at `due`, on its own clock's time.
    Waiting { due: f64 },
    /// It holds with nothing due: settled, and the tick retires it.
    Settled,
    /// It holds because its clock is stopped. It moves again when the clock does.
    Frozen,
}

impl Mode {
    /// Nothing on screen changes until something moves or wakes it, so no sample is needed.
    /// [`Mode::Settled`] is excluded so `tick` always retires settled tracks and emits events.
    pub(super) fn holds(self) -> bool {
        matches!(self, Mode::Waiting { .. } | Mode::Frozen)
    }
}

impl AnimationStore {
    /// What track `t` is doing at this frame's time: the one derivation of its hold.
    #[inline]
    pub(super) fn mode(&self, t: usize) -> Mode {
        if self.frozen(t) {
            return Mode::Frozen;
        }
        let now = self.time_of(t);
        let due = self.t_next_due[t];
        if self.t_settle_at[t] > now {
            return Mode::Moving;
        }
        if due > now {
            return if due.is_finite() { Mode::Waiting { due } } else { Mode::Settled };
        }
        Mode::Due
    }

    /// The track's timing or pose just changed, so the next tick samples it again even though
    /// it holds.
    pub(super) fn resample(&mut self, t: usize) {
        self.t_held[t] = false;
    }

    /// Whether track `id` is waiting on a delayed start with no segment moving yet.
    pub(crate) fn is_waiting_to_start(&self, id: TrackId) -> bool {
        if !self.contains(id) {
            return false;
        }
        let t = id.index as usize;
        let now = self.time_of(t);
        self.t_settle_at[t] <= now && self.t_next_due[t].is_finite()
    }

    /// Applies any delayed pending segments on `id` that are due at its current clock time.
    #[inline]
    pub(crate) fn flush_due_track(&mut self, id: TrackId) {
        if !self.contains(id) {
            return;
        }
        let t = id.index as usize;
        let now = self.time_of(t);
        if self.t_next_due[t] <= now {
            self.apply_due(t, now);
        }
    }
}

impl AnimationStore {
    /// Monotonic count of filtered (spatial by default) deactivated/settled and ticked-`set`
    /// touches appended to the bounded touch ring. Pass back to [`Self::touches_since`].
    #[inline]
    pub fn touch_seq(&self) -> u64 {
        self.touch_seq
    }

    /// Monotonic count of all deactivated/settled and ticked-`set` touches, including properties
    /// excluded from [`Self::touch_seq`] by [`Self::set_touch_log_filter`] (such as opacity,
    /// hover-group opacity tracks, and masks).
    #[inline]
    #[doc(hidden)]
    pub fn any_touch_seq(&self) -> u64 {
        self.any_touch_seq
    }

    /// Returns `Some((head, tail))` covering every `(NodeId, PropId)` that settled, deactivated,
    /// or was directly `set` and ticked since `since`, or `None` if more than the ring capacity
    /// elapsed (callers should treat all tracked state as dirty). Allocation-free.
    #[inline]
    pub fn touches_since(&self, since: u64) -> Option<(&[(NodeId, PropId)], &[(NodeId, PropId)])> {
        let count = self.touch_seq.wrapping_sub(since);
        if count == 0 {
            return Some((&[], &[]));
        }
        if count > TOUCH_LOG_CAP as u64 {
            return None;
        }
        let len = count as usize;
        let cap = self.touch_log.len();
        let start = (since as usize) & (TOUCH_LOG_CAP - 1);
        if len > cap || start >= cap {
            return None;
        }
        if start + len <= cap {
            Some((&self.touch_log[start..start + len], &[]))
        } else if cap == TOUCH_LOG_CAP {
            let first = cap - start;
            Some((&self.touch_log[start..], &self.touch_log[..len - first]))
        } else {
            None
        }
    }

    /// Tracks sampled (or `set`) in the last tick: what changed on screen.
    pub fn touched(&self) -> impl Iterator<Item = (NodeId, PropId)> + '_ {
        self.touched_tracks().map(|(_, node, prop)| (node, prop))
    }

    /// Tracks animating now, ticked yet or not: what's set to move.
    pub fn active(&self) -> impl Iterator<Item = (NodeId, PropId)> + '_ {
        self.active.iter().map(|&t| {
            let m = &self.t_meta[t as usize];
            (m.node, m.prop)
        })
    }

    /// When everything running only waits for a delayed start, holding still until then: the
    /// store time the first of them starts. `None` while anything moves, or nothing waits. A
    /// host can sleep until then rather than draw frames that show nothing new. Tracks on a
    /// stopped clock don't count, as in [`running`](Self::running).
    pub fn waiting_until(&self) -> Option<f64> {
        let mut first = f64::INFINITY;
        for &t in &self.active {
            let t = t as usize;
            match self.mode(t) {
                Mode::Waiting { due } => {
                    let now = self.time_of(t);
                    let k = self.clock_scale(self.t_clock[t]) as f64;
                    first = first.min(self.now + (due - now).max(0.0) / k);
                }
                // Due but not yet applied: wake now, as a delayed start that came due.
                Mode::Due => first = first.min(self.now),
                // A stopped clock never comes due on its own.
                Mode::Frozen => {}
                // Moving, or settled and about to be retired: frames are needed now.
                Mode::Moving | Mode::Settled => return None,
            }
        }
        first.is_finite().then_some(first)
    }

    /// Like [`touched`](Self::touched), with track ids.
    pub fn touched_tracks(&self) -> impl Iterator<Item = (TrackId, NodeId, PropId)> + '_ {
        self.touched.iter().filter(|&&id| self.contains(id)).map(|&id| {
            let m = &self.t_meta[id.index as usize];
            (id, m.node, m.prop)
        })
    }

    /// True when at least one live track for `prop` is currently active, was sampled or `set` in
    /// the last [`tick`](Self::tick), or has a pending `set` awaiting the next `tick`.
    #[inline]
    #[doc(hidden)]
    pub fn has_active_or_touched_prop(&self, prop: PropId) -> bool {
        if !self.has_prop_bucket(prop) {
            return false;
        }
        let matches = |&id: &TrackId| {
            self.t_meta
                .get(id.index as usize)
                .is_some_and(|m| m.is_alive() && m.generation == id.generation && m.prop == prop)
        };
        self.active.iter().any(|&t| self.t_meta[t as usize].prop == prop)
            || self.touched.iter().any(matches)
            || self.set_touched.iter().any(matches)
    }

    /// True when `node` currently owns at least one live track in this store.
    #[inline]
    #[doc(hidden)]
    pub fn has_node_tracks(&self, node: NodeId) -> bool {
        if self.node_head.is_empty() {
            return false;
        }
        let mut t = self.node_head.get(&node.0).copied().unwrap_or(super::NONE);
        while t != super::NONE {
            let meta = &self.t_meta[t as usize];
            if meta.is_alive() {
                return true;
            }
            t = meta.node_next;
        }
        false
    }

    /// Order-independent `(count, hash)` fingerprint of every live track currently owned by
    /// `node` (property ID, lane count, and raw `l_value` bit patterns), returning `(0, 0)` when
    /// `node` owns no live tracks. Distinguishes absent tracks from any present value (including
    /// `0.0` and `NaN` bit patterns) and is invariant to track insertion order.
    #[inline]
    pub fn node_tracks_fingerprint(&self, node: NodeId) -> (u32, u64) {
        self.node_tracks_fingerprint_inner(node, None).1
    }

    /// Like [`Self::node_tracks_fingerprint`], skipping live tracks matching `skip_prop`.
    #[inline]
    #[doc(hidden)]
    pub fn node_tracks_fingerprint_except(&self, node: NodeId, skip_prop: PropId) -> (u32, u64) {
        self.node_tracks_fingerprint_inner(node, Some(skip_prop)).1
    }

    /// Returns `(is_animating, fingerprint)` for `node` in at most one `node_head` probe.
    /// `skip_prop` is omitted from `fingerprint` while still counting toward `is_animating`.
    #[inline]
    #[doc(hidden)]
    pub fn node_animating_and_fingerprint_except(&self, node: NodeId, skip_prop: PropId) -> (bool, (u32, u64)) {
        self.node_tracks_fingerprint_inner(node, Some(skip_prop))
    }

    #[inline]
    fn node_tracks_fingerprint_inner(&self, node: NodeId, skip_prop: Option<PropId>) -> (bool, (u32, u64)) {
        if self.node_head.is_empty() {
            return (false, (0, 0));
        }
        let Some(&head) = self.node_head.get(&node.0) else {
            return (false, (0, 0));
        };
        let (mut animating, mut count, mut acc) = (false, 0_u32, 0_u64);
        let mut t = head;
        while t != super::NONE {
            let idx = t as usize;
            let meta = self.t_meta[idx];
            if self.t_slot[idx] != super::NONE {
                animating = true;
            }
            if meta.is_alive() && skip_prop != Some(meta.prop) {
                let l0 = self.t_lane0[idx] as usize;
                let n = self.t_n[idx] as usize;
                let mut h = (u64::from(meta.prop.0) << 8) | n as u64;
                for &v in &self.l_value[l0..l0 + n] {
                    h ^= u64::from(v.to_bits()).wrapping_mul(0x9e37_79b9_7f4a_7c15);
                    h = h.rotate_left(27).wrapping_mul(0xbf58_476d_1ce4_e5b9);
                }
                h ^= h >> 30;
                h = h.wrapping_mul(0xbf58_476d_1ce4_e5b9);
                h ^= h >> 27;
                h = h.wrapping_mul(0x94d0_49bb_1331_11eb);
                h ^= h >> 31;
                acc = acc.wrapping_add(h);
                count = count.wrapping_add(1);
            }
            t = meta.node_next;
        }
        (animating, (count, acc))
    }

    /// Visits every live `(prop, track_id)` currently linked to `node`.
    pub(crate) fn for_each_node_track(&self, node: NodeId, mut f: impl FnMut(PropId, TrackId)) {
        if self.node_head.is_empty() {
            return;
        }
        let mut t = self.node_head.get(&node.0).copied().unwrap_or(super::NONE);
        while t != super::NONE {
            let idx = t as usize;
            let meta = self.t_meta[idx];
            if meta.is_alive() {
                f(meta.prop, self.id_of(idx));
            }
            t = meta.node_next;
        }
    }
}

impl AnimationStore {
    /// Moves track `t`'s lanes by `d` (value, target and anything scheduled) and leaves the motion
    /// on them as it is: the same motion in coordinates shifted under it.
    pub(crate) fn translate(&mut self, t: usize, d: &[f32]) {
        let l0 = self.t_lane0[t] as usize;
        for (i, &d) in d.iter().enumerate().take(self.t_n[t] as usize) {
            if d == 0.0 {
                continue;
            }
            let l = l0 + i;
            self.l_target[l] += d;
            self.l_origin[l] += d;
            self.l_value[l] += d;
            let mut p = self.l_pending[l];
            while p != super::NONE {
                self.pending[p as usize].target += d;
                p = self.pending[p as usize].next;
            }
        }
        self.mark_set_touched(t);
    }
}

#[cfg(test)]
#[path = "tracks_tests.rs"]
mod tests;
