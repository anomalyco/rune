//! The animation store: every animated property of every node, in flat arrays the render thread
//! samples once per frame.
//!
//! - **Struct of arrays.** Lane targets, values, velocities and segments live in parallel `Vec`s;
//!   a track (one property of one node) is a contiguous run of lanes.
//! - **Only active tracks cost anything.** `tick` walks a dense list of active track indices.
//!   Settled tracks snap to `(target, 0)`, leave the list and cost nothing until retargeted.
//! - **No allocation per frame.** Pools for additive layers and delayed events use intrusive free
//!   lists, and the event and touched buffers keep their capacity.
//! - **Ids, not references.** `NodeId` + `Prop<T>` or a generational `TrackId`.

use core::num::NonZeroU32;
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

use crate::carry::Carry;
use crate::curve::{Anim, Blend, Curve, Decay};
use crate::layer::{Kind, Layer};
use crate::props::{NodeId, Prop, PropClass, PropId, prop};
use crate::spring::Spring;
use crate::value::{Animatable, MAX_LANES, lanes};

mod clock;
mod compact;
mod lanes;
mod raw;
mod snapshot;
mod started;
mod tracks;
mod typed;

#[doc(hidden)]
pub use self::snapshot::TrackSnapshot;

use self::tracks::Mode;

const NONE: u32 = u32::MAX;
const TOUCH_LOG_CAP: usize = 256;
const _: () = assert!(TOUCH_LOG_CAP.is_power_of_two());

#[inline]
fn is_default_spatial_touch(prop_id: PropId, class: PropClass) -> bool {
    matches!(
        class,
        PropClass::Spatial
            | PropClass::Scale
            | PropClass::Gesture
            | PropClass::Presence
            | PropClass::Shape
    ) && prop_id != prop::RADIUS.id
        && prop_id != prop::MASK.id
        && prop_id != prop::PRESENCE_OPACITY.id
}

/// A generational handle to one track.
///
/// `generation` starts at `1` and wraps `u32::MAX -> 1` via [`NonZeroU32`] so `Option<TrackId>`
/// niche-packs into 8 bytes (keeping each 4-track `HotTrackSlab` entry at 32 B).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TrackId {
    index: u32,
    generation: NonZeroU32,
}

const _: () = assert!(core::mem::size_of::<TrackId>() == 8);
const _: () = assert!(core::mem::size_of::<Option<TrackId>>() == 8);

#[inline]
const fn next_generation(generation: NonZeroU32) -> NonZeroU32 {
    match NonZeroU32::new(generation.get().wrapping_add(1)) {
        Some(next) => next,
        None => NonZeroU32::MIN,
    }
}

impl TrackId {
    pub(crate) fn index_usize(self) -> usize {
        self.index as usize
    }

    #[cfg(test)]
    pub(crate) const fn generation_raw(self) -> u32 {
        self.generation.get()
    }
}

/// What happened during a tick (or since the last one).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MotionEvent {
    /// The track reached `(target, 0)` and went dormant.
    Settled { track: TrackId, node: NodeId, prop: PropId },
    /// An animation started with `.completion(token)` finished (`finished`), or was replaced by a
    /// newer animation before it did (`!finished`).
    Completed { token: u64, node: NodeId, prop: PropId, finished: bool },
}

/// How a released gesture continues.
#[derive(Clone, Copy, Debug)]
pub enum Release<T> {
    /// Spring to a target, starting from the release velocity.
    Spring { target: T, spring: Spring },
    /// Coast with exponential decay to the projected rest point.
    Decay(Decay),
    /// Coast, but if the projection leaves `[min, max]`, spring onto the bound with the velocity
    /// the value has when it reaches it (scroll views). If it is already out of bounds
    /// (rubber-banded), spring straight back.
    DecayClamped { decay: Decay, min: T, max: T, spring: Spring },
}

#[derive(Clone, Copy)]
struct Extra {
    layer: Layer,
    next: u32,
}

