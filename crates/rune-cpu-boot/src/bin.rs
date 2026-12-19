//! Binning: which instances touch which tile, in painter order, from the quad the vertex shader
//! would rasterise for each, cut to its clip's reach. An opaque box that covers a whole tile
//! starts that tile over: nothing before it there can show.

#[cfg(any(test, feature = "test-hooks"))]
use rune_core::fx::FxHashMap;

use super::Scene;
use super::cache::{CacheKey, CacheRef, LayerCache, MAX_LAYER_COORD};
use super::shade::{Clip, has_sides, is_slanted, sides_inner};
use rune_paint::{
    Instance, Kind, NO_CLIP, SpatialNode, corner_extent, is_scissor_clip, shader_consts,
    unpack_u64_f32,
};

mod bounds;
mod cutout;
mod patch;
#[cfg(test)]
#[path = "bin_tests.rs"]
mod tests;

use bounds::BarrierScratch;
pub(super) use bounds::{Barrier, ScopeMarks};
use cutout::detect_inline_cutouts;
pub(super) use cutout::{InlineCutoutSpec, layer_counts};
pub(super) use patch::{MAX_PATCH_TILES, may_occlude_full_tile, pack_edit};

pub(super) const TILE_W: u32 = 64;
/// `Bins::within` for an instance that draws straight into the window.
pub(super) const TOP: u32 = u32::MAX;
pub(super) const TILE_H: u32 = 32;

/// Instances by tile: tile `t`'s are `index[start[t]..start[t + 1]]`.
#[derive(Default)]
#[doc(hidden)]
pub struct Bins {
    pub cols: u32,
    pub rows: u32,
    start: Vec<u32>,
    index: Vec<u32>,
    /// Each instance's pixel bounds `[x0, y0, x1, y1)`.
    pub bounds: Vec<[i32; 4]>,
    /// Per tile, whether it begins under an opaque instance (no clear needed).
    pub covered: Vec<bool>,
    /// The layer each instance draws into: the plan of the innermost layer with a target of its
    /// own around it, or `TOP` for the window's pixels.
    pub within: Vec<u32>,
    /// The frame's backdrop blurs (all outside layers, `Scene::needs_gpu`), in painter order:
    /// each must see everything before it painted in its region first.
    pub blurs: Vec<(u32, super::backdrop::Record)>,
    /// Sorted merge of top-level `BackdropBlur` and `Kind::Effect` phase barriers.
    pub barriers: Vec<Barrier>,
    /// Flat member storage indexed by `Barrier::Effect::members`.
    pub(crate) effect_members: Vec<super::effect::EffectMember>,
    /// Whether this frame contains any active CPU effect slot (top-level or isolated layer).
    pub has_effects: bool,
    /// Tiles a blur or CPU effect reads/writes: no later box stands in for what's under it there.
    pub quiet: Vec<bool>,
    pub culled: usize,
    /// Each layer scope as the renderer plans it (`layers.rs`), and which plan each scope's
    /// `KIND_LAYER` and `KIND_LAYER_END` belong to.
    pub layers: Vec<Layer>,
    /// Strictly ascending `(instance_index, plan_index)` markers queried via binary search.
    pub(crate) scope: ScopeMarks,
    pub(crate) inline_cutouts: Vec<InlineCutoutSpec>,
}

/// Reusable temporary buffers for [`Bins::refill`].
#[derive(Default)]
pub(super) struct BinsScratch {
    first: Vec<u32>,
    at: Vec<u32>,
    stack: Vec<([i32; 4], u32)>,
    open: Vec<OpenLayer>,
    barriers: BarrierScratch,
    /// Ascending visible non-scope instance runs between scope markers.
    runs: Vec<bounds::BoundsRun>,
    /// Ascending indices of `TOP` `Rect`/`Effect` instances whose bounds cover at least one full tile.
    full_tile: Vec<u32>,
}

impl BinsScratch {
    pub(super) fn clear(&mut self) {
        self.first.clear();
        self.at.clear();
        self.stack.clear();
        self.open.clear();
        self.barriers.clear();
        self.runs.clear();
        self.full_tile.clear();
    }
}

struct OpenLayer {
    at: usize,
    edges: [f32; 4],
    clip: [f32; 4],
    limit: [f32; 4],
    cache: bool,
    turn: Option<([f32; 2], [f32; 2])>,
    free: bool,
    frame: [f32; 4],
    sp_off: [f32; 2],
    sp_unrotated: bool,
}

/// How a layer scope draws, as `Renderer::prepare_layers` decides.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[doc(hidden)]
pub enum Show {
    /// Fully transparent, empty, or inside one that is: none of it draws.
    Hidden,
    /// Opaque and unclipped: its contents draw straight into the parent.
    Flat,
    /// Single-leaf circular cutout drawn inline without a scratch tile.
    InlineCutout(u32),
    /// Into its own `Rgba16Float` target, composited at its end.
    Render,
}

