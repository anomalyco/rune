//! The presented tree the render thread owns: presence (exits that stay mounted), layout animation
//! by edges, screen-space travel, matched geometry, and the per-frame [`Presented`] output.

use crate::carry::Carry;
use crate::curve::{Anim, Curve};
use crate::props::{NodeId, Prop, PropId, prop};
use crate::snap::{SnapScale, snap_rect};
use crate::spring::{Spring, SpringPair};
use crate::store::{AnimationStore, FxMap, MotionEvent, TrackId};
use crate::trace::{Intent, MotionTrace, flags};
use crate::transition::{Effect, Reveal, Transition};
use crate::value::{Animatable, Color, Corners, MAX_LANES, Rect, Sides, Transform, Vec2, lanes};

mod compact;
mod control;
mod external;
mod frame;
mod intern;
mod layout;
mod phase;
mod presence; mod presence_snapshot;
mod props;
mod resting;
mod sparse;
mod storage;
mod trailing;
mod travel;
mod tree;

pub use external::{ExternalSlot, SCENE_NONE};
use intern::{TransitionId, TransitionTable, VisualId, VisualTable};
use layout::D;
use phase::{Act, Event as PhaseEvent, Presence, sample_fx_split};
#[doc(hidden)]
pub use presence_snapshot::{PresenceMotionSnapshot, PresencePoseSample};
#[doc(hidden)]
pub use resting::{AncestorPose, RigidChildPose};
use resting::{PrevActivePose, RestingStore, SlotRef, decode_slot, encode_resting};
use sparse::{FLAG_ALIVE, is_default_anchor, rect_edges_roundtrip_exact};
use storage::{HotTrackSlab, LastPose, PresenceSlab, PresenceSlot, PresentedExtra};

const NONE: u32 = u32::MAX;
const B: usize = prop::BUILTIN_COUNT;

/// Width-leads ratio for the X axis spring (native morph: `width_vd = 0.78 · vd`).
pub const WIDTH_LEAD: f32 = 0.78;

/// Where a node is in its life.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Entering,
    Present,
    /// Removed by the app; still drawn until its exit settles. `generation` guards against stale exits.
    Exiting { generation: u32 },
}

/// Whether an insert is part of the first build (no animation, Kit rule 6) or a later change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mount {
    Initial,
    Animated,
}

/// The coordinate space layout motion is tracked in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Travel {
    /// Edges animate in parent space; an unchanged child rides its parent.
    #[default]
    Parent,
    /// The node travels one straight screen-space path from where it was seen to where it lands,
    /// whatever its ancestors do (Kit rule 12). Interpolates start and end root-space rects with
    /// one progress per axis.
    Screen,
}

/// How a frame change animates: per-axis curves, directional edge lead, and travel space.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LayoutAnim {
    pub x: Anim,
    pub y: Anim,
    pub lead: Option<(Anim, Anim)>,
    pub travel: Travel,
}

impl LayoutAnim {
    pub fn new(anim: impl Into<Anim>) -> LayoutAnim {
        let a = anim.into();
        LayoutAnim { x: a, y: a, lead: None, travel: Travel::Parent }
    }
    pub fn axes(x: impl Into<Anim>, y: impl Into<Anim>) -> LayoutAnim {
        LayoutAnim { x: x.into(), y: y.into(), lead: None, travel: Travel::Parent }
    }
    /// The X axis springs faster (duration × 0.78), so a widening surface fits its content first
    /// (Kit rule 9: "the width should animate much faster").
    pub fn width_leads(mut self) -> LayoutAnim {
        if let Curve::Spring(s) = self.x.curve
            && s.duration.is_finite()
            && s.duration > 0.0
            && let Some(faster) =
                Spring::try_new((s.duration * WIDTH_LEAD).max(Spring::MIN_DURATION), s.bounce)
        {
            self.x.curve = Curve::Spring(faster);
        }
        self
    }
    /// When an axis travels, its leading edge in the direction of travel uses `lead` and its
    /// trailing edge uses `trail` (width leads along the travel direction).
    pub fn lead(mut self, lead: impl Into<Anim>, trail: impl Into<Anim>) -> LayoutAnim {
        self.lead = Some((lead.into(), trail.into()));
        self
    }
    pub fn screen(mut self) -> LayoutAnim {
        self.travel = Travel::Screen;
        self
    }
    pub const INSTANT: LayoutAnim =
        LayoutAnim { x: Anim::INSTANT, y: Anim::INSTANT, lead: None, travel: Travel::Parent };