#[derive(Clone, Copy)]
struct Pending {
    at: f64,
    target: f32,
    /// NaN: inherit.
    velocity: f32,
    curve: Curve,
    blend: Blend,
    /// `None`: derive from `PropClass::eps(pixel_scale)` when due.
    rest_within: Option<f32>,
    next: u32,
}

const META_ALIVE: u8 = 1 << 0;
/// Set on tracks created or updated through `Scene` (so `Scene::shrink_to_live` can safely
/// retire settled at-base tracks and recreate them from `Scene::base` on demand). Cleared on
/// direct `AnimationStore` / `Choreography` writes so explicitly seeded tracks survive compaction.
const META_SCENE_OWNED: u8 = 1 << 1;
/// This flight, not the property or the node, originated in a layout reflow.
const META_REFLOW: u8 = 1 << 2;

#[derive(Clone, Copy)]
struct Meta {
    node: NodeId,
    prop: PropId,
    class: PropClass,
    generation: NonZeroU32,
    flags: u8,
    epoch: u32,
    token: u64,
    logical_at: f64,
    node_next: u32,
}

/// A fast, unkeyed hasher for small fixed-size keys (ids, glyph keys) that no input chooses.
#[derive(Default)]
pub struct Fx(u64);
impl Hasher for Fx {
    fn write(&mut self, bytes: &[u8]) {
        let mut chunks = bytes.chunks_exact(8);
        for chunk in &mut chunks {
            self.add(u64::from_ne_bytes([
                chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
            ]));
        }
        let rem = chunks.remainder();
        if !rem.is_empty() {
            let mut tail = [0u8; 8];
            tail[..rem.len()].copy_from_slice(rem);
            self.add(u64::from_ne_bytes(tail));
        }
        self.add(bytes.len() as u64);
    }
    fn write_u8(&mut self, i: u8) {
        self.add(i as u64)
    }
    fn write_u16(&mut self, i: u16) {
        self.add(i as u64)
    }
    fn write_u32(&mut self, i: u32) {
        self.add(i as u64)
    }
    fn write_u64(&mut self, i: u64) {
        self.add(i)
    }
    fn write_usize(&mut self, i: usize) {
        self.add(i as u64)
    }
    fn finish(&self) -> u64 {
        self.0
    }
}
impl Fx {
    #[inline]
    fn add(&mut self, i: u64) {
        self.0 = (self.0.rotate_left(5) ^ i).wrapping_mul(0x51_7c_c1_b7_27_22_0a_95);
    }
}
pub(crate) type FxMap<K, V> = HashMap<K, V, BuildHasherDefault<Fx>>;

/// A clock some nodes' tracks run on instead of the store's: it advances by `dt × scale` each
/// time the store's time moves. Nodes at the same scale share one; `nodes == 0` marks it free.
#[derive(Clone, Copy)]
struct SubClock {
    time: f64,
    scale: f32,
    nodes: u32,
}

/// Optional diagnostics for inherited spatial spring retargets (points per second).
#[derive(Clone, Copy, Debug, Default)]
pub struct RetargetAudit {
    pub lanes: u64,
    pub max_velocity_error: f32,
}

/// All animated properties, sampled together at one presentation time.
pub struct AnimationStore {
    now: f64,
    pixel_scale: f32,
    reduced_motion: bool,

    l_target: Vec<f32>,
    /// Reversing-adjusted start value per lane for `Blend::Proportional` tween scaling.
    l_origin: Vec<f32>,
    l_value: Vec<f32>,
    l_vel: Vec<f32>,
    l_layer: Vec<Layer>,
    l_more: Vec<u32>,
    l_pending: Vec<u32>,
    l_pending_tail: Vec<u32>,
    l_curve: Vec<Curve>,
    lane_free: Vec<Vec<u32>>,