#[derive(Clone, Copy, Debug)]
#[doc(hidden)]
pub struct Layer {
    pub begin: u32,
    pub end: u32,
    pub show: Show,
    /// The target's pixels, `[x0, y0, x1, y1)`: the composite draws nothing outside them.
    pub bounds: [i32; 4],
    /// Visible clipped pixel bounds `[x0, y0, x1, y1)` in the viewport (tighter than `bounds`
    /// for clipped `El::cache()` layers).
    pub vis: [i32; 4],
    /// Full unclipped target edges `[x0, y0, x1, y1)` for `El::cache()` offscreen rasterization
    /// (may extend outside the window so panning reveals already-rasterized pixels).
    pub edges: [i32; 4],
    pub additive: bool,
    pub blend_mode: rune_core::BlendMode,
    /// The round hole its composite cuts (`El::cutout_circle`).
    pub hole: [f32; 4],
    /// A quarter turn (`quarter`): its contents paint upright into a target of their own, and
    /// its end composites that turned over `bounds`.
    pub turn: Option<Turn>,
    /// `El::cache()` identity `(node_id, signature)` when `params[3] == 1.0`.
    pub cache: Option<CacheKey>,
    /// Resident CPU layer-cache entry assigned by `LayerCache::plan_and_rasterize` for this frame.
    pub cache_ref: Option<CacheRef>,
    /// Whether this isolated `Show::Render` layer contains a `Kind::Effect` when `scene.cpu_effects`.
    pub cpu_effect: bool,
}

/// A layer turned a multiple of 90° (`Instance::turned`).
#[derive(Clone, Copy, PartialEq, Debug)]
#[doc(hidden)]
pub struct Turn {
    /// The turn's cosine and sine, exactly 0 or ±1.
    pub cs: [f32; 2],
    pub pivot: [f32; 2],
    /// The upright contents' pixels `[x0, y0, x1, y1)`, which may reach outside the window.
    pub target: [i32; 4],
    /// Window-space `SpatialNode::offset` applied when compositing this offscreen layer.
    pub(crate) offset: [f32; 2],
    /// `true` when prerendered solely for a non-zero spatial offset (`border[1] == 0.0`).
    pub(crate) unrotated: bool,
}

/// How far from a multiple of 90° a turn may be and still count as one.
const QUARTER_EPS: f32 = 1e-4;
const RAD_EPS: f64 = QUARTER_EPS as f64 * std::f64::consts::FRAC_PI_2;

/// The cosine, sine and pivot of layer record `i`'s turn, when this painter draws it: a multiple
/// of 90° of a scope that is neither cached nor plus-lighter. Any other turn needs the GPU.
pub(crate) fn quarter(i: &Instance) -> Option<([f32; 2], [f32; 2])> {
    if i.is_affine_layer() || i.is_perspective_layer() { return None; }
    let (angle, pivot) = (i.border[1], [i.border[2], i.border[3]]);
    if angle == 0.0 || !angle.is_finite() || !pivot[0].is_finite() || !pivot[1].is_finite()
        || i.params[3] == 1.0 || i.layer_blend() == rune_core::Blend::PlusLighter
    {
        return None;
    }
    let (s, c) = f64::from(angle).sin_cos();
    let cs = if s.abs() <= RAD_EPS { [if c >= 0.0 { 1.0 } else { -1.0 }, 0.0] }
        else if c.abs() <= RAD_EPS { [0.0, if s >= 0.0 { 1.0 } else { -1.0 }] }
        else { return None };
    Some((cs, pivot))
}

/// The upright bounds of `r` (`[x0, y0, x1, y1]`) turned by `cs` about `p`, clockwise as
/// `base_vs` turns a layer's quad (`[c, -s]` turns it back).
pub(crate) fn turn_rect(r: [f32; 4], cs: [f32; 2], p: [f32; 2]) -> [f32; 4] {
    let [c, s] = cs;
    let mut out = [f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY];
    for (x, y) in [(r[0], r[1]), (r[2], r[1]), (r[0], r[3]), (r[2], r[3])] {
        let (dx, dy) = (x - p[0], y - p[1]);
        let (qx, qy) = (p[0] + c * dx - s * dy, p[1] + s * dx + c * dy);
        out = [out[0].min(qx), out[1].min(qy), out[2].max(qx), out[3].max(qy)];
    }
    out
}

/// `Renderer::prepare_layers`' planning walk, for the layers this painter draws (no blur, turns
/// by multiples of 90° only): each scope's bounds from what it holds, cut to its clip and its
/// ancestors', and whether it draws at all, straight into its parent or into a target of its
/// own. A turned scope's contents are cut to the window and its clip turned back (the GPU's
/// `frame`), and what it adds to its parent is its target turned.
#[cfg(any(test, feature = "test-hooks"))]
#[inline(never)]
#[doc(hidden)]
pub fn plan_layers(instances: &[Instance], viewport: (u32, u32)) -> (Vec<Layer>, FxHashMap<u32, u32>) {
    let (mut plans, mut scope, mut open) = (Vec::new(), FxHashMap::default(), Vec::new());
    plan_layers_into(instances, viewport, &mut plans, &mut scope, &mut open);
    (plans, scope)
}

#[cfg(any(test, feature = "test-hooks"))]
#[inline(never)]
fn plan_layers_into(
    instances: &[Instance], viewport: (u32, u32),
    plans: &mut Vec<Layer>, scope: &mut FxHashMap<u32, u32>, open: &mut Vec<OpenLayer>,
) {
    let mut marks = Vec::new();
    plan_layers_inner(instances, &[SpatialNode::IDENTITY], viewport, plans, open, &mut marks);
    scope.clear();
    scope.extend(marks);
}