    pub(crate) fn is_instant(&self) -> bool {
        self.x.is_instant()
            && self.y.is_instant()
            && self.lead.is_none_or(|(lead, trail)| lead.is_instant() && trail.is_instant())
    }
}

impl From<Spring> for LayoutAnim {
    fn from(s: Spring) -> Self {
        LayoutAnim::new(s)
    }
}
impl From<Anim> for LayoutAnim {
    fn from(a: Anim) -> Self {
        LayoutAnim::new(a)
    }
}
impl From<SpringPair> for LayoutAnim {
    fn from(p: SpringPair) -> Self {
        LayoutAnim::new(p.enter)
    }
}

/// What the app side sends when a keyed node appears.
#[derive(Clone, Copy, Debug)]
pub struct NodeSpec {
    pub parent: Option<NodeId>,
    /// Layout frame in parent space, at the target state.
    pub frame: Rect,
    pub opacity: f32,
    pub radius: Corners,
    pub fill: Color,
    pub transition: Transition,
}

impl NodeSpec {
    pub fn new(frame: Rect) -> NodeSpec {
        NodeSpec {
            parent: None,
            frame,
            opacity: 1.0,
            radius: Corners::ZERO,
            fill: Color::TRANSPARENT,
            transition: Transition::opacity(),
        }
    }
    pub fn parent(mut self, parent: NodeId) -> Self {
        self.parent = Some(parent);
        self
    }
    pub fn opacity(mut self, o: f32) -> Self {
        self.opacity = o;
        self
    }
    pub fn radius(mut self, r: impl Into<Corners>) -> Self {
        self.radius = r.into();
        self
    }
    pub fn fill(mut self, c: Color) -> Self {
        self.fill = c;
        self
    }
    pub fn transition(mut self, t: Transition) -> Self {
        self.transition = t;
        self
    }
}

impl From<f32> for Corners {
    fn from(r: f32) -> Corners {
        Corners::all(r)
    }
}

/// A soft clip in the node's own coordinates: how far each side is pulled in, and how wide the
/// gradient ramp on that side is. The renderer evaluates it as an SDF ramp (Kit rule 11).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Mask {
    pub inset: Sides,
    pub feather: Sides,
}

impl Mask {
    pub fn is_none(&self) -> bool {
        self.inset == Sides::ZERO && self.feather == Sides::ZERO
    }
}

/// Everything the renderer needs to draw one node this frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Presented {
    pub node: NodeId,
    pub parent: Option<NodeId>,
    /// Root-space rect including every ancestor's (and this node's) translation, both edges
    /// snapped to 1/64 device px. Shapes, borders and shadows are drawn at this size.
    pub rect: Rect,
    /// This node's own opacity (presence × property). Ancestors apply theirs as group opacity.
    pub opacity: f32,
    /// Scale and rotation about `anchor` (translation is already in `rect`). Ancestors' scale and
    /// rotation compose down the tree, like `CALayer`.
    pub transform: Transform,
    /// Root-space pivot for `transform`.
    pub anchor: Vec2,
    /// Own plus presence Gaussian blur sigma in points. Zero means "attach no filter".
    pub blur: f32,
    pub radius: Corners,
    pub fill: Color,
    pub mask: Mask,
    pub phase: Phase,
    /// False while exiting with `pop_layout`: the app's layout should no longer reserve space.
    pub in_flow: bool,
    /// motion-lint flags (animated, ancestorAnimated, clipped, filtered) and intent bits
    /// (own `<< 8`, ancestor `<< 16`).
    pub flags: u32,
    /// How much of this node's own shape is drawn, 0 to 1 ([`crate::Transition::draw`]).
    pub draw: f32,
}