    t_lane0: Vec<u32>,
    t_n: Vec<u8>,
    t_settle_at: Vec<f64>,
    t_next_due: Vec<f64>,
    t_slot: Vec<u32>,
    t_meta: Vec<Meta>,
    /// The track's clock: 0 is the store's own, otherwise an index into `clocks`.
    t_clock: Vec<u32>,
    /// Sampled at its held pose by the last tick (in whichever [`Mode`] it holds), so `tick`
    /// can skip it until [`mode`](Self::mode) says it moves. [`resample`](Self::resample)
    /// clears it wherever a track's timing or pose changes.
    t_held: Vec<bool>,
    track_free: Vec<u32>,
    /// Minimum generation assigned to newly pushed or relocated track slots; bumped past all seen
    /// generations whenever compaction discards dead slots. Wraps `u32::MAX -> 1` to keep
    /// `NonZeroU32` valid (avoiding `0` rather than guaranteeing infinite ABA prevention).
    min_generation: NonZeroU32,

    /// Index 0 stands for the store's own clock and is never read.
    clocks: Vec<SubClock>,
    clock_free: Vec<u32>,
    node_clock: FxMap<u64, u32>,

    active: Vec<u32>,
    /// With the generation they had, so a track freed (or its slot reused) since drops out
    /// where these are read, and freeing a track never scans them.
    touched: Vec<TrackId>,
    set_touched: Vec<TrackId>,
    /// Monotonic count of deactivated/settled and ticked-`set` touches appended to `touch_log`.
    touch_seq: u64,
    /// Monotonic count of all deactivated/settled and ticked-`set` touches before `touch_filter`.
    any_touch_seq: u64,
    /// Monotonic count of live tracks freed (`remove`, `remove_node`, or base-track retirement).
    track_remove_gen: u64,
    /// Lazily allocated bounded ring (power-of-two `TOUCH_LOG_CAP`) preserving `(NodeId, PropId)`
    /// across ticks after `touched` is cleared, without unbounded growth when no reader attaches.
    touch_log: Vec<(NodeId, PropId)>,
    touch_filter: Option<fn(PropId) -> bool>,
    /// Tracks started or retargeted since the last tick, and between the two before (`started`).
    starts: Vec<TrackId>,
    ticked_starts: Vec<TrackId>,

    extra: Vec<Extra>,
    extra_free: u32,
    pending: Vec<Pending>,
    pending_free: u32,

    index: FxMap<(u64, u16), u32>,
    node_head: FxMap<u64, u32>,
    /// Exact per-bucket `(prop.0 & 127)` live-track counts backing `prop_mask` (0..63 built-ins
    /// and 64..127 custom runtime properties stay disjoint).
    prop_counts: [u32; 128],
    /// Bit `k` is set iff at least one live track in `index` has `(prop.0 & 127) == k`.
    prop_mask: u128,

    events: Carry<MotionEvent>,
    retarget_audit: Option<RetargetAudit>,
}

impl Default for AnimationStore {
    fn default() -> Self {
        Self::new()
    }
}

impl AnimationStore {
    #[inline(always)] #[doc(hidden)]
    pub fn has_prop_bucket(&self, prop: PropId) -> bool {
        (self.prop_mask & (1_u128 << (prop.0 & 127))) != 0
    }

    #[inline(always)]
    pub(crate) fn note_prop_insert(&mut self, prop: PropId) {
        let b = (prop.0 & 127) as usize;
        self.prop_counts[b] += 1;
        self.prop_mask |= 1_u128 << b;
    }

    #[inline(always)]
    pub(crate) fn note_prop_remove(&mut self, prop: PropId) {
        let b = (prop.0 & 127) as usize;
        debug_assert!(self.prop_counts[b] > 0);
        self.prop_counts[b] -= 1;
        if self.prop_counts[b] == 0 {
            self.prop_mask &= !(1_u128 << b);
        }
    }

