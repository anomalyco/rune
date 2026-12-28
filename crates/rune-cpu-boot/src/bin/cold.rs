//! Cold layer-planning, quarter-turn geometry, and scope-marker binning helpers outlined from `bin`.
//!
//! Keeps `Kind::Layer` / `Kind::LayerEnd` planning, rotated/unclosed-layer handling, and scope-walk
//! transitions (hidden, flat scissor, inline cutout, turned, cached, and CPU-effect layers) out of
//! `plan_layers_inner` and `Bins::refill_with_cache`.

use rune_paint::{Instance, Kind, NO_CLIP, SpatialNode, is_scissor_clip, unpack_u64_f32};

use super::super::cache::MAX_LAYER_COORD;
use super::bounds;
use super::{Layer, OpenLayer, Show, TOP, Turn, cut};

/// How far from a multiple of 90° a turn may be and still count as one.
const QUARTER_EPS: f32 = 1e-4;
const RAD_EPS: f64 = QUARTER_EPS as f64 * std::f64::consts::FRAC_PI_2;

/// The cosine, sine and pivot of layer record `i`'s turn, when this painter draws it: a multiple
/// of 90° of a scope that is neither cached nor plus-lighter. Any other turn needs the GPU.
#[cold]
#[inline(never)]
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
#[cold]
#[inline(never)]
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

pub(super) struct PlanState<'a> {
    pub(super) spatial_nodes: &'a [SpatialNode],
    pub(super) viewport: (u32, u32),
    pub(super) sw_fx: crate::software_fx::SoftwareFx<'a>,
    pub(super) root_offset: u32,
    pub(super) plans: &'a mut Vec<Layer>,
    pub(super) open: &'a mut Vec<OpenLayer>,
    pub(super) marks: &'a mut Vec<(u32, u32)>,
}

#[inline]
pub(super) fn union_edges(e: &mut [f32; 4], x0: f32, y0: f32, x1: f32, y1: f32) {
    if x1 <= x0 || y1 <= y0 { return; }
    e[0] = e[0].min(x0);
    e[1] = e[1].min(y0);
    e[2] = e[2].max(x1);
    e[3] = e[3].max(y1);
}

#[allow(clippy::too_many_arguments)]
#[cold]
#[inline(never)]
fn turned_frame(
    open: &[OpenLayer],
    parent_free: bool,
    viewport: (u32, u32),
    eff_clip: [f32; 4],
    sp_off: [f32; 2],
    turn: Option<([f32; 2], [f32; 2])>,
    xform: Option<rune_paint::LayerTransform>,
    fx_pad: [f32; 4],
) -> [f32; 4] {
    let outer = match open.last() {
        Some(p) if parent_free => p.frame,
        _ => [0.0, 0.0, viewport.0 as f32, viewport.1 as f32],
    };
    let shown = [outer[0].max(eff_clip[0]), outer[1].max(eff_clip[1]), outer[2].min(eff_clip[2]), outer[3].min(eff_clip[3])];
    let local_shown = [shown[0] - sp_off[0], shown[1] - sp_off[1], shown[2] - sp_off[0], shown[3] - sp_off[1]];
    if !(local_shown[2] > local_shown[0] && local_shown[3] > local_shown[1]) {
        return [0.0; 4];
    }
    let base = if let Some(xf) = xform {
        match xf.inverse_bounds(local_shown) {
            Some(b) => [b[0] - 1.0, b[1] - 1.0, b[2] + 1.0, b[3] + 1.0],
            None => return [0.0; 4],
        }
    } else if let Some((cs, pivot)) = turn {
        turn_rect(local_shown, [cs[0], -cs[1]], pivot)
    } else {
        local_shown
    };
    [base[0] - fx_pad[2], base[1] - fx_pad[3], base[2] + fx_pad[0], base[3] + fx_pad[1]]
}