impl Presented {
    /// The 2×3 affine for `transform` about `anchor`.
    pub fn affine(&self) -> [f32; 6] {
        self.transform.to_affine(self.anchor)
    }
}

/// One matched-geometry handover completed by [`Scene::match_geometry`] and its siblings:
/// `from` left the scene immediately and `to` took over from `start` toward `end`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Handover {
    pub from: NodeId,
    pub to: NodeId,
    pub start: Rect,
    pub end: Rect,
}

/// One frame's output.
pub struct FrameOutput<'a> {
    /// Nodes whose presented values changed, parents before children.
    pub changed: &'a [Presented],
    /// Nodes whose exit settled this frame: draw nothing for them from now on.
    pub exited: &'a [NodeId],
    pub events: &'a [MotionEvent],
    /// Anything still moving? If not, the display link can pause.
    pub animating: bool,
}

#[derive(Clone, Copy)]
struct Path {
    start: Rect,
    end_local: Rect,
    /// Its parent's root-space target origin as the last frame drew it.
    origin: Vec2,
    /// Matched source rotation (radians) blended along the shortest arc into the node's own
    /// `prop::ROTATION` as travel runs from 0 to 1. `None` for non-matched screen paths.
    start_rotation: Option<f32>,
}

#[derive(Clone)]
pub(super) struct Node {
    id: NodeId,
    parent: u32,
    first_child: u32,
    last_child: u32,
    next_sibling: u32,
    prev_sibling: u32,
    frame: Rect,
    opacity: f32,
    transition: TransitionId,
    visual: VisualId,
    presence: PresenceSlot,
    /// How many exits this node has been through, reported with an exiting phase.
    generation: u32,
    /// Index into `Scene::hot_tracks`, or `NONE` when no hot built-in track is cached.
    hot_slot: u32,
    /// Bitmask of built-in properties (`0..B`) currently cached on this node (hot slab or cold).
    track_mask: u16,
    /// Packed boolean and sparse-map presence flags (`FLAG_*` in `scene::sparse`).
    node_flags: u16,
    /// Root-space layout rect this frame (unsnapped) and the origin children ride (with offsets).
    world: Rect,
    origin: Vec2,
    last: LastPose,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(core::mem::size_of::<Node>() == 128);
const _: () = assert!(core::mem::size_of::<Node>() <= 128);

/// Where a node comes to rest (see [`Scene::rest`]), beside `Scene::nodes` so the nodes the
/// renderer reads every frame stay the same size.
#[derive(Clone, Copy)]
struct Rest {
    /// Unquantized root-space presented origin accumulated in `f64` across ancestor frames so
    /// counter-sliding offsets and deep/scrolled subtrees avoid `f32` binade rounding.
    origin_x: f64,
    origin_y: f64,
    /// Unquantized root-space resting origin matching the target rect, accumulated in `f64`.
    rest_x: f64,
    rest_y: f64,
    /// Root-space resting width and height (points) with every track at its target.
    w: f32,
    h: f32,
    /// Resting rect differs from where the node is this frame.
    moving: bool,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(core::mem::size_of::<Rest>() == 48);
const _: () = assert!(core::mem::size_of::<Rest>() <= 48);

impl Rest {
    #[inline]
    fn rect(self) -> Rect {
        Rect::new(self.rest_x as f32, self.rest_y as f32, self.w, self.h)
    }
}

const REST_ZERO: Rest = Rest {
    origin_x: 0.0,
    origin_y: 0.0,
    rest_x: 0.0,
    rest_y: 0.0,
    w: 0.0,
    h: 0.0,
    moving: false,
};

const EMPTY: u32 = NONE;
const MIN_DENSE_CAP: usize = 256;
const MAX_DENSE_CAP: usize = (isize::MAX as usize) / core::mem::size_of::<u32>();

/// Hybrid dense/sparse `NodeId(u64) -> raw slot handle (u32)` index for [`Scene`].
///
/// Sequential node IDs (`0..N`) resolve via a single slice load in `dense` (`EMPTY = u32::MAX`
/// sentinel), while high sparse IDs (`>= dense_cap`) spill into `sparse` so a single huge ID can
/// never blow up `dense`.
///
/// Disjoint partition invariant:
/// - Every key `k` with `usize::try_from(k) == Ok(idx)` and `idx < dense.len()` lives exclusively
///   in `dense[idx]` (never in `sparse`).
/// - Every key `k >= dense.len() as u64` lives exclusively in `sparse` (if present).
/// - `dense_live` equals the exact count of `dense` slots `!= EMPTY`.
/// - `sparse_min_key` is a lower bound on all keys currently in `sparse` (`u64::MAX` when empty).
pub(super) struct SceneIndex {
    dense: Vec<u32>,
    sparse: FxMap<u64, u32>,
    dense_live: usize,
    sparse_min_key: u64,
    #[cfg(test)]
    promote_scans: usize,
}

impl Default for SceneIndex {
    fn default() -> Self {
        Self::new()
    }
}

impl SceneIndex {
    pub(super) fn new() -> Self {
        Self {
            dense: Vec::new(),
            sparse: FxMap::default(),
            dense_live: 0,
            sparse_min_key: u64::MAX,
            #[cfg(test)]
            promote_scans: 0,
        }
    }