#[inline(never)]
fn plan_layers_inner(
    instances: &[Instance], spatial_nodes: &[SpatialNode], viewport: (u32, u32),
    plans: &mut Vec<Layer>, open: &mut Vec<OpenLayer>, marks: &mut Vec<(u32, u32)>,
) {
    // `free`: the scope is turned or inside one that is, so the window doesn't bound its
    // contents (the turn may bring any of them into it); `frame` does: the window and the clips
    // of it and its turned ancestors, turned back into its coordinates (the GPU's `frame`).
    plans.clear();
    open.clear();
    marks.clear();
    let union = |e: &mut [f32; 4], x0: f32, y0: f32, x1: f32, y1: f32| {
        if x1 <= x0 || y1 <= y0 { return; }
        e[0] = e[0].min(x0);
        e[1] = e[1].min(y0);
        e[2] = e[2].max(x1);
        e[3] = e[3].max(y1);
    };
    for (index, i) in instances.iter().enumerate() {
        match i.kind() {
        Some(Kind::Layer) => {
            let parent = open.last().map(|o| o.at);
            // Inside a turned scope, its frame bounds what a layer holds, not its ancestors' clips.
            let parent_free = open.last().is_some_and(|p| p.free);
            let limit = match open.last() {
                Some(p) if !p.free => [p.clip[0].max(p.limit[0]), p.clip[1].max(p.limit[1]), p.clip[2].min(p.limit[2]), p.clip[3].min(p.limit[3])],
                _ => NO_CLIP,
            };
            let sid = i.spatial_id();
            let is_cache_marker = i.params[3] == 1.0;
            let sp = bounds::resolve_layer_spatial(spatial_nodes, i, is_cache_marker);
            let opacity = if i.fill[3].is_nan() { 0.0 } else { i.fill[3].clamp(0.0, 1.0) };
            let hidden = sp.hidden
                || opacity == 0.0
                || !(sp.eff_clip[2] > sp.eff_clip[0] && sp.eff_clip[3] > sp.eff_clip[1])
                || !(i.clip[2] > i.clip[0] && i.clip[3] > i.clip[1])
                || i.layer_transform().is_some_and(rune_paint::LayerTransform::is_singular)
                || parent.is_some_and(|p| plans[p].show == Show::Hidden);
            let cache = is_cache_marker && sid == 0;
            let additive = i.layer_blend() == rune_core::Blend::PlusLighter;
            let blend_mode = i.layer_blend_mode();
            let isolated = i.layer_isolated();
            let additive_parent = parent.is_some_and(|p| plans[p].additive);
            let hole = sp.hole;
            let flat = sid == 0 && !cache && i.layer_fade_stops().is_none() && opacity == 1.0 && !additive && !additive_parent && blend_mode.is_normal() && !isolated && i.fade[3] == 0
                && is_scissor_clip(i.clip, i.fade) && hole[3] == 0.0;
            let raw_turn = if hidden { None } else { quarter(i) };
            let sp_moved = sp.sp_off[0] != 0.0 || sp.sp_off[1] != 0.0;
            let sp_unrotated = !hidden && !cache && sp_moved && raw_turn.is_none() && !additive;
            let turn = if sp_unrotated { Some(([1.0, 0.0], [0.0, 0.0])) } else { raw_turn };
            let free = turn.is_some() || parent_free;
            let frame = if free {
                let outer = match open.last() {
                    Some(p) if parent_free => p.frame,
                    _ => [0.0, 0.0, viewport.0 as f32, viewport.1 as f32],
                };
                let shown = [outer[0].max(sp.eff_clip[0]), outer[1].max(sp.eff_clip[1]), outer[2].min(sp.eff_clip[2]), outer[3].min(sp.eff_clip[3])];
                let local_shown = [shown[0] - sp.sp_off[0], shown[1] - sp.sp_off[1], shown[2] - sp.sp_off[0], shown[3] - sp.sp_off[1]];
                match turn {
                    _ if !(local_shown[2] > local_shown[0] && local_shown[3] > local_shown[1]) => [0.0; 4],
                    Some((cs, pivot)) => turn_rect(local_shown, [cs[0], -cs[1]], pivot),
                    None => local_shown,
                }
            } else { NO_CLIP };
            let hidden = hidden || (free && !(frame[2] > frame[0] && frame[3] > frame[1]));
            let show = if hidden { Show::Hidden } else if flat && turn.is_none() { Show::Flat } else { Show::Render };
            let cache_key = cache.then(|| (unpack_u64_f32(i.radii), unpack_u64_f32(i.uv)));
            let plan_id = plans.len() as u32;
            marks.push((index as u32, plan_id));
            open.push(OpenLayer { at: plans.len(), edges: [i.rect[0], i.rect[1], i.rect[0] + i.rect[2], i.rect[1] + i.rect[3]], clip: sp.eff_clip, limit, cache, turn, free, frame, sp_off: sp.sp_off, sp_unrotated });
            plans.push(Layer { begin: index as u32, end: 0, show, bounds: [0; 4], vis: [0; 4], edges: [0; 4], additive, blend_mode, hole, turn: None, cache: cache_key, cache_ref: None, cpu_effect: false });
        }
        Some(Kind::LayerEnd) => {
            let Some(o) = open.pop() else { continue };
            marks.push((index as u32, o.at as u32));
            let e = o.edges;
            if let Some((cs, pivot)) = o.turn {
                let f = o.frame;
                let raw_t = [e[0].max(f[0]), e[1].max(f[1]), e[2].min(f[2]), e[3].min(f[3])];
                let l = &mut plans[o.at];
                l.end = index as u32;
                if !(raw_t[2] > raw_t[0] && raw_t[3] > raw_t[1]) { l.show = Show::Hidden; continue; }
                let t = [raw_t[0].floor(), raw_t[1].floor(), raw_t[2].ceil(), raw_t[3].ceil()];
                if !t.iter().all(|v| v.is_finite() && v.abs() <= MAX_LAYER_COORD) { l.show = Show::Hidden; continue; }
                let turned_local = turn_rect(t, cs, pivot);
                let turned = [turned_local[0] + o.sp_off[0], turned_local[1] + o.sp_off[1], turned_local[2] + o.sp_off[0], turned_local[3] + o.sp_off[1]];
                let (c, raw_s) = if let Some(p) = open.last().filter(|p| p.free) {
                    let c = [o.clip[0].max(p.frame[0]), o.clip[1].max(p.frame[1]), o.clip[2].min(p.frame[2]), o.clip[3].min(p.frame[3])];
                    (c, [turned[0].max(c[0]), turned[1].max(c[1]), turned[2].min(c[2]), turned[3].min(c[3])])
                } else {
                    let c = [o.clip[0].max(o.limit[0]), o.clip[1].max(o.limit[1]), o.clip[2].min(o.limit[2]), o.clip[3].min(o.limit[3])];
                    (c, [turned[0].max(c[0]).max(0.0), turned[1].max(c[1]).max(0.0), turned[2].min(c[2]).min(viewport.0 as f32), turned[3].min(c[3]).min(viewport.1 as f32)])
                };
                if !(c[2] > c[0] && c[3] > c[1] && raw_s[2] > raw_s[0] && raw_s[3] > raw_s[1]) {
                    l.show = Show::Hidden; continue;
                }
                let shown = [raw_s[0].floor(), raw_s[1].floor(), raw_s[2].ceil(), raw_s[3].ceil()];
                if !shown.iter().all(|v| v.is_finite() && v.abs() <= MAX_LAYER_COORD) { l.show = Show::Hidden; continue; }
                l.bounds = [shown[0] as i32, shown[1] as i32, shown[2] as i32, shown[3] as i32];
                l.turn = Some(Turn { cs, pivot, target: [t[0] as i32, t[1] as i32, t[2] as i32, t[3] as i32], offset: o.sp_off, unrotated: o.sp_unrotated });
                let child_blends = !l.blend_mode.is_normal();
                if let Some(p) = open.last_mut() {
                    if !p.cache { union(&mut p.edges, turned[0], turned[1], turned[2], turned[3]); }
                    if child_blends && plans[p.at].show == Show::Flat { plans[p.at].show = Show::Render; }
                }
                continue;
            }
            let raw_vis = if plans[o.at].show == Show::Hidden {
                [0.0; 4]
            } else if o.free {
                let f = o.frame;
                if f[2] > f[0] && f[3] > f[1] { [e[0].max(f[0]), e[1].max(f[1]), e[2].min(f[2]), e[3].min(f[3])] } else { [0.0; 4] }
            } else {
                let c = [o.clip[0].max(o.limit[0]), o.clip[1].max(o.limit[1]), o.clip[2].min(o.limit[2]), o.clip[3].min(o.limit[3])];
                if c[2] > c[0] && c[3] > c[1] {
                    [e[0].max(c[0]).max(0.0), e[1].max(c[1]).max(0.0), e[2].min(c[2]).min(viewport.0 as f32), e[3].min(c[3]).min(viewport.1 as f32)]
                } else { [0.0; 4] }
            };
            let vis = if raw_vis[2] > raw_vis[0] && raw_vis[3] > raw_vis[1] {
                [raw_vis[0].floor(), raw_vis[1].floor(), raw_vis[2].ceil(), raw_vis[3].ceil()]
            } else { [0.0; 4] };
            let edges = if o.cache {
                if e[2] > e[0] && e[3] > e[1] { [e[0].floor(), e[1].floor(), e[2].ceil(), e[3].ceil()] } else { [0.0; 4] }
            } else { vis };
            let l = &mut plans[o.at];
            l.end = index as u32;
            // A cached scope's target holds all of it; the window shows the part inside it.
            let shown = [edges[0].max(0.0), edges[1].max(0.0), edges[2].min(viewport.0 as f32), edges[3].min(viewport.1 as f32)];
            l.bounds = [shown[0] as i32, shown[1] as i32, shown[2] as i32, shown[3] as i32];
            let vis_shown = [vis[0].max(0.0), vis[1].max(0.0), vis[2].min(viewport.0 as f32), vis[3].min(viewport.1 as f32)];
            l.vis = [vis_shown[0] as i32, vis_shown[1] as i32, vis_shown[2] as i32, vis_shown[3] as i32];
            if o.cache {
                if edges.iter().all(|v| v.is_finite() && v.abs() <= MAX_LAYER_COORD) {
                    l.edges = [edges[0] as i32, edges[1] as i32, edges[2] as i32, edges[3] as i32];
                } else {
                    l.cache = None;
                }
            } else {
                l.edges = l.bounds;
            }
            if edges[2] <= edges[0] || edges[3] <= edges[1] || (o.cache && (vis[2] <= vis[0] || vis[3] <= vis[1])) { l.show = Show::Hidden; }
            if l.show == Show::Hidden { l.bounds = [0; 4]; l.vis = [0; 4]; }
            let child_visible = l.show != Show::Hidden;
            let child_blends = child_visible && !l.blend_mode.is_normal();
            if child_visible && let Some(p) = open.last_mut() {
                if !p.cache { union(&mut p.edges, edges[0], edges[1], edges[2], edges[3]); }
                if child_blends && plans[p.at].show == Show::Flat { plans[p.at].show = Show::Render; }
            }
        }
        _ => if let Some(o) = open.last_mut() {
            if o.cache { continue; }
            let (x0, y0, x1, y1) = if i.spatial_id() != 0 { bounds::spatial_layer_bounds(spatial_nodes, i) } else { i.layer_bounds_non_scope() };
            union(&mut o.edges, x0, y0, x1, y1);
        }
        }
    }
    // A layer that was never closed draws nothing: its scope runs to the frame's end.
    let last = instances.len().saturating_sub(1) as u32;
    for o in open.drain(..) {
        let l = &mut plans[o.at];
        l.show = Show::Hidden;
        l.end = last;
    }
}