    pub fn new() -> Self {
        AnimationStore {
            now: 0.0,
            pixel_scale: 2.0,
            reduced_motion: false,
            l_target: Vec::new(),
            l_origin: Vec::new(),
            l_value: Vec::new(),
            l_vel: Vec::new(),
            l_layer: Vec::new(),
            l_more: Vec::new(),
            l_pending: Vec::new(),
            l_pending_tail: Vec::new(),
            l_curve: Vec::new(),
            lane_free: (0..=MAX_LANES).map(|_| Vec::new()).collect(),
            t_lane0: Vec::new(),
            t_n: Vec::new(),
            t_settle_at: Vec::new(),
            t_next_due: Vec::new(),
            t_slot: Vec::new(),
            t_meta: Vec::new(),
            t_clock: Vec::new(),
            t_held: Vec::new(),
            track_free: Vec::new(),
            min_generation: NonZeroU32::MIN,
            clocks: Vec::new(),
            clock_free: Vec::new(),
            node_clock: FxMap::default(),
            active: Vec::new(),
            touched: Vec::new(),
            set_touched: Vec::new(),
            touch_seq: 0,
            any_touch_seq: 0,
            track_remove_gen: 0,
            touch_log: Vec::new(),
            touch_filter: None,
            starts: Vec::new(),
            ticked_starts: Vec::new(),
            extra: Vec::new(),
            extra_free: NONE,
            pending: Vec::new(),
            pending_free: NONE,
            index: FxMap::default(),
            node_head: FxMap::default(),
            prop_counts: [0; 128],
            prop_mask: 0,
            events: Carry::new(),
            retarget_audit: None,
        }
    }

    /// Pre-sizes for `tracks` tracks of about `lanes_per_track` lanes, so even the first frames
    /// don't allocate.
    pub fn with_capacity(tracks: usize, lanes_per_track: usize) -> Self {
        let mut s = Self::new();
        let lanes = tracks * lanes_per_track;
        s.l_target.reserve(lanes);
        s.l_origin.reserve(lanes);
        s.l_value.reserve(lanes);
        s.l_vel.reserve(lanes);
        s.l_layer.reserve(lanes);
        s.l_more.reserve(lanes);
        s.l_pending.reserve(lanes);
        s.l_pending_tail.reserve(lanes);
        s.l_curve.reserve(lanes);
        s.t_lane0.reserve(tracks);
        s.t_n.reserve(tracks);
        s.t_settle_at.reserve(tracks);
        s.t_next_due.reserve(tracks);
        s.t_slot.reserve(tracks);
        s.t_meta.reserve(tracks);
        s.t_clock.reserve(tracks);
        s.t_held.reserve(tracks);
        s.active.reserve(tracks);
        s.touched.reserve(tracks);
        s.events.reserve(tracks * 2);
        s.index.reserve(tracks);
        s.node_head.reserve(tracks);
        s
    }

    // ------------------------------------------------------------------------------------------
    // Time and policy

    /// The presentation time animations are applied at and sampled for (seconds, from a [`crate::Clock`]).
    pub fn now(&self) -> f64 {
        self.now
    }

    /// Opt-in trace diagnostics; disabled in normal rendering. Measures inherited spatial
    /// spring velocity at actual retarget boundaries, excluding deliberate instant cuts.
    pub fn audit_retargets(&mut self, enabled: bool) {
        self.retarget_audit = enabled.then(RetargetAudit::default);
    }

    pub fn take_retarget_audit(&mut self) -> RetargetAudit {
        self.retarget_audit.as_mut().map(std::mem::take).unwrap_or_default()
    }

    /// Sets the frame's target presentation time. Apply this frame's commits after this, then `tick`.
    ///
    /// Non-finite timestamps (`NaN`, `±inf`) are ignored so they cannot poison the store or active
    /// sub-clocks.
    pub fn set_time(&mut self, t: f64) {
        if !t.is_finite() {
            return;
        }
        let dt = t - self.now;
        self.now = t;
        if self.node_clock.is_empty() {
            return;
        }
        for c in self.clocks.iter_mut().skip(1).filter(|c| c.nodes > 0 && c.scale != 0.0) {
            c.time += dt * c.scale as f64;
        }
    }

    /// `set_time(t)` then `tick()`.
    pub fn tick_at(&mut self, t: f64) {
        self.set_time(t);
        self.tick();
    }