    pub(super) fn with_exact_parts(dense_len: usize, sparse_cap: usize) -> Self {
        let dense = if dense_len == 0 { Vec::new() } else { vec![EMPTY; dense_len] };
        let sparse = if sparse_cap == 0 {
            FxMap::default()
        } else {
            FxMap::with_capacity_and_hasher(sparse_cap, Default::default())
        };
        Self {
            dense,
            sparse,
            dense_live: 0,
            sparse_min_key: u64::MAX,
            #[cfg(test)]
            promote_scans: 0,
        }
    }

    #[inline]
    pub(super) fn dense_cap_for(live_or_cap: usize) -> usize {
        live_or_cap.saturating_mul(4).clamp(MIN_DENSE_CAP, MAX_DENSE_CAP)
    }

    #[inline]
    fn dense_cap(&self) -> usize {
        Self::dense_cap_for(self.len()).max(self.dense.capacity()).min(MAX_DENSE_CAP)
    }

    #[inline]
    pub(super) fn len(&self) -> usize {
        self.dense_live + self.sparse.len()
    }

    #[inline]
    pub(super) fn is_empty(&self) -> bool {
        self.dense_live == 0 && self.sparse.is_empty()
    }

    #[inline]
    pub(super) fn capacity(&self) -> usize {
        self.dense.capacity().saturating_add(self.sparse.capacity())
    }

    pub(super) fn reserve(&mut self, additional: usize) {
        let need = self.len().saturating_add(additional).min(MAX_DENSE_CAP);
        if self.dense.capacity() < need {
            let extra = need.saturating_sub(self.dense.len());
            resting::arena::reserve_quarter_octave(&mut self.dense, extra);
        }
    }

    #[inline]
    pub(super) fn get(&self, key: &u64) -> Option<&u32> {
        let k = *key;
        if let Ok(idx) = usize::try_from(k)
            && let Some(slot) = self.dense.get(idx)
        {
            return (*slot != EMPTY).then_some(slot);
        }
        if self.sparse.is_empty() {
            return None;
        }
        self.sparse.get(key)
    }

    #[inline]
    pub(super) fn contains_key(&self, key: &u64) -> bool {
        self.get(key).is_some()
    }