// `free`: the scope is turned or inside one that is, so the window doesn't bound its contents
// (the turn may bring any of them into it); `frame` does: the window and the clips of it and its
// turned ancestors, turned back into its coordinates (the GPU's `frame`).
#[inline(never)]
pub(super) fn open_layer(state: &mut PlanState<'_>, index: usize, i: &Instance) {
    let parent = state.open.last().map(|o| o.at);
    // Inside a turned scope, its frame bounds what a layer holds, not its ancestors' clips.
    let parent_free = state.open.last().is_some_and(|p| p.free);
    let limit = match state.open.last() {
        Some(p) if !p.free => [p.clip[0].max(p.limit[0]), p.clip[1].max(p.limit[1]), p.clip[2].min(p.limit[2]), p.clip[3].min(p.limit[3])],
        _ => NO_CLIP,
    };
    let sid = i.spatial_id();
    let is_cache_marker = i.params[3] == 1.0;
    let sp = bounds::resolve_layer_spatial(state.spatial_nodes, i, is_cache_marker);
    let opacity = if i.fill[3].is_nan() { 0.0 } else { i.fill[3].clamp(0.0, 1.0) };
    let hidden = sp.hidden
        || opacity == 0.0
        || !(sp.eff_clip[2] > sp.eff_clip[0] && sp.eff_clip[3] > sp.eff_clip[1])
        || !(i.clip[2] > i.clip[0] && i.clip[3] > i.clip[1])
        || i.layer_transform().is_some_and(rune_paint::LayerTransform::is_singular)
        || parent.is_some_and(|p| state.plans[p].show == Show::Hidden);
    let sw_fx_pad = if !hidden && (state.sw_fx.enabled || !state.sw_fx.render_effects.is_empty()) {
        crate::software_fx::layer_fx_pad(state.sw_fx, state.root_offset, index as u32, i)
    } else {
        None
    };
    let sw_bypass_cache = sw_fx_pad.is_some()
        || (state.sw_fx.enabled && (i.layer_transform().is_some() || !i.layer_filter().is_linear() || i.layer_mips()));
    let cache = is_cache_marker && sid == 0 && !sw_bypass_cache;
    let additive = i.layer_blend() == rune_core::Blend::PlusLighter;
    let blend_mode = i.layer_blend_mode();
    let isolated = i.layer_isolated();
    let additive_parent = parent.is_some_and(|p| state.plans[p].additive);
    let hole = sp.hole;
    let flat = sid == 0 && !cache && i.layer_fade_stops().is_none() && opacity == 1.0 && !additive && !additive_parent && blend_mode.is_normal() && !isolated && i.fade[3] == 0
        && is_scissor_clip(i.clip, i.fade) && hole[3] == 0.0;
    let raw_turn = if hidden || i.border[1] == 0.0 { None } else { quarter(i) };
    let sw_ok = state.sw_fx.enabled && !hidden && !cache;
    let xform = if sw_ok && raw_turn.is_none() {
        i.layer_transform().filter(|t| !t.is_singular())
    } else {
        None
    };
    let fx_pad_opt = if !hidden && !cache { sw_fx_pad } else { None };
    let fx_pad = fx_pad_opt.unwrap_or([0.0; 4]);
    let sp_moved = sp.sp_off[0] != 0.0 || sp.sp_off[1] != 0.0;
    let sp_unrotated = !hidden && !cache && (!additive || state.sw_fx.enabled) && raw_turn.is_none() && xform.is_none()
        && (sp_moved || fx_pad_opt.is_some());
    let turn = if sp_unrotated || xform.is_some() {
        Some(([1.0, 0.0], [0.0, 0.0]))
    } else {
        raw_turn
    };
    let free = turn.is_some() || parent_free;
    let frame = if free {
        turned_frame(state.open.as_slice(), parent_free, state.viewport, sp.eff_clip, sp.sp_off, turn, xform, fx_pad)
    } else {
        NO_CLIP
    };
    let hidden = hidden || (free && !(frame[2] > frame[0] && frame[3] > frame[1]));
    let show = if hidden { Show::Hidden } else if flat && turn.is_none() { Show::Flat } else { Show::Render };
    let cache_key = cache.then(|| (unpack_u64_f32(i.radii), unpack_u64_f32(i.uv)));
    let plan_id = state.plans.len() as u32;
    state.marks.push((index as u32, plan_id));
    state.open.push(OpenLayer { at: state.plans.len(), edges: [i.rect[0], i.rect[1], i.rect[0] + i.rect[2], i.rect[1] + i.rect[3]], clip: sp.eff_clip, limit, cache, turn, xform, fx_pad, free, frame, sp_off: sp.sp_off, sp_unrotated });
    state.plans.push(Layer { begin: index as u32, end: 0, show, bounds: [0; 4], vis: [0; 4], edges: [0; 4], additive, blend_mode, hole, turn: None, cache: cache_key, cache_ref: None, cpu_effect: false, dither: rune_paint::dither::LayerDither::None });
}