/// The tiles holding any of `reg`'s pixels (`[x0, y0, x1, y1)`, device px), including the 1 px
/// bilinear border that `backdrop::blur` may sample at the region's clamped edges.
pub(super) fn region_tiles(reg: [f32; 4], cols: u32, rows: u32) -> impl Iterator<Item = usize> {
    let x0 = (reg[0].floor() as u32).saturating_sub(1);
    let y0 = (reg[1].floor() as u32).saturating_sub(1);
    let x1 = (reg[2].ceil() as u32).saturating_add(1);
    let y1 = (reg[3].ceil() as u32).saturating_add(1);
    let (tx0, tx1) = (x0 / TILE_W, x1.div_ceil(TILE_W).min(cols));
    ((y0 / TILE_H)..y1.div_ceil(TILE_H).min(rows)).flat_map(move |ty| (tx0..tx1).map(move |tx| (ty * cols + tx) as usize))
}

pub(super) fn cut(a: [i32; 4], b: [i32; 4]) -> [i32; 4] {
    let r = [a[0].max(b[0]), a[1].max(b[1]), a[2].min(b[2]), a[3].min(b[3])];
    if r[2] > r[0] && r[3] > r[1] { r } else { [0; 4] }
}

impl Bins {
    #[doc(hidden)]
    pub fn of(scene: &Scene<'_>) -> Bins {
        let mut bins = Bins::default();
        let mut scratch = BinsScratch::default();
        bins.refill(scene, &mut scratch);
        bins
    }