    #[inline]
    pub(super) fn insert(&mut self, key: u64, value: u32) -> Option<u32> {
        debug_assert_ne!(value, EMPTY, "SceneIndex cannot store EMPTY sentinel");
        if let Ok(idx) = usize::try_from(key) {
            let dense_len = self.dense.len();
            if idx < dense_len {
                let slot = &mut self.dense[idx];
                let prev = *slot;
                *slot = value;
                if prev == EMPTY {
                    self.dense_live += 1;
                    return None;
                }
                return Some(prev);
            }
            let dense_cap = self.dense_cap();
            if idx < dense_cap {
                if self.sparse.is_empty() || key < self.sparse_min_key {
                    if idx == dense_len {
                        resting::arena::reserve_quarter_octave(&mut self.dense, 1);
                        self.dense.push(value);
                    } else {
                        resting::arena::reserve_quarter_octave(&mut self.dense, (idx + 1) - dense_len);
                        self.dense.resize(idx + 1, EMPTY);
                        self.dense[idx] = value;
                    }
                    self.dense_live += 1;
                    return None;
                }
                if self.grow_dense_geometrically(idx + 1, dense_cap) {
                    let slot = &mut self.dense[idx];
                    let prev = *slot;
                    *slot = value;
                    if prev == EMPTY {
                        self.dense_live += 1;
                        return None;
                    }
                    return Some(prev);
                }
            }
        }
        let prev = self.sparse.insert(key, value);
        if prev.is_none() {
            self.sparse_min_key = self.sparse_min_key.min(key);
        }
        prev
    }

    #[inline]
    pub(super) fn remove(&mut self, key: &u64) -> Option<u32> {
        let k = *key;
        if let Ok(idx) = usize::try_from(k)
            && let Some(slot) = self.dense.get_mut(idx)
        {
            let prev = *slot;
            if prev == EMPTY {
                return None;
            }
            *slot = EMPTY;
            self.dense_live -= 1;
            return Some(prev);
        }
        if self.sparse.is_empty() {
            return None;
        }
        let prev = self.sparse.remove(key);
        if self.sparse.is_empty() {
            self.sparse_min_key = u64::MAX;
        }
        prev
    }

    #[allow(dead_code)]
    pub(super) fn clear(&mut self) {
        self.dense.clear();
        self.sparse.clear();
        self.dense_live = 0;
        self.sparse_min_key = u64::MAX;
    }

    pub(super) fn shrink_to_live(&mut self) {
        let total_live = self.len();
        if total_live == 0 {
            if self.dense.capacity() > 0 {
                self.dense = Vec::new();
            } else {
                self.dense.clear();
            }
            if self.sparse.capacity() > 0 {
                self.sparse = FxMap::default();
            } else {
                self.sparse.clear();
            }
            self.dense_live = 0;
            self.sparse_min_key = u64::MAX;
            return;
        }
        let dense_cap = Self::dense_cap_for(total_live);
        // Demote any surviving dense keys at or above `dense_cap` into `sparse` so a single
        // surviving high ID can never pin a large `dense: Vec<u32>` at rest.
        if self.dense.len() > dense_cap {
            for (idx, &slot) in self.dense.iter().enumerate().skip(dense_cap) {
                if slot != EMPTY {
                    let k = idx as u64;
                    self.sparse.insert(k, slot);
                    self.sparse_min_key = self.sparse_min_key.min(k);
                    self.dense_live -= 1;
                }
            }
            self.dense.truncate(dense_cap);
        }
        let new_len = self.dense.iter().rposition(|&slot| slot != EMPTY).map_or(0, |last| last + 1);
        self.dense.truncate(new_len);
        if self.dense.is_empty() {
            if self.dense.capacity() > 0 {
                self.dense = Vec::new();
            }
        } else if self.dense.capacity() > new_len {
            self.dense.shrink_to_fit();
        }
        if self.sparse.is_empty() {
            if self.sparse.capacity() > 0 {
                self.sparse = FxMap::default();
            }
            self.sparse_min_key = u64::MAX;
        } else {
            let target = self.sparse.len().saturating_mul(2).max(16);
            if self.sparse.capacity() > target.saturating_mul(2) {
                self.sparse.shrink_to(target);
            }
        }
    }