    /// Device pixels per point; sets settle thresholds below the 1/64 px snap quantum.
    /// Non-finite and non-positive scales are ignored; positive scales below `1.0` clamp to `1.0`.
    pub fn set_pixel_scale(&mut self, scale: f32) {
        if !scale.is_finite() || scale <= 0.0 {
            return;
        }
        self.pixel_scale = scale.max(1.0);
    }

    pub fn pixel_scale(&self) -> f32 {
        self.pixel_scale
    }

    /// The OS Reduce Motion setting. Applied per property class to every new animation.
    pub fn set_reduced_motion(&mut self, on: bool) {
        self.reduced_motion = on;
    }

    pub fn reduced_motion(&self) -> bool {
        self.reduced_motion
    }

    // ------------------------------------------------------------------------------------------
    // The frame

    /// Overrides the predicate deciding which deactivated/settled and ticked-`set` tracks enter the
    /// bounded touch ring ([`Self::touch_seq`] / [`Self::touches_since`]). By default only
    /// bounds-affecting property classes are recorded (excluding `Opacity`, `Blur`, `Color`,
    /// `Rotation`, `Other`, `RADIUS`, `MASK`, and `PRESENCE_OPACITY`).
    #[inline]
    pub fn set_touch_log_filter(&mut self, filter: fn(PropId) -> bool) {
        self.touch_filter = Some(filter);
    }

    #[inline]
    pub(crate) fn record_touch(&mut self, node: NodeId, prop_id: PropId, class: PropClass) {
        self.any_touch_seq = self.any_touch_seq.wrapping_add(1);
        let keep = match self.touch_filter {
            Some(f) => f(prop_id),
            None => is_default_spatial_touch(prop_id, class),
        };
        if !keep {
            return;
        }
        let idx = (self.touch_seq as usize) & (TOUCH_LOG_CAP - 1);
        if self.touch_log.len() < TOUCH_LOG_CAP {
            // Reserve the full ring once on the first recorded touch so steady-frame ticks avoid
            // incremental `Vec` doubling reallocations before reaching `TOUCH_LOG_CAP`.
            if self.touch_log.is_empty() {
                self.touch_log.reserve_exact(TOUCH_LOG_CAP);
            }
            self.touch_log.push((node, prop_id));
        } else {
            self.touch_log[idx] = (node, prop_id);
        }
        self.touch_seq = self.touch_seq.wrapping_add(1);
    }

    /// Samples every active track at `now()`, applies due delayed animations, settles finished
    /// tracks. Allocation-free once buffers have grown to the working-set size.
    pub fn tick(&mut self) {
        self.events.begin();
        self.touched.clear();
        for i in 0..self.set_touched.len() {
            let id = self.set_touched[i];
            if let Some(m) = self.t_meta.get(id.index as usize)
                && m.is_alive()
                && m.generation == id.generation
            {
                let (node, prop_id, class) = (m.node, m.prop, m.class);
                self.touched.push(id);
                self.record_touch(node, prop_id, class);
            }
        }
        self.set_touched.clear();
        std::mem::swap(&mut self.starts, &mut self.ticked_starts);
        self.starts.clear();
        let clocked = !self.node_clock.is_empty();
        let mut i = 0;
        while i < self.active.len() {
            let t = self.active[i] as usize;
            let now = if clocked { self.time_of(t) } else { self.now };
            // Nothing moves on a stopped clock, or on a track that only waits for a delayed
            // start: once sampled where it holds, it isn't touched again until it moves.
            let mode = self.mode(t);
            if mode.holds() && self.t_held[t] {
                i += 1;
                continue;
            }
            self.touched.push(TrackId { index: t as u32, generation: self.t_meta[t].generation });
            if self.t_next_due[t] <= now {
                self.apply_due(t, now);
            }
            self.t_held[t] = self.mode(t).holds();
            let l0 = self.t_lane0[t] as usize;
            let n = self.t_n[t] as usize;
            let range = l0..l0 + n;
            let mut stacked = false;
            {
                // One bounds check per track, then straight-line lane sampling.
                let layers = &self.l_layer[range.clone()];
                let more = &self.l_more[range.clone()];
                let targets = &self.l_target[range.clone()];
                let values = &mut self.l_value[range.clone()];
                let vels = &mut self.l_vel[range.clone()];
                for k in 0..n {
                    let (o, v) = layers[k].sample(now);
                    values[k] = targets[k] + o;
                    vels[k] = v;
                    stacked |= more[k] != NONE;
                }
            }
            if stacked {
                for l in range {
                    if self.l_more[l] != NONE {
                        let (o2, v2) = self.sample_extra(l, now);
                        self.l_value[l] += o2;
                        self.l_vel[l] += v2;
                    }
                }
            }
            if now >= self.t_settle_at[t] && self.t_next_due[t] == f64::INFINITY {
                self.settle(t);
                self.deactivate(t, i);
                continue;
            }
            i += 1;
        }
        self.events.end();
    }