    pub(super) fn clear(&mut self) {
        self.cols = 0;
        self.rows = 0;
        self.start.clear();
        self.index.clear();
        self.bounds.clear();
        self.covered.clear();
        self.within.clear();
        self.blurs.clear();
        self.barriers.clear();
        self.effect_members.clear();
        self.has_effects = false;
        self.quiet.clear();
        self.culled = 0;
        self.layers.clear();
        self.scope.clear();
        self.inline_cutouts.clear();
    }

    pub(super) fn refill(&mut self, scene: &Scene<'_>, scratch: &mut BinsScratch) {
        self.refill_with_cache(scene, scratch, None);
    }

    pub(super) fn refill_with_cache(
        &mut self,
        scene: &Scene<'_>,
        scratch: &mut BinsScratch,
        cache: Option<(&mut LayerCache, &mut super::image_stamps::ImageStamps, &dyn super::raster::Exec)>,
    ) {
        let (w, h) = scene.size;
        let (cols, rows) = (w.div_ceil(TILE_W), h.div_ceil(TILE_H));
        let tiles = (cols * rows) as usize;
        self.cols = cols;
        self.rows = rows;
        plan_layers_inner(scene.instances, scene.spatial_nodes, (w, h), &mut self.layers, &mut scratch.open, &mut self.scope.0);
        if scene.has_active_spatial_nodes() {
            self.inline_cutouts.clear();
        } else {
            detect_inline_cutouts(scene.instances, &mut self.layers, &mut self.inline_cutouts);
        }
        let layer_has_effect = bounds::mark_cpu_effect_layers(scene, &mut self.layers);
        let wide = match cache {
            Some((layer_cache, stamps, wide)) => {
                layer_cache.plan_and_rasterize(scene, &mut self.layers, stamps, wide);
                Some(wide)
            }
            None => None,
        };
        // Within a layer drawn to its own target or scissored flat, nothing reaches past its
        // bounds; inside a target of its own, nothing stands in for what's under the layer.
        // Skip `pixel_bounds` entirely for hidden, turned, and cached layer bodies, merge
        // `BackdropBlur` planning into the same walk, and record only full-tile `Rect`/`Effect`
        // candidates for tile-occlusion culling.
        let count = scene.instances.len();
        self.bounds.clear();
        self.bounds.resize(count, [0; 4]);
        self.within.clear();
        self.within.resize(count, TOP);
        self.blurs.clear();
        self.barriers.clear();
        self.effect_members.clear();
        self.has_effects = false;
        self.quiet.clear();
        self.quiet.resize(tiles, false);
        scratch.stack.clear();
        scratch.runs.clear();
        scratch.full_tile.clear();
        let mut mark_cur = 0usize;
        let mut n = 0usize;
        let mut total_non_scope = 0usize;
        let marks = self.scope.as_slice();
        while n < count {
            while mark_cur < marks.len() && (marks[mark_cur].0 as usize) < n { mark_cur += 1; }
            let inside = scratch.stack.last().map(|s| s.0);
            let within_val = scratch.stack.last().map_or(TOP, |s| s.1);
            if let Some(&(mark_idx, p)) = marks.get(mark_cur) && mark_idx as usize == n {
                mark_cur += 1;
                self.within[n] = within_val;
                let l = &self.layers[p as usize];
                if scene.instances[n].kind() == Some(Kind::Layer) {
                    match l.show {
                        Show::Hidden => {
                            let end = (l.end as usize).clamp(n, count - 1);
                            n = end + 1;
                            continue;
                        }
                        Show::Flat => {
                            let i = &scene.instances[n];
                            let scissor = if i.clip == NO_CLIP {
                                inside.unwrap_or([0, 0, w as i32, h as i32])
                            } else {
                                let (cx0, cy0) = (i.clip[0].max(0.0), i.clip[1].max(0.0));
                                let (cx1, cy1) = (i.clip[2].min(w as f32), i.clip[3].min(h as f32));
                                let s = if cx1 > cx0 && cy1 > cy0 {
                                    [cx0.floor().clamp(0.0, w as f32) as i32, cy0.floor().clamp(0.0, h as f32) as i32,
                                     cx1.ceil().clamp(0.0, w as f32) as i32, cy1.ceil().clamp(0.0, h as f32) as i32]
                                } else { [0; 4] };
                                inside.map_or(s, |o| cut(s, o))
                            };
                            scratch.stack.push((scissor, within_val));
                        }
                        // Turned, cached, and inline leaf cutout scopes draw only at their `LayerEnd`.
                        Show::InlineCutout(_) => {
                            let end = l.end as usize;
                            self.bounds[end] = inside.map_or(l.bounds, |o| cut(l.bounds, o));
                            self.within[end] = within_val;
                            n = end + 1; continue;
                        }
                        Show::Render if l.turn.is_some() || l.cache_ref.is_some() || l.cpu_effect => {
                            let (end, rect) = (l.end as usize, if l.turn.is_some() || l.cpu_effect { l.bounds } else { l.vis });
                            self.bounds[end] = inside.map_or(rect, |o| cut(rect, o));
                            self.within[end] = within_val;
                            n = end + 1; continue;
                        }
                        Show::Render => {
                            self.bounds[n] = inside.map_or(l.bounds, |o| cut(l.bounds, o));
                            scratch.stack.push((self.bounds[n], p));
                        }
                    }
                } else {
                    let popped = scratch.stack.pop();
                    self.bounds[n] = if l.show == Show::Render { popped.map_or([0; 4], |s| s.0) } else { [0; 4] };
                    self.within[n] = scratch.stack.last().map_or(TOP, |s| s.1);
                }
                n += 1;
                continue;
            }
            let run_end = marks.get(mark_cur).map_or(count, |&(m, _)| m as usize);
            scratch.runs.push(bounds::BoundsRun {
                start: n as u32,
                end: run_end as u32,
                inside,
                within_val,
                stack_empty: scratch.stack.is_empty(),
            });
            total_non_scope += run_end - n;
            n = run_end;
        }
        bounds::compute_bounds(
            scene, &scratch.runs, total_non_scope, (w, h), cols, rows, wide, &self.layers,
            &self.scope, &mut self.bounds, &mut self.within, &mut self.quiet, &mut self.blurs,
            &mut self.effect_members, &mut self.barriers, &mut scratch.full_tile, &mut scratch.barriers,
        );
        self.has_effects = scene.cpu_effects && (layer_has_effect || !self.effect_members.is_empty());
        // The last opaque instance covering each tile whole, plus one (0: none).
        scratch.first.clear();
        scratch.first.resize(tiles, 0);
        for &n_u32 in &scratch.full_tile {
            let n = n_u32 as usize;
            let i = &scene.instances[n];
            if i.spatial_id() != 0 { continue; }
            let b = self.bounds[n];
            if let Some(solid) = opaque_box_for(i, scene.cpu_effects) {
                let clip = Clip::of(i);
                let (tx0, tx1, ty0, ty1) = covered_tile_range(b, w, h, cols, rows);
                for ty in ty0..ty1 {
                    let y_end = ((ty + 1) * TILE_H).min(h);
                    let (y0, y1) = ((ty * TILE_H) as f32 + 0.5, (y_end - 1) as f32 + 0.5);
                    let span = |y: f32| intersect(solid.span(y), clip_span(&clip, y));
                    let (top, bottom) = (span(y0), span(y1));
                    let row = (ty * cols) as usize;
                    for tx in tx0..tx1 {
                        let x_end = ((tx + 1) * TILE_W).min(w);
                        let (x0, x1) = ((tx * TILE_W) as f32 + 0.5, (x_end - 1) as f32 + 0.5);
                        if top.0 <= x0 && top.1 >= x1 && bottom.0 <= x0 && bottom.1 >= x1 && !self.quiet[row + tx as usize] {
                            scratch.first[row + tx as usize] = n_u32 + 1;
                        }
                    }
                }
            }
        }
        self.start.clear();
        self.start.resize(tiles + 1, 0);
        let mut culled = 0usize;
        let first = &scratch.first;
        for (n, b) in self.bounds.iter().enumerate() {
            if b[2] <= b[0] || b[3] <= b[1] { continue; }
            let n1 = n as u32 + 1;
            let (tx0, tx1) = (b[0] as u32 / TILE_W, (b[2] as u32).div_ceil(TILE_W));
            for ty in b[1] as u32 / TILE_H..(b[3] as u32).div_ceil(TILE_H) {
                let row = (ty * cols) as usize;
                for tx in tx0..tx1 {
                    let t = row + tx as usize;
                    if n1 >= first[t] { self.start[t + 1] += 1; } else { culled += 1; }
                }
            }
        }
        for t in 0..tiles { self.start[t + 1] += self.start[t]; }
        self.culled = culled;
        self.index.clear();
        self.index.resize(self.start[tiles] as usize, 0);
        scratch.at.clear();
        scratch.at.extend_from_slice(&self.start);
        for (n, b) in self.bounds.iter().enumerate() {
            if b[2] <= b[0] || b[3] <= b[1] { continue; }
            let n_u32 = n as u32;
            let n1 = n_u32 + 1;
            let (tx0, tx1) = (b[0] as u32 / TILE_W, (b[2] as u32).div_ceil(TILE_W));
            for ty in b[1] as u32 / TILE_H..(b[3] as u32).div_ceil(TILE_H) {
                let row = (ty * cols) as usize;
                for tx in tx0..tx1 {
                    let t = row + tx as usize;
                    if n1 >= first[t] {
                        self.index[scratch.at[t] as usize] = n_u32;
                        scratch.at[t] += 1;
                    }
                }
            }
        }
        self.covered.clear();
        self.covered.extend(first.iter().map(|&f| f > 0));
    }