    #[inline]
    pub(super) fn estimated_bytes(&self) -> usize {
        self.dense
            .capacity()
            .saturating_mul(core::mem::size_of::<u32>())
            .saturating_add(self.sparse.capacity().saturating_mul(core::mem::size_of::<(u64, u32)>() + 1))
    }

    /// Grows `dense` geometrically to cover at least `min_len` (within `dense_cap`) and promotes
    /// all covered `sparse` keys in one pass. Returns `false` (leaving the key in `sparse`) if
    /// `dense_cap` cannot accommodate a geometric doubling step, keeping sparse-to-dense promotion
    /// strictly amortized O(1) even under adversarial interleaved sparse/dense insertions.
    #[inline(never)]
    fn grow_dense_geometrically(&mut self, min_len: usize, dense_cap: usize) -> bool {
        let doubled = self.dense.len().saturating_mul(2).max(MIN_DENSE_CAP);
        let target_len = min_len
            .max(doubled)
            .checked_next_power_of_two()
            .unwrap_or(dense_cap)
            .min(dense_cap);
        if target_len < doubled {
            return false;
        }
        let extra = target_len.saturating_sub(self.dense.len());
        resting::arena::reserve_quarter_octave(&mut self.dense, extra);
        self.dense.resize(target_len, EMPTY);
        if !self.sparse.is_empty() && (target_len as u64) > self.sparse_min_key {
            self.promote_sparse_below(target_len);
        }
        true
    }

