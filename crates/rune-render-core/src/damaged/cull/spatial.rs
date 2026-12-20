//! GPU-parity [`SpatialNode`] projection and fail-closed bounds helpers for partial-damage culling.
//!
//! Mirrors `shader.wgsl` (`base_vs` / `eval_spatial`), `rect_fast.wgsl`, `rect_opaque.wgsl`,
//! `image_fast.wgsl`, and `glyph_compact*_unfaded.wgsl` (matching `draw/chunks.rs` in `#10442`).

#![forbid(unsafe_code)]

use crate::upload::chunks::{MAX_SAFE_LOCAL_COORD, shader_f32_finite};
use crate::{Instance, Kind, MAX_SPATIAL_NODES, NO_CLIP, SpatialNode};

/// Relative margin covering `f32` rounding divergence between CPU `f64` addition and GPU `f32`
/// vertex evaluation (`> 8` ULPs of IEEE-754 `f32`, where `1 ULP <= 2^-23`).
const F32_ROUND_REL: f64 = 1.0e-6;

/// Clip-edge magnitude at or above which `rect_fast.wgsl` and `glyph_compact*_unfaded.wgsl` leave
/// `Instance::clip` unshifted by `SpatialNode::offset`, matching [`NO_CLIP`] (`±1e6`).
const INSTANCE_OPEN_CLIP_EDGE: f32 = 1.0e6;

/// Maximum unclamped screen-space coordinate magnitude (`2^23`) representable at exact integer
/// precision in `f32` when forwarding child bounds into enclosing `Kind::Layer` blur/transform
/// projection. Larger finite results fail closed to the full viewport.
const MAX_EXACT_LAYER_EDGE: f64 = 8_388_608.0;

/// Spatial culling mode controlling how `Kind::Layer` clips and `SpatialNode::fade_parent`
/// ancestor chains are interpreted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SpatialCullMode {
    /// `Kind::Layer` clips were flattened into content-local child clips (`upload::flat_layers`),
    /// so plain-inline layer clips must not prune window-space bounds in `cull_runs`.
    pub(crate) flatten_layers: bool,
    /// Intersect up to 4 `fade_parent` ancestor clips (uber shaders calling `eval_spatial`).
    /// `false` on `Uber::FlatCore`, where `rect_fast.wgsl` and `glyph_compact_unfaded.wgsl`
    /// inspect only the immediate [`SpatialNode`].
    pub(crate) clip_ancestors: bool,
}

impl SpatialCullMode {
    /// Standard uber-shader mode (window-space inline layer clips, 4-hop ancestor clip chains).
    pub(crate) const UBER: Self = Self {
        flatten_layers: false,
        clip_ancestors: true,
    };
}

/// Cached single-entry lookup for [`resolve_spatial`] across contiguous spatial-id runs.
pub(super) type SpatialCache = Option<(u16, ResolvedSpatial)>;

