//! Binning: which instances touch which tile, in painter order, from the quad the vertex shader
//! would rasterise for each, cut to its clip's reach. An opaque box that covers a whole tile
//! starts that tile over: nothing before it there can show.

#[cfg(any(test, feature = "test-hooks"))]
use rune_core::fx::FxHashMap;

use super::Scene;
use super::cache::{CacheKey, CacheRef, LayerCache};
use super::shade::{Clip, has_sides, is_slanted, sides_inner};
use rune_paint::{Instance, Kind, SpatialNode, corner_extent, shader_consts};

mod bounds;
mod cold;
mod cutout;
mod patch;
#[cfg(test)]
#[path = "bin_tests.rs"]
mod tests;

use bounds::BarrierScratch;
pub(super) use bounds::{Barrier, ScopeMarks};
pub(crate) use cold::quarter;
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
    xform: Option<rune_paint::LayerTransform>,
    fx_pad: [f32; 4],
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
    /// Composite dithering requirement accumulated from this layer's contents.
    pub dither: rune_paint::dither::LayerDither,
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
    /// `true` when prerendered solely for a non-zero spatial offset or software layer effect.
    pub(crate) unrotated: bool,
    /// General transform (non-90° rotation, 2×3 affine, or 3×3 perspective) when `software_effects`
    /// is enabled.
    pub(crate) xform: Option<rune_paint::LayerTransform>,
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
    plan_layers_inner(instances, &[SpatialNode::IDENTITY], viewport, crate::software_fx::SoftwareFx::default(), 0, plans, open, &mut marks);
    scope.clear();
    scope.extend(marks);
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn plan_layers_inner(
    instances: &[Instance], spatial_nodes: &[SpatialNode], viewport: (u32, u32),
    sw_fx: crate::software_fx::SoftwareFx<'_>, root_offset: u32,
    plans: &mut Vec<Layer>, open: &mut Vec<OpenLayer>, marks: &mut Vec<(u32, u32)>,
) {
    plans.clear();
    open.clear();
    marks.clear();
    let mut state = cold::PlanState { spatial_nodes, viewport, sw_fx, root_offset, plans, open, marks };
    for (index, i) in instances.iter().enumerate() {
        match i.kind() {
            Some(Kind::Layer) => cold::open_layer(&mut state, index, i),
            Some(Kind::LayerEnd) => cold::close_layer(&mut state, index),
            _ => if let Some(o) = state.open.last_mut() {
                state.plans[o.at].dither = state.plans[o.at].dither.union(rune_paint::dither::LayerDither::of_instance(i));
                if !o.cache {
                    let (x0, y0, x1, y1) = if i.spatial_id() != 0 {
                        bounds::spatial_layer_bounds(state.spatial_nodes, i)
                    } else {
                        i.layer_bounds_non_scope()
                    };
                    cold::union_edges(&mut o.edges, x0, y0, x1, y1);
                }
            },
        }
    }
    if !state.open.is_empty() {
        cold::close_unclosed_layers(state.plans.as_mut_slice(), state.open, instances.len().saturating_sub(1) as u32);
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
        plan_layers_inner(scene.instances, scene.spatial_nodes, (w, h), scene.sw_fx, scene.root_index_offset, &mut self.layers, &mut scratch.open, &mut self.scope.0);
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
            if let Some(&(mark_idx, p)) = marks.get(mark_cur) && mark_idx as usize == n {
                mark_cur += 1;
                let mut walk = cold::ScopeWalk {
                    instances: scene.instances,
                    layers: &self.layers,
                    size: (w, h),
                    stack: &mut scratch.stack,
                    bounds: &mut self.bounds,
                    within: &mut self.within,
                };
                n = cold::step_scope_mark(&mut walk, n, p);
                continue;
            }
            let inside = scratch.stack.last().map(|s| s.0);
            let within_val = scratch.stack.last().map_or(TOP, |s| s.1);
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
            if scene.sw_fx.root_additive || scene.instance_blend_at(n_u32).is_some() { continue; }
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

/// Where on row `y` a local (spatial-free) clip is whole (`clip_alpha` is 1).
fn local_clip_span(clip: &Clip, y: f32) -> (f32, f32) {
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

/// Where on row `y` the clip is whole (`clip_alpha` is 1), including any spatial node clip/fade
/// chain and cumulative opacity.
pub(super) fn clip_span(clip: &Clip, y: f32) -> (f32, f32) {
    let mut span = local_clip_span(clip, y);
    let Some((len, opacity)) = clip.spatial_len_opacity() else { return span; };
    if opacity != 1.0 { return EMPTY; }
    for k in 0..len {
        span = intersect(span, local_clip_span(&clip.spatial_factor(k), y));
    }
    span
}

/// Horizontal pixel-centre span on row `y` for a spatial-free clip where `clip.alpha([px, y])`
/// is constant across `x`.
fn local_clip_row_span(clip: &Clip, y: f32) -> (f32, f32) {
    let c = clip.rect;
    if !(c[2] > c[0] && c[3] > c[1]) {
        return EMPTY;
    }
    let inset = clip.inset();
    let edges = (c[0] + inset[0], c[2] - inset[2]);
    match clip.radii {
        None => edges,
        Some(_) if (c[2] - c[0]) > 4_194_304.0 || (c[3] - c[1]) > 4_194_304.0 => EMPTY,
        Some(radii) => intersect(edges, Solid { edges: c, radii, inset: 0.5 }.span(y)),
    }
}

/// Horizontal pixel-centre span on row `y` where `clip.alpha([px, y])` is constant across `x`,
/// paired with that constant row alpha (`1.0` when `y` is past top/bottom insets).
///
/// Outside the horizontal interior or for an empty clip, returns `EMPTY`. For non-rounded clips
/// the horizontal interior span `(c[0] + inset[0], c[2] - inset[2])` stays valid across every row
/// including top/bottom `ScrollFade` strips (with `row_alpha = clip.vertical_alpha(y)`). Spatial
/// node clip/fade chains intersect their per-node spans and multiply into `row_alpha`.
#[inline]
pub(super) fn clip_row_span(clip: &Clip, y: f32) -> ((f32, f32), f32) {
    let mut span = local_clip_row_span(clip, y);
    let Some((len, opacity)) = clip.spatial_len_opacity() else {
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
        return (span, row_alpha);
    };
    if !(opacity > 0.0 && opacity <= 1.0) {
        return (EMPTY, 0.0);
    }
    for k in 0..len {
        span = intersect(span, local_clip_row_span(&clip.spatial_factor(k), y));
    }
    (span, clip.vertical_alpha(y))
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