    pub(super) fn tile(&self, t: usize) -> &[u32] {
        &self.index[self.start[t] as usize..self.start[t + 1] as usize]
    }

    pub(super) fn tile_count(&self) -> usize { (self.cols * self.rows) as usize }

    pub(super) fn len(&self) -> usize { self.index.len() }
}

#[inline]
fn non_scope_bounds(scene: &Scene<'_>, idx: usize, i: &Instance, w: i32, h: i32, inside: Option<[i32; 4]>) -> [i32; 4] {
    if scene.cpu_effects && i.kind() == Some(Kind::Effect) {
        return bounds::effect_slot_bounds(scene, idx as u32, (w as u32, h as u32), inside);
    }
    let b = if i.spatial_id() != 0 {
        bounds::spatial_pixel_bounds(scene, i, w, h)
    } else {
        let b = pixel_bounds(i, w, h);
        if b[2] == 0 && let Some(fb) = i.effect_fallback_rect() {
            fb.pixel_bounds(w, h)
        } else {
            b
        }
    };
    inside.map_or(b, |o| cut(b, o))
}

/// Tile coordinate range `(tx0, tx1, ty0, ty1)` whose viewport-clipped pixel rects
/// `[tx * TILE_W .. ((tx + 1) * TILE_W).min(w)) × [ty * TILE_H .. ((ty + 1) * TILE_H).min(h))`
/// lie completely inside `b`.
#[inline]
fn covered_tile_range(b: [i32; 4], w: u32, h: u32, cols: u32, rows: u32) -> (u32, u32, u32, u32) {
    if b[2] <= b[0] || b[3] <= b[1] {
        return (0, 0, 0, 0);
    }
    let tx0 = (b[0] as u32).div_ceil(TILE_W);
    let ty0 = (b[1] as u32).div_ceil(TILE_H);
    let tx1 = if b[2] as u32 >= w { cols } else { (b[2] as u32 / TILE_W).min(cols) };
    let ty1 = if b[3] as u32 >= h { rows } else { (b[3] as u32 / TILE_H).min(rows) };
    (tx0, tx1, ty0, ty1)
}