#[cold]
#[inline(never)]
fn close_turned_layer(state: &mut PlanState<'_>, index: usize, o: OpenLayer, cs: [f32; 2], pivot: [f32; 2]) {
    let (f, viewport, pad) = (o.frame, state.viewport, o.fx_pad);
    let e = [o.edges[0] - pad[0], o.edges[1] - pad[1], o.edges[2] + pad[2], o.edges[3] + pad[3]];
    let raw_t = [e[0].max(f[0]), e[1].max(f[1]), e[2].min(f[2]), e[3].min(f[3])];
    let l = &mut state.plans[o.at];
    l.end = index as u32;
    if !(raw_t[2] > raw_t[0] && raw_t[3] > raw_t[1]) { l.show = Show::Hidden; return; }
    let t = [raw_t[0].floor(), raw_t[1].floor(), raw_t[2].ceil(), raw_t[3].ceil()];
    if !t.iter().all(|v| v.is_finite() && v.abs() <= MAX_LAYER_COORD) { l.show = Show::Hidden; return; }
    if (o.xform.is_some() || pad != [0.0; 4])
        && ((t[2] - t[0]) > crate::software_fx::MAX_SW_FX_DIM as f32
            || (t[3] - t[1]) > crate::software_fx::MAX_SW_FX_DIM as f32)
    {
        l.show = Show::Hidden;
        return;
    }
    let turned_local = match o.xform {
        Some(xf) => xf.forward_bounds([t[0] - 1.0, t[1] - 1.0, t[2] + 1.0, t[3] + 1.0]),
        None => turn_rect(t, cs, pivot),
    };
    let turned = [turned_local[0] + o.sp_off[0], turned_local[1] + o.sp_off[1], turned_local[2] + o.sp_off[0], turned_local[3] + o.sp_off[1]];
    let (c, raw_s) = if let Some(p) = state.open.last().filter(|p| p.free) {
        let c = [o.clip[0].max(p.frame[0]), o.clip[1].max(p.frame[1]), o.clip[2].min(p.frame[2]), o.clip[3].min(p.frame[3])];
        (c, [turned[0].max(c[0]), turned[1].max(c[1]), turned[2].min(c[2]), turned[3].min(c[3])])
    } else {
        let c = [o.clip[0].max(o.limit[0]), o.clip[1].max(o.limit[1]), o.clip[2].min(o.limit[2]), o.clip[3].min(o.limit[3])];
        (c, [turned[0].max(c[0]).max(0.0), turned[1].max(c[1]).max(0.0), turned[2].min(c[2]).min(viewport.0 as f32), turned[3].min(c[3]).min(viewport.1 as f32)])
    };
    if !(c[2] > c[0] && c[3] > c[1] && raw_s[2] > raw_s[0] && raw_s[3] > raw_s[1]) {
        l.show = Show::Hidden; return;
    }
    let shown = [raw_s[0].floor(), raw_s[1].floor(), raw_s[2].ceil(), raw_s[3].ceil()];
    if !shown.iter().all(|v| v.is_finite() && v.abs() <= MAX_LAYER_COORD) { l.show = Show::Hidden; return; }
    l.bounds = [shown[0] as i32, shown[1] as i32, shown[2] as i32, shown[3] as i32];
    l.turn = Some(Turn { cs, pivot, target: [t[0] as i32, t[1] as i32, t[2] as i32, t[3] as i32], offset: o.sp_off, unrotated: o.sp_unrotated, xform: o.xform });
    let child_blends = !l.blend_mode.is_normal();
    if let Some(p) = state.open.last_mut() {
        if !p.cache { union_edges(&mut p.edges, turned[0], turned[1], turned[2], turned[3]); }
        if child_blends && state.plans[p.at].show == Show::Flat { state.plans[p.at].show = Show::Render; }
    }
}