    /// Events since the previous tick (settles, completions).
    pub fn events(&self) -> &[MotionEvent] {
        self.events.as_slice()
    }

    /// Marks every event pushed so far (including post-tick removals in `Scene::frame`) as
    /// reported for this frame so the next `tick` drains them without duplicating delivery.
    pub(crate) fn seal_events(&mut self) {
        self.events.end();
    }

    /// The values presented at the last tick for a track, as raw lanes.
    pub fn values_of(&self, id: TrackId) -> Option<&[f32]> {
        self.contains(id).then(|| self.lane_values(id.index as usize))
    }

    /// Where each lane of a track comes to rest (its latest target, delayed ones included),
    /// into `out`. False when the track is gone.
    pub(crate) fn targets_of(&self, id: TrackId, out: &mut [f32]) -> bool {
        if !self.contains(id) {
            return false;
        }
        let t = id.index as usize;
        let l0 = self.t_lane0[t] as usize;
        for (k, slot) in out.iter_mut().enumerate().take(self.t_n[t] as usize) {
            *slot = self.final_target(l0 + k);
        }
        true
    }

    /// Is the track currently animating?
    pub fn is_active(&self, id: TrackId) -> bool {
        self.contains(id) && self.t_slot[id.index as usize] != NONE
    }

    /// Exact `(value, velocity)` lanes of a track at `now()`, into `x` and `v`.
    pub(crate) fn sample_exact(&self, id: TrackId, x: &mut [f32], v: &mut [f32]) -> bool {
        if !self.contains(id) {
            return false;
        }
        let t = id.index as usize;
        let l0 = self.t_lane0[t] as usize;
        let now = self.time_of(t);
        for i in 0..self.t_n[t] as usize {
            let (a, b) = self.sample_lane(l0 + i, now);
            x[i] = a;
            v[i] = b;
        }
        true
    }

    /// Remember a reflow until this track lands or takes a new target.
    #[doc(hidden)]
    pub fn mark_reflow<T>(&mut self, node: NodeId, prop: Prop<T>) {
        if self.active.is_empty() {
            return;
        }
        if let Some(&t) = self.index.get(&(node.0, prop.id.0))
            && self.t_slot[t as usize] != NONE
        {
            self.t_meta[t as usize].flags |= META_REFLOW;
        }
    }

    #[doc(hidden)]
    pub fn is_reflowing<T>(&self, node: NodeId, prop: Prop<T>) -> bool {
        !self.active.is_empty() && self.index.get(&(node.0, prop.id.0))
            .is_some_and(|&t| self.t_meta[t as usize].flags & META_REFLOW != 0)
    }

    #[inline]
    pub fn active_len(&self) -> usize {
        self.active.len()
    }

    /// Some track is animating on a clock that moves. Tracks held by a stopped clock don't count.
    pub fn running(&self) -> bool {
        if self.node_clock.is_empty() {
            return !self.active.is_empty();
        }
        self.active.iter().any(|&t| !matches!(self.mode(t as usize), Mode::Frozen))
    }

    #[inline]
    pub fn track_len(&self) -> usize {
        self.index.len()
    }