#[inline]
fn covers_any_full_tile(b: [i32; 4], w: u32, h: u32, cols: u32, rows: u32) -> bool {
    let (tx0, tx1, ty0, ty1) = covered_tile_range(b, w, h, cols, rows);
    tx0 < tx1 && ty0 < ty1
}

/// The pixels whose centres lie in the quad the vertex shader draws for `i` (`base_vs`), within
/// the reach of its clip and the target. Empty for what rasterises nothing.
#[inline]
#[doc(hidden)]
pub fn pixel_bounds(i: &Instance, w: i32, h: i32) -> [i32; 4] {
    i.pixel_bounds(w, h)
}

/// A rounded box and how far inside its edge a pixel centre must be to be whole: the region of
/// pixels a box kind paints in one colour.
#[derive(Clone, Copy, PartialEq)]
pub(super) struct Solid {
    pub edges: [f32; 4],
    pub radii: [f32; 4],
    pub inset: f32,
}

impl Solid {
    fn corner_reaches(&self) -> [f32; 4] {
        let [x0, y0, x1, y1] = self.edges;
        let m = ((x1 - x0) * 0.5).min((y1 - y0) * 0.5);
        self.radii.map(|r| if r < 0.0 { corner_extent(-(-r).min(m)) } else { r.min(m) })
    }

    /// How far in from its top and bottom edges the span stops narrowing for the corners.
    pub(super) fn bands(&self) -> (f32, f32) {
        let r = self.corner_reaches();
        (r[0].max(r[1]).max(self.inset), r[3].max(r[2]).max(self.inset))
    }

    /// How far in from its left and right edges the span stops narrowing for the corners.
    pub(super) fn h_bands(&self) -> (f32, f32) {
        let r = self.corner_reaches();
        (r[0].max(r[3]).max(self.inset), r[1].max(r[2]).max(self.inset))
    }

    /// The pixel centres `[a, b]` on the row with centre `y` that lie at least `inset` inside the
    /// box (its signed distance at most `-inset`), conservatively near rounded corners.
    pub(super) fn span(&self, y: f32) -> (f32, f32) {
        let [x0, y0, x1, y1] = self.edges;
        let (top, bottom) = (y - y0, y1 - y);
        let t = self.inset;
        if top < t || bottom < t { return EMPTY; }
        let m = ((x1 - x0) * 0.5).min((y1 - y0) * 0.5);
        let reach = |r: f32| if r < 0.0 { corner_extent(-(-r).min(m)) } else { r.min(m) };
        let mid_y = y0 + (y1 - y0) * 0.5;
        let mid_eps = y0.abs().max(y1.abs()) * (4.0 * f32::EPSILON);
        let (rl, rr) = if y < mid_y - mid_eps {
            (reach(self.radii[0]), reach(self.radii[1]))
        } else if y > mid_y + mid_eps {
            (reach(self.radii[3]), reach(self.radii[2]))
        } else {
            (reach(self.radii[0]).max(reach(self.radii[3])), reach(self.radii[1]).max(reach(self.radii[2])))
        };
        let near = top.min(bottom);
        let a = x0 + if rl > 0.0 && near <= rl + mid_eps { rl.max(t) } else { t };
        let b = x1 - if rr > 0.0 && near <= rr + mid_eps { rr.max(t) } else { t };
        (a, b)
    }
}