/// [`SpatialNode`] evaluation result matching WGSL `base_vs` and `eval_spatial` (up to 4 hops).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum ResolvedSpatial {
    /// Hidden (`opacity <= 0.0` or `NaN`), inverted clip, or empty `1..=4`-hop clip intersection.
    Empty,
    /// Non-finite or `>= 2^99` offset/clip on this node or a visited `fade_parent`; fail closed.
    Unbounded,
    /// Active translation and optional padded `1..=4`-hop window-space clip intersection (`None`
    /// for identity/out-of-range slots, since `base_vs` skips `eval_spatial`).
    Active {
        offset: [f64; 2],
        clip: Option<[f64; 4]>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum LocalInstBounds {
    Empty,
    Rect([f32; 4]),
    Unbounded,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum ScreenBounds {
    Empty,
    Rect([f64; 4]),
    Unbounded,
}

/// Whether `nodes` contains at least one non-identity slot (`1..`). Slot `0` and slots
/// `>= MAX_SPATIAL_NODES` or `>= nodes.len()` are always implicitly [`SpatialNode::IDENTITY`].
#[inline]
pub(super) const fn has_active_spatial(nodes: &[SpatialNode]) -> bool {
    nodes.len() > 1
}

/// Whether every lane of `r` is finite with IEEE-754 exponent `< 0x7100_0000` (`|v| < 2^99`).
#[inline]
pub(super) fn rect_shader_finite(r: [f32; 4]) -> bool {
    r.iter().all(|&v| shader_f32_finite(v))
}

/// Whether every lane of `r` is finite with `|v| <= MAX_SAFE_LOCAL_COORD` (`2^22`).
#[inline]
pub(super) fn rect_within_safe_local(r: [f32; 4]) -> bool {
    r.iter()
        .all(|&v| v.is_finite() && v.abs() <= MAX_SAFE_LOCAL_COORD)
}

/// Resolves `raw_sid` against `nodes`, mirroring WGSL `base_vs` (`sid >= 256` maps to slot `0`
/// `IDENTITY`) and `eval_spatial` (cumulative `opacity` checked on `sn0` only; clip intersected
/// across up to 4 `fade_parent` hops `(meta >> 8) & 0xFF` stopping at `0` with `±1 px` AA pad;
/// fail closed on non-finite or exponent `>= 0x7100_0000` `offset`/`clip`).
fn resolve_spatial(nodes: &[SpatialNode], raw_sid: u16, clip_ancestors: bool) -> ResolvedSpatial {
    if raw_sid == 0 || usize::from(raw_sid) >= MAX_SPATIAL_NODES {
        return ResolvedSpatial::Active {
            offset: [0.0, 0.0],
            clip: None,
        };
    }
    let sid = usize::from(raw_sid);
    let Some(&sn0) = nodes.get(sid) else {
        return ResolvedSpatial::Active {
            offset: [0.0, 0.0],
            clip: None,
        };
    };
    // Mirrors WGSL `!(sn.opacity > 0.0)` while keeping `NaN` handling explicit.
    if sn0.opacity.is_nan() || sn0.opacity <= 0.0 {
        return ResolvedSpatial::Empty;
    }
    if !shader_f32_finite(sn0.offset[0]) || !shader_f32_finite(sn0.offset[1]) {
        return ResolvedSpatial::Unbounded;
    }
    let offset = [f64::from(sn0.offset[0]), f64::from(sn0.offset[1])];
    let mut eff: Option<[f64; 4]> = None;
    let mut cur = sid;
    // `Uber::FlatCore` runs `rect_fast.wgsl` / `glyph_compact_unfaded.wgsl`, which read only the
    // immediate node; uber shaders route `fade_parent != 0` to `eval_spatial` (up to 4 hops).
    let max_hops = if clip_ancestors { 4 } else { 1 };
    for _ in 0..max_hops {
        let sn = nodes.get(cur).copied().unwrap_or(SpatialNode::IDENTITY);
        if !rect_shader_finite(sn.clip) {
            return ResolvedSpatial::Unbounded;
        }
        if sn.clip[2] <= sn.clip[0] || sn.clip[3] <= sn.clip[1] {
            return ResolvedSpatial::Empty;
        }
        let padded = [
            f64::from(sn.clip[0]) - 1.0,
            f64::from(sn.clip[1]) - 1.0,
            f64::from(sn.clip[2]) + 1.0,
            f64::from(sn.clip[3]) + 1.0,
        ];
        let next = match eff {
            Some(prev) => [
                prev[0].max(padded[0]),
                prev[1].max(padded[1]),
                prev[2].min(padded[2]),
                prev[3].min(padded[3]),
            ],
            None => padded,
        };
        if !(next[2] > next[0] && next[3] > next[1]) {
            return ResolvedSpatial::Empty;
        }
        eff = Some(next);
        let parent = ((sn.meta >> 8) & 0xFF) as usize;
        if parent == 0 {
            break;
        }
        cur = parent;
    }
    ResolvedSpatial::Active { offset, clip: eff }
}

#[inline]
fn resolve_spatial_cached(
    nodes: &[SpatialNode],
    raw_sid: u16,
    clip_ancestors: bool,
    cache: &mut SpatialCache,
) -> ResolvedSpatial {
    if let Some((cached_sid, resolved)) = *cache
        && cached_sid == raw_sid
    {
        return resolved;
    }
    let resolved = resolve_spatial(nodes, raw_sid, clip_ancestors);
    *cache = Some((raw_sid, resolved));
    resolved
}

#[inline]
fn clip_local_rect(mut r: [f32; 4], c: [f32; 4]) -> LocalInstBounds {
    if c != NO_CLIP {
        let x0_local = c[0].abs() < INSTANCE_OPEN_CLIP_EDGE;
        let y0_local = c[1].abs() < INSTANCE_OPEN_CLIP_EDGE;
        let x1_local = c[2].abs() < INSTANCE_OPEN_CLIP_EDGE;
        let y1_local = c[3].abs() < INSTANCE_OPEN_CLIP_EDGE;
        if (x0_local && x1_local && c[2] <= c[0]) || (y0_local && y1_local && c[3] <= c[1]) {
            return LocalInstBounds::Empty;
        }
        if x0_local {
            r[0] = r[0].max(c[0] - 1.0);
        }
        if y0_local {
            r[1] = r[1].max(c[1] - 1.0);
        }
        if x1_local {
            r[2] = r[2].min(c[2] + 1.0);
        }
        if y1_local {
            r[3] = r[3].min(c[3] + 1.0);
        }
        if r[2] <= r[0] || r[3] <= r[1] {
            return LocalInstBounds::Empty;
        }
    }
    LocalInstBounds::Rect(r)
}

fn local_inst_bounds(inst: &Instance) -> LocalInstBounds {
    let Some(kind) = inst.kind() else {
        return LocalInstBounds::Unbounded;
    };
    #[cfg(not(any(feature = "uber-shaders", test)))]
    if kind == Kind::Shadow {
        if !rect_within_safe_local(inst.rect) {
            return LocalInstBounds::Unbounded;
        }
        let lowered = crate::draw::flat_shadows::lower_shadow_to_rect(inst);
        return local_inst_bounds(&lowered);
    }
    match kind {
        Kind::Effect | Kind::BackdropBlur => {
            if !rect_within_safe_local(inst.rect) || !rect_shader_finite(inst.clip) {
                return LocalInstBounds::Unbounded;
            }
            let Some((x0, y0, x1, y1)) = inst.damage_quad_bounds() else {
                return LocalInstBounds::Empty;
            };
            let raw = [x0, y0, x1, y1];
            if !rect_within_safe_local(raw) {
                return LocalInstBounds::Unbounded;
            }
            if x1 <= x0 || y1 <= y0 {
                return LocalInstBounds::Empty;
            }
            return clip_local_rect(raw, inst.clip);
        }
        Kind::Layer | Kind::LayerEnd => return LocalInstBounds::Unbounded,
        Kind::Rect
        | Kind::Shadow
        | Kind::Glyph
        | Kind::Inset
        | Kind::Gradient
        | Kind::Segment
        | Kind::Triangle
        | Kind::Image
        | Kind::Dashed
        | Kind::Radial => {}
    }
    if !rect_within_safe_local(inst.rect) || !rect_shader_finite(inst.clip) {
        return LocalInstBounds::Unbounded;
    }
    let rotated_glyph = kind == Kind::Glyph && inst.params[0] != 0.0;
    if rotated_glyph
        && (!shader_f32_finite(inst.params[0]) || inst.rect[2] < 0.0 || inst.rect[3] < 0.0)
    {
        return LocalInstBounds::Unbounded;
    }
    let Some([mut x0, mut y0, mut x1, mut y1]) = inst.quad_bounds() else {
        return LocalInstBounds::Unbounded;
    };
    if !rect_within_safe_local([x0, y0, x1, y1]) {
        return LocalInstBounds::Unbounded;
    }
    if x1 <= x0 || y1 <= y0 {
        // `rect_fast.wgsl` translates by `SpatialNode::offset` before forming `lo + size`, so a
        // `Kind::Rect` whose `f32` sum collapsed in local space (or via a band clamp) can recover
        // a non-empty quad after translation. Fail closed unless the `f64` extent is non-positive.
        if kind == Kind::Rect {
            if inst.uv[2].is_nan() || inst.uv[2] < 0.0 || !inst.params[2].is_finite() {
                return LocalInstBounds::Unbounded;
            }
            let grow = 1.0 + f64::from(inst.params[2]) * 2.0;
            if f64::from(inst.rect[2]) + 2.0 * grow > 0.0
                && f64::from(inst.rect[3]) + 2.0 * grow > 0.0
            {
                return LocalInstBounds::Unbounded;
            }
        }
        // `glyph_compact*_unfaded.wgsl` also translates `rect.xy + offset` before adding `rect.zw`.
        if kind == Kind::Glyph && inst.rect[2] > 0.0 && inst.rect[3] > 0.0 {
            return LocalInstBounds::Unbounded;
        }
        return LocalInstBounds::Empty;
    }
    if rotated_glyph {
        // Match `Instance::pixel_bounds`'s 1 px CPU/GPU trig rounding margin.
        x0 -= 1.0;
        y0 -= 1.0;
        x1 += 1.0;
        y1 += 1.0;
        if !rect_within_safe_local([x0, y0, x1, y1]) {
            return LocalInstBounds::Unbounded;
        }
    }
    clip_local_rect([x0, y0, x1, y1], inst.clip)
}

fn project_local_to_screen(
    local: LocalInstBounds,
    sid: u16,
    nodes: &[SpatialNode],
    clip_ancestors: bool,
    cache: &mut SpatialCache,
) -> ScreenBounds {
    let rect = match local {
        LocalInstBounds::Empty => return ScreenBounds::Empty,
        LocalInstBounds::Unbounded => return ScreenBounds::Unbounded,
        LocalInstBounds::Rect(r) => r,
    };
    let (offset, clip) = match resolve_spatial_cached(nodes, sid, clip_ancestors, cache) {
        ResolvedSpatial::Empty => return ScreenBounds::Empty,
        ResolvedSpatial::Unbounded => return ScreenBounds::Unbounded,
        ResolvedSpatial::Active { offset, clip } => (offset, clip),
    };
    let (lx0, ly0, lx1, ly1) = (
        f64::from(rect[0]),
        f64::from(rect[1]),
        f64::from(rect[2]),
        f64::from(rect[3]),
    );
    let (ox, oy) = (offset[0], offset[1]);
    let mx = 1.0 + lx0.abs().max(lx1.abs()).max(ox.abs()) * F32_ROUND_REL;
    let my = 1.0 + ly0.abs().max(ly1.abs()).max(oy.abs()) * F32_ROUND_REL;
    let mut wx0 = lx0 + ox - mx;
    let mut wy0 = ly0 + oy - my;
    let mut wx1 = lx1 + ox + mx;
    let mut wy1 = ly1 + oy + my;
    if !wx0.is_finite() || !wy0.is_finite() || !wx1.is_finite() || !wy1.is_finite() {
        return ScreenBounds::Unbounded;
    }
    if let Some(c) = clip {
        wx0 = wx0.max(c[0]);
        wy0 = wy0.max(c[1]);
        wx1 = wx1.min(c[2]);
        wy1 = wy1.min(c[3]);
    }
    if !(wx1 > wx0 && wy1 > wy0) {
        return ScreenBounds::Empty;
    }
    ScreenBounds::Rect([wx0, wy0, wx1, wy1])
}

#[inline]
fn union_screen_bounds(a: ScreenBounds, b: ScreenBounds) -> ScreenBounds {
    match (a, b) {
        (ScreenBounds::Unbounded, _) | (_, ScreenBounds::Unbounded) => ScreenBounds::Unbounded,
        (ScreenBounds::Empty, x) | (x, ScreenBounds::Empty) => x,
        (ScreenBounds::Rect(a), ScreenBounds::Rect(b)) => ScreenBounds::Rect([
            a[0].min(b[0]),
            a[1].min(b[1]),
            a[2].max(b[2]),
            a[3].max(b[3]),
        ]),
    }
}

#[inline]
fn clamp_screen_to_i32(sb: ScreenBounds, w: i32, h: i32) -> [i32; 4] {
    if w <= 0 || h <= 0 {
        return [0; 4];
    }
    match sb {
        ScreenBounds::Empty => [0; 4],
        ScreenBounds::Unbounded => [0, 0, w, h],
        ScreenBounds::Rect([x0, y0, x1, y1]) => {
            let (wf, hf) = (f64::from(w), f64::from(h));
            let ix0 = x0.floor().clamp(0.0, wf) as i32;
            let iy0 = y0.floor().clamp(0.0, hf) as i32;
            let ix1 = x1.ceil().clamp(0.0, wf) as i32;
            let iy1 = y1.ceil().clamp(0.0, hf) as i32;
            if !(ix1 > ix0 && iy1 > iy0) {
                [0; 4]
            } else {
                [ix0, iy0, ix1, iy1]
            }
        }
    }
}

#[inline]
fn screen_to_unclamped_layer_edges(sb: ScreenBounds) -> Result<Option<[f32; 4]>, ()> {
    match sb {
        ScreenBounds::Empty => Ok(None),
        ScreenBounds::Unbounded => Err(()),
        ScreenBounds::Rect([x0, y0, x1, y1]) => {
            let fx0 = x0.floor();
            let fy0 = y0.floor();
            let fx1 = x1.ceil();
            let fy1 = y1.ceil();
            if !fx0.is_finite()
                || !fy0.is_finite()
                || !fx1.is_finite()
                || !fy1.is_finite()
                || fx0.abs() > MAX_EXACT_LAYER_EDGE
                || fy0.abs() > MAX_EXACT_LAYER_EDGE
                || fx1.abs() > MAX_EXACT_LAYER_EDGE
                || fy1.abs() > MAX_EXACT_LAYER_EDGE
            {
                return Err(());
            }
            Ok(Some([fx0 as f32, fy0 as f32, fx1 as f32, fy1 as f32]))
        }
    }
}

fn eval_non_layer_screen_bounds(
    inst: &Instance,
    inherited_sid: u16,
    nodes: &[SpatialNode],
    clip_ancestors: bool,
    cache: &mut SpatialCache,
) -> ScreenBounds {
    let own_sid = inst.spatial_id();
    // `Kind::Effect` and `Kind::BackdropBlur` are not drawn through `base_vs`; fail closed
    // whenever tagged with (or inheriting) a non-zero spatial slot.
    if matches!(inst.kind(), Some(Kind::Effect | Kind::BackdropBlur))
        && (own_sid != 0 || inherited_sid != 0)
    {
        return ScreenBounds::Unbounded;
    }
    let local = local_inst_bounds(inst);
    let own = project_local_to_screen(local, own_sid, nodes, clip_ancestors, cache);
    // When layer flattening runs (`upload/flat_layers.rs`), untagged children (`own_sid == 0`)
    // inherit the enclosing `Kind::Layer`'s `spatial_id`; when FX hooks run, they stay at `0`.
    // Unioning both keeps culling sound in either mode.
    if own_sid == 0 && inherited_sid != 0 {
        union_screen_bounds(
            own,
            project_local_to_screen(local, inherited_sid, nodes, clip_ancestors, cache),
        )
    } else {
        own
    }
}

/// Device-pixel bounds `[x0, y0, x1, y1)` for a non-layer instance evaluated under `nodes`.
/// Fails closed to `[0, 0, w, h]` on non-finite, oversized (`> 2^22`), or precision-collapsed inputs.
#[inline]
pub(super) fn spatial_unit_bounds(
    inst: &Instance,
    w: i32,
    h: i32,
    nodes: &[SpatialNode],
    clip_ancestors: bool,
    cache: &mut SpatialCache,
) -> [i32; 4] {
    clamp_screen_to_i32(eval_non_layer_screen_bounds(inst, 0, nodes, clip_ancestors, cache), w, h)
}

/// Returns `(viewport_clamped, unclamped_layer_edges)` for a non-layer child inside a collapsed
/// `Kind::Layer` scope with effective `inherited_sid`.
#[inline]
pub(super) fn spatial_layer_bounds_pair(
    inst: &Instance,
    inherited_sid: u16,
    w: i32,
    h: i32,
    nodes: &[SpatialNode],
    clip_ancestors: bool,
    cache: &mut SpatialCache,
) -> ([i32; 4], Result<Option<[f32; 4]>, ()>) {
    let sb = eval_non_layer_screen_bounds(inst, inherited_sid, nodes, clip_ancestors, cache);
    (clamp_screen_to_i32(sb, w, h), screen_to_unclamped_layer_edges(sb))
}

/// Projects a `Kind::Layer` marker's own rect through `spatial_id` so collapsed tagged layers
/// remain conservative even when flattened or composited.
#[inline]
pub(super) fn spatial_layer_marker_bounds(
    inst: &Instance,
    spatial_id: u16,
    w: i32,
    h: i32,
    nodes: &[SpatialNode],
    clip_ancestors: bool,
    cache: &mut SpatialCache,
) -> ([i32; 4], Result<Option<[f32; 4]>, ()>) {
    if !rect_within_safe_local(inst.rect) || !rect_shader_finite(inst.clip) {
        return (clamp_screen_to_i32(ScreenBounds::Unbounded, w, h), Err(()));
    }
    if inst.rect[2] <= 0.0 || inst.rect[3] <= 0.0 {
        return ([0; 4], Ok(None));
    }
    let raw = [
        inst.rect[0] - 1.0,
        inst.rect[1] - 1.0,
        inst.rect[0] + inst.rect[2] + 1.0,
        inst.rect[1] + inst.rect[3] + 1.0,
    ];
    let local = if rect_within_safe_local(raw) {
        clip_local_rect(raw, inst.clip)
    } else {
        LocalInstBounds::Unbounded
    };
    let sb = project_local_to_screen(local, spatial_id, nodes, clip_ancestors, cache);
    (clamp_screen_to_i32(sb, w, h), screen_to_unclamped_layer_edges(sb))
}

#[cfg(test)]
#[path = "spatial_tests.rs"]
mod tests;