    /// Estimates heap bytes retained by this animation store's lane, track, pool, and map tables.
    pub fn estimated_bytes(&self) -> usize {
        let lane_free_inner = self
            .lane_free
            .iter()
            .fold(0usize, |acc, v| acc.saturating_add(v.capacity().saturating_mul(size_of::<u32>())));
        [
            self.l_target.capacity().saturating_mul(size_of::<f32>()),
            self.l_origin.capacity().saturating_mul(size_of::<f32>()),
            self.l_value.capacity().saturating_mul(size_of::<f32>()),
            self.l_vel.capacity().saturating_mul(size_of::<f32>()),
            self.l_layer.capacity().saturating_mul(size_of::<Layer>()),
            self.l_more.capacity().saturating_mul(size_of::<u32>()),
            self.l_pending.capacity().saturating_mul(size_of::<u32>()),
            self.l_pending_tail.capacity().saturating_mul(size_of::<u32>()),
            self.l_curve.capacity().saturating_mul(size_of::<Curve>()),
            self.lane_free.capacity().saturating_mul(size_of::<Vec<u32>>()),
            lane_free_inner,
            self.t_lane0.capacity().saturating_mul(size_of::<u32>()),
            self.t_n.capacity().saturating_mul(size_of::<u8>()),
            self.t_settle_at.capacity().saturating_mul(size_of::<f64>()),
            self.t_next_due.capacity().saturating_mul(size_of::<f64>()),
            self.t_slot.capacity().saturating_mul(size_of::<u32>()),
            self.t_meta.capacity().saturating_mul(size_of::<Meta>()),
            self.t_clock.capacity().saturating_mul(size_of::<u32>()),
            self.t_held.capacity().saturating_mul(size_of::<bool>()),
            self.track_free.capacity().saturating_mul(size_of::<u32>()),
            self.clocks.capacity().saturating_mul(size_of::<SubClock>()),
            self.clock_free.capacity().saturating_mul(size_of::<u32>()),
            self.node_clock.capacity().saturating_mul(size_of::<(u64, u32)>() + 1),
            self.active.capacity().saturating_mul(size_of::<u32>()),
            self.touched.capacity().saturating_mul(size_of::<TrackId>()),
            self.set_touched.capacity().saturating_mul(size_of::<TrackId>()),
            self.starts.capacity().saturating_mul(size_of::<TrackId>()),
            self.ticked_starts.capacity().saturating_mul(size_of::<TrackId>()),
            self.extra.capacity().saturating_mul(size_of::<Extra>()),
            self.pending.capacity().saturating_mul(size_of::<Pending>()),
            self.index.capacity().saturating_mul(size_of::<((u64, u16), u32)>() + 1),
            self.node_head.capacity().saturating_mul(size_of::<(u64, u32)>() + 1),
            self.events.capacity().saturating_mul(size_of::<MotionEvent>()),
        ]
        .into_iter()
        .fold(0usize, usize::saturating_add)
    }
}

impl Meta {
    fn new(node: NodeId, prop: PropId, class: PropClass, generation: NonZeroU32, node_next: u32) -> Meta {
        Meta { node, prop, class, generation, flags: META_ALIVE, epoch: 0, token: 0, logical_at: f64::NEG_INFINITY, node_next }
    }

    #[inline]
    fn is_alive(self) -> bool {
        self.flags & META_ALIVE != 0
    }

    #[inline]
    fn mark_dead(&mut self) {
        self.flags &= !META_ALIVE;
    }

    #[inline]
    fn is_scene_owned(self) -> bool {
        self.flags & META_SCENE_OWNED != 0
    }

    #[inline]
    fn set_scene_owned(&mut self, owned: bool) {
        if owned {
            self.flags |= META_SCENE_OWNED;
        } else {
            self.flags &= !META_SCENE_OWNED;
        }
    }
}

#[cfg(test)]
impl AnimationStore {
    pub(crate) fn set_track_generation_for_test(&mut self, id: TrackId, generation: NonZeroU32) {
        if let Some(meta) = self.t_meta.get_mut(id.index as usize) {
            meta.generation = generation;
        }
    }
}