    #[cold]
    #[inline(never)]
    fn promote_sparse_below(&mut self, limit: usize) {
        #[cfg(test)]
        {
            self.promote_scans += 1;
        }
        let mut next_min = u64::MAX;
        let dense = &mut self.dense;
        let dense_live = &mut self.dense_live;
        self.sparse.retain(|&sk, &mut sv| {
            if let Ok(si) = usize::try_from(sk)
                && si < limit
            {
                debug_assert_eq!(dense[si], EMPTY);
                dense[si] = sv;
                *dense_live += 1;
                false
            } else {
                next_min = next_min.min(sk);
                true
            }
        });
        self.sparse_min_key = next_min;
    }
}

/// The render thread's animated tree.
pub struct Scene {
    store: AnimationStore,
    nodes: Vec<Node>,
    rests: Vec<Rest>,
    node_births: Vec<u64>,
    free: Vec<u32>,
    index: SceneIndex,
    root_head: u32,
    root_tail: u32,
    order: Vec<u32>,
    order_pos: Vec<u32>,
    order_dirty: bool,
    active_order_unsorted: bool,
    next_birth: u64,
    dirty_slots: Vec<u32>,
    dirty_all: bool,
    #[cfg(test)]
    pub(super) force_full_present: bool,
    out: Vec<Presented>,
    /// Complete emitted [`NodeId`] list mirroring `out` when `changed_snapshot_limit.is_some()`.
    changed_ids: Vec<NodeId>,
    /// Optional cap on [`Presented`] snapshots retained in `out` when no trace is attached.
    changed_snapshot_limit: Option<usize>,
    /// True when the current frame/present exceeded `changed_snapshot_limit` and omitted snapshots.
    changed_snapshots_truncated: bool,
    /// Subset of `out` node ids whose paint-visible pose changed (or whose own tracks/props were
    /// marked dirty), skipping descendants cascaded from an ancestor whose origin stayed still.
    paint_changed: Vec<NodeId>,
    /// Subset of `paint_changed` whose root-space `(origin_x, origin_y)` or `moving` state
    /// changed since its previous presentation (only populated when `slot_to_scene` is in use).
    origin_moved: Vec<NodeId>,
    /// What [`Scene::present`] presented after the motion trace wrote its frame, for the next.
    late: Vec<Presented>,
    /// Nodes currently in [`Phase::Exiting`], in no fixed order.
    exiting: Vec<NodeId>,
    exited: Carry<NodeId>,
    to_remove: Vec<u32>,
    /// Who is on a screen path, in the order the paths started. It only says who travels and in
    /// what order; the path itself lives in `paths`.
    travelling: Vec<u32>,
    /// Sparse active screen-space travel paths keyed by scene node slot index.
    paths: FxMap<u32, Path>,
    /// Sparse soft-clip reveal descriptors keyed by scene node slot index (`FLAG_HAS_REVEAL`).
    reveals: FxMap<u32, Reveal>,
    /// Sparse non-default transform anchors (`!= (0.5, 0.5)`) keyed by slot (`FLAG_HAS_ANCHOR`).
    anchors: FxMap<u32, Vec2>,
    /// Sparse non-zero vertical edge ride factors keyed by slot (`FLAG_HAS_RIDE_VERTICAL`).
    ride_verticals: FxMap<u32, f32>,
    /// Interned transition definitions indexed by `Node::transition`.
    transitions: TransitionTable,
    /// Interned base `(Corners, Color)` pairs indexed by `Node::visual`.
    visuals: VisualTable,
    /// Dense side slab holding active `Entering`/`Exiting` and custom `Presence` pairs.
    presences: PresenceSlab,
    /// Dense recycled slab holding hot built-in track caches indexed by `Node::hot_slot`.
    hot_tracks: HotTrackSlab,
    /// Sparse side table for the 8 cold built-in tracks, keyed by `(slot << 4) | prop_id`.
    cold_tracks: FxMap<u64, TrackId>,
    /// Sparse side table holding non-derived `Presented` fields (radius/fill/mask/anchor/exiting_gen).
    presented_extras: FxMap<u32, PresentedExtra>,
    /// Pixel scale used when the live nodes' `LastPose` values were last presented.
    presented_scale: f32,
    /// Cached [`SnapScale`] kept in lockstep with `presented_scale` via `set_presented_scale`.
    presented_snap: SnapScale,
    trace: Option<MotionTrace>,
    intents: Vec<(NodeId, u32, f32)>,
    /// Matched-geometry handovers completed since the last [`Scene::take_handovers`].
    handovers: Vec<Handover>,
    /// Per-node enter/exit curves overriding `Transition::springs` (`set_transition_motion`).
    transition_motion: FxMap<u64, (Anim, Anim)>,
    /// Per-node enter/exit curves for non-spatial transition effects (`opacity` and `blur`),
    /// overriding `Transition::springs` / `transition_motion` (`set_transition_opacity_motion`).
    transition_opacity_motion: FxMap<u64, (Anim, Anim)>,
    /// Sparse track cache for `prop::PRESENCE_OPACITY`.
    presence_opacity_tracks: FxMap<u64, TrackId>,
    /// `keep_flights`: landings leave motion already on its way to the same value.
    keep: bool,
    /// Compact lazy resting-node tier for plain static `Mount::Initial` nodes.
    resting: RestingStore,
    /// Lazy `ExternalSlot -> raw tagged slot handle` table (`0 B` heap when unused).
    slot_to_scene: Vec<u32>,
    /// Lazy reverse map `active slot -> ExternalSlot` (or `SCENE_NONE`, `0 B` heap when unused).
    active_ext: Vec<u32>,
    /// Lazy reverse map `resting slot -> ExternalSlot` (or `SCENE_NONE`, `0 B` heap when unused).
    resting_ext: Vec<u32>,
    /// Exiting node IDs temporarily hidden from `exiting` while inside a parked active subtree.
    parked_exiting: Vec<NodeId>,
    /// Saved pre-park `AnimationStore` time scales for parked active nodes with live tracks.
    parked_clocks: FxMap<u64, f32>,
    /// Count of live active subtree roots carrying `FLAG_PARKED`.
    parked_active_count: u32,
    /// Count of live resting subtree roots carrying `REST_PARKED`.
    parked_resting_count: u32,
    /// Monotonic counter bumped on presence-mutating operations (`insert`, `remove`, `unmount`,
    /// `reenter`, finished exit removal) so callers can detect external mutations.
    mutation_gen: u64,
    /// Monotonic counter bumped whenever a node is inserted, unmounted/removed, or changes
    /// presence phase (`Present` / `Entering` / `Exiting`), staying constant across steady-state
    /// track ticks and in-place re-inserts that leave phase unchanged.
    presence_gen: u64,
    /// Monotonic counter bumped on every [`Scene::present`] / [`Scene::frame`] pass (never `u64::MAX`),
    /// allowing external implicit-static tiers to clear pre-present flags in `O(1)` even when
    /// `Scene::present` or `Scene::frame` is invoked directly.
    present_gen: u64,
    /// Monotonic counter bumped on every [`Scene::store_mut`] call, catching direct store
    /// replacement or `AnimationStore::tick` calls that bypass [`Scene::frame`].
    store_mut_gen: u64,
    /// Monotonic counter bumped on direct frame writes (`land_frame`, `set_frame`, `translate_root_y`).
    frame_land_gen: u64,
}

impl Default for Scene {
    fn default() -> Self {
        Self::new()
    }
}

impl Scene {
    pub fn new() -> Scene {
        Scene {
            store: AnimationStore::new(),
            nodes: Vec::new(),
            rests: Vec::new(),
            node_births: Vec::new(),
            free: Vec::new(),
            index: SceneIndex::new(),
            root_head: NONE,
            root_tail: NONE,
            order: Vec::new(),
            order_pos: Vec::new(),
            order_dirty: false,
            active_order_unsorted: false,
            next_birth: 1,
            dirty_slots: Vec::new(),
            dirty_all: false,
            #[cfg(test)]
            force_full_present: false,
            out: Vec::new(),
            changed_ids: Vec::new(),
            changed_snapshot_limit: None,
            changed_snapshots_truncated: false,
            paint_changed: Vec::new(),
            origin_moved: Vec::new(),
            late: Vec::new(),
            exiting: Vec::new(),
            exited: Carry::new(),
            to_remove: Vec::new(),
            travelling: Vec::new(),
            paths: FxMap::default(),
            reveals: FxMap::default(),
            anchors: FxMap::default(),
            ride_verticals: FxMap::default(),
            transitions: TransitionTable::new(),
            visuals: VisualTable::new(),
            presences: PresenceSlab::new(),
            hot_tracks: HotTrackSlab::new(),
            cold_tracks: FxMap::default(),
            presented_extras: FxMap::default(),
            presented_scale: 2.0,
            presented_snap: SnapScale::new(2.0),
            trace: None,
            intents: Vec::new(),
            handovers: Vec::new(),
            transition_motion: FxMap::default(),
            transition_opacity_motion: FxMap::default(),
            presence_opacity_tracks: FxMap::default(),
            keep: false,
            resting: RestingStore::new(),
            slot_to_scene: Vec::new(),
            active_ext: Vec::new(),
            resting_ext: Vec::new(),
            parked_exiting: Vec::new(),
            parked_clocks: FxMap::default(),
            parked_active_count: 0,
            parked_resting_count: 0,
            mutation_gen: 0,
            presence_gen: 0,
            present_gen: 0,
            store_mut_gen: 0,
            frame_land_gen: 0,
        }
    }
}

#[cfg(test)]
#[path = "scene/index_tests.rs"]
mod index_tests;

#[cfg(test)]
#[path = "scene/external_tests.rs"]
mod external_tests;