#[inline(never)]
pub(super) fn close_layer(state: &mut PlanState<'_>, index: usize) {
    let Some(o) = state.open.pop() else { return };
    state.marks.push((index as u32, o.at as u32));
    if let Some((cs, pivot)) = o.turn {
        close_turned_layer(state, index, o, cs, pivot);
        return;
    }
    let (e, viewport) = (o.edges, state.viewport);
    let raw_vis = if state.plans[o.at].show == Show::Hidden {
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
    let l = &mut state.plans[o.at];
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
    let child_dither = if child_visible { l.dither } else { rune_paint::dither::LayerDither::None };
    if child_visible && let Some(p) = state.open.last_mut() {
        state.plans[p.at].dither = state.plans[p.at].dither.union(child_dither);
        if !p.cache { union_edges(&mut p.edges, edges[0], edges[1], edges[2], edges[3]); }
        if child_blends && state.plans[p.at].show == Show::Flat { state.plans[p.at].show = Show::Render; }
    }
}

/// Marks any unclosed layers hidden, extending their scope through `last`.
#[cold]
#[inline(never)]
pub(super) fn close_unclosed_layers(plans: &mut [Layer], open: &mut Vec<OpenLayer>, last: u32) {
    for o in open.drain(..) {
        let l = &mut plans[o.at];
        l.show = Show::Hidden;
        l.end = last;
    }
}

pub(super) struct ScopeWalk<'a> {
    pub(super) instances: &'a [Instance],
    pub(super) layers: &'a [Layer],
    pub(super) size: (u32, u32),
    pub(super) stack: &'a mut Vec<([i32; 4], u32)>,
    pub(super) bounds: &'a mut [[i32; 4]],
    pub(super) within: &'a mut [u32],
}

/// Advances the `Bins::refill_with_cache` scope walk past scope marker `n` (plan `p`).
#[inline(never)]
pub(super) fn step_scope_mark(walk: &mut ScopeWalk<'_>, n: usize, p: u32) -> usize {
    let inside = walk.stack.last().map(|s| s.0);
    let within_val = walk.stack.last().map_or(TOP, |s| s.1);
    walk.within[n] = within_val;
    let l = &walk.layers[p as usize];
    let (w, h) = walk.size;
    if walk.instances[n].kind() == Some(Kind::Layer) {
        match l.show {
            Show::Hidden => return (l.end as usize).clamp(n, walk.instances.len() - 1) + 1,
            Show::Flat => {
                let i = &walk.instances[n];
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
                walk.stack.push((scissor, within_val));
            }
            // Turned, cached, and inline leaf cutout scopes draw only at their `LayerEnd`.
            Show::InlineCutout(_) => {
                let end = l.end as usize;
                walk.bounds[end] = inside.map_or(l.bounds, |o| cut(l.bounds, o));
                walk.within[end] = within_val;
                return end + 1;
            }
            Show::Render if l.turn.is_some() || l.cache_ref.is_some() || l.cpu_effect => {
                let (end, rect) = (l.end as usize, if l.turn.is_some() || l.cpu_effect { l.bounds } else { l.vis });
                walk.bounds[end] = inside.map_or(rect, |o| cut(rect, o));
                walk.within[end] = within_val;
                return end + 1;
            }
            Show::Render => {
                walk.bounds[n] = inside.map_or(l.bounds, |o| cut(l.bounds, o));
                walk.stack.push((walk.bounds[n], p));
            }
        }
    } else {
        let popped = walk.stack.pop();
        walk.bounds[n] = if l.show == Show::Render { popped.map_or([0; 4], |s| s.0) } else { [0; 4] };
        walk.within[n] = walk.stack.last().map_or(TOP, |s| s.1);
    }
    n + 1
}