pub(super) const EMPTY: (f32, f32) = (f32::INFINITY, f32::NEG_INFINITY);

pub(super) fn intersect(a: (f32, f32), b: (f32, f32)) -> (f32, f32) {
    (a.0.max(b.0), a.1.min(b.1))
}

/// Where on row `y` the clip is whole (`clip_alpha` is 1).
pub(super) fn clip_span(clip: &Clip, y: f32) -> (f32, f32) {
    if clip.has_spatial() { return EMPTY; }
    let c = clip.rect;
    if !(c[2] > c[0] && c[3] > c[1]) { return EMPTY; }
    let inset = clip.inset();
    if y < c[1] + inset[1] || y > c[3] - inset[3] { return EMPTY; }
    let edges = (c[0] + inset[0], c[2] - inset[2]);
    match clip.radii {
        None => edges,
        Some(radii) => intersect(edges, Solid { edges: c, radii, inset: 0.5 }.span(y)),
    }
}

/// Horizontal pixel-centre span on row `y` where `clip.alpha([px, y])` is constant across `x`,
/// paired with that constant row alpha (`1.0` when `y` is past top/bottom insets).
///
/// Outside the horizontal interior or for an empty clip, returns `EMPTY`. For non-rounded clips
/// the horizontal interior span `(c[0] + inset[0], c[2] - inset[2])` stays valid across every row
/// including top/bottom `ScrollFade` strips (with `row_alpha = clip.vertical_alpha(y)`).
#[inline]
pub(super) fn clip_row_span(clip: &Clip, y: f32) -> ((f32, f32), f32) {
    if clip.has_spatial() { return (EMPTY, 0.0); }
    let c = clip.rect;
    if !(c[2] > c[0] && c[3] > c[1]) {
        return (EMPTY, 0.0);
    }
    let inset = clip.inset();
    let row_alpha = if y >= c[1] + inset[1] && y <= c[3] - inset[3] {
        1.0
    } else {
        clip.vertical_alpha(y)
    };
    let edges = (c[0] + inset[0], c[2] - inset[2]);
    let span = match clip.radii {
        None => edges,
        Some(_) if (c[2] - c[0]) > 4_194_304.0 || (c[3] - c[1]) > 4_194_304.0 => EMPTY,
        Some(radii) => intersect(edges, Solid { edges: c, radii, inset: 0.5 }.span(y)),
    };
    (span, row_alpha)
}

/// The region a box kind paints in one colour, if it's opaque there: the interior of a
/// `KIND_RECT` (inside its border, when it has one) whose colour there has alpha 1.
pub(super) fn opaque_box(i: &Instance) -> Option<Solid> {
    opaque_box_for(i, false)
}

/// Like [`opaque_box`], returning `None` for `Kind::Effect` when `cpu_effects` is `true` so a
/// packed fallback never culls backdrop pixels underneath an active CPU effect hook.
#[inline]
pub(super) fn opaque_box_for(i: &Instance, cpu_effects: bool) -> Option<Solid> {
    if i.spatial_id() != 0 {
        return None;
    }
    if i.kind() == Some(Kind::Rect) {
        return (i.fill[3] >= 1.0).then(|| interior(i)).flatten();
    }
    if !cpu_effects && let Some(fb) = i.effect_fallback_rect() && fb.fill[3] >= 1.0 {
        return interior(&fb);
    }
    None
}

/// Where a `KIND_RECT` or `KIND_GRADIENT` paints its fill whole, over nothing of its border.
pub(super) fn interior(i: &Instance) -> Option<Solid> {
    if i.kind() == Some(Kind::Rect) && (is_slanted(i) || i.uv[2] < 0.0) { return None; }
    let edges = [i.rect[0], i.rect[1], i.rect[0] + i.rect[2], i.rect[1] + i.rect[3]];
    let soft = i.params[2].max(shader_consts::SOFT_MIN);
    let bw = i.params[0];
    if bw <= 0.0 { return Some(Solid { edges, radii: i.radii, inset: soft }); }
    if i.kind() == Some(Kind::Rect) && has_sides(i) {
        // The per-side inner box is inside the outer one, which is whole wherever it is.
        let half = [i.rect[2] * 0.5, i.rect[3] * 0.5];
        let (c, ih, radii) = sides_inner(i, [i.rect[0] + half[0], i.rect[1] + half[1]], half);
        return Some(Solid { edges: [c[0] - ih[0], c[1] - ih[1], c[0] + ih[0], c[1] + ih[1]], radii, inset: soft });
    }
    Some(Solid { edges, radii: i.radii, inset: soft + bw })
}

/// Whether every pixel centre of `r` is inside `solid` (if given) where `clip` is whole: true at
/// its first and last rows means true between (both regions are convex).
pub(super) fn covers(solid: Option<&Solid>, clip: &Clip, r: [f32; 4]) -> bool {
    let (x0, x1) = (r[0] + 0.5, r[2] - 0.5);
    [r[1] + 0.5, r[3] - 0.5].iter().all(|&y| {
        let span = solid.map_or(clip_span(clip, y), |s| intersect(s.span(y), clip_span(clip, y)));
        span.0 <= x0 && span.1 >= x1
    })
}
