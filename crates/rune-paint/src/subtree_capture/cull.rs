//! Tile-frustum instance and layer-scope culling for [`SubtreeCapture::shifted_tile`].

#![forbid(unsafe_code)]

use super::{LAYER_SHADER_PARAM, SubtreeCapture};
use crate::{
    BackdropFilterDraw, EffectBackdropDraw, Instance, Kind, LAYER_DROP_SHADOW_PARAM,
    LAYER_FADE_STOPS_PARAM, LAYER_MASK_PARAM, LAYER_MOTION_BLUR_PARAM,
    LAYER_SCROLL_FADE_BLUR_PARAM, LayerScrollFadeBlurDraw, NO_CLIP, ScrollFadeExemptRange,
    layer_blur_sigma, rects_overlap, shader_consts, unpack_kind_spatial,
};

/// Extra conservative device-pixel padding added around `Instance::damage_quad_bounds` and finite,
/// closed clip edges. Matches `rune-render-fx`'s tiled-layer culler (`1.0 px`) to absorb
/// float-order differences in `base_vs` and the `0.5 px` clip anti-aliasing ramp.
const TILE_CULL_PAD: f32 = 1.0;

/// Clip edges at or past this magnitude are open (`NO_CLIP`) and never move during translation
/// (`place.rs`), so they do not bound culling when a tile sits at large coordinates.
const OPEN_EDGE: f32 = NO_CLIP[2];

/// Maximum `u32` coordinate exactly representable in `f32` (`2^24`). Past this bound, `-(x as f32)`
/// rounds away low bits, so `shifted_tile` fails closed to an unculled shift.
const MAX_EXACT_F32_U32: u32 = 1 << 24;

/// Sentinel placed in `Instance::params[3]` on a `Kind::Layer` marker carrying `El::cache`.
const LAYER_CACHE_PARAM: f32 = 1.0;

const _: () = {
    assert!(-NO_CLIP[0] == OPEN_EDGE);
    assert!(-NO_CLIP[1] == OPEN_EDGE);
    assert!(NO_CLIP[3] == OPEN_EDGE);
};

#[derive(Clone, Copy)]
enum ScopeMode {
    /// Active region `[x0, y0, x1, y1]` in original capture coordinates (finite, non-empty) whose
    /// pixels can influence the output tile through enclosing layers.
    Cull([f32; 4]),
    /// Fail-closed: preserve every instance inside the enclosing layer scope.
    KeepAll,
}

#[derive(Clone, Copy)]
struct ScopeFrame {
    mode: ScopeMode,
    open_out_idx: usize,
    can_elide_empty: bool,
}

enum LayerDecision {
    Skip,
    Enter {
        mode: ScopeMode,
        can_elide_empty: bool,
    },
}

#[derive(Clone, Copy)]
struct SidecarOrder {
    masks_sorted: bool,
    motion_blurs_sorted: bool,
    scroll_fade_blurs_sorted: bool,
    drop_shadows_sorted: bool,
}

struct CullOut {
    instances: Vec<Instance>,
    kept_old: Vec<u32>,
    init_cap: usize,
    track_old: bool,
    dx: f32,
    dy: f32,
    shifted: bool,
}

impl CullOut {
    #[inline]
    fn push(&mut self, old_idx: usize, mut inst: Instance) {
        if self.instances.capacity() == 0 {
            self.instances.reserve(self.init_cap);
            if self.track_old {
                self.kept_old.reserve(self.init_cap);
            }
        }
        if self.shifted {
            inst.translate(self.dx, self.dy);
        }
        self.instances.push(inst);
        if self.track_old {
            self.kept_old.push(old_idx as u32);
        }
    }

    #[inline]
    fn truncate(&mut self, len: usize) {
        self.instances.truncate(len);
        if self.track_old {
            self.kept_old.truncate(len);
        }
    }
}

#[inline(always)]
fn all_finite_4(v: [f32; 4]) -> bool {
    v[0].is_finite() && v[1].is_finite() && v[2].is_finite() && v[3].is_finite()
}

/// Intersects finite `rect` with each finite, closed (`|edge| < OPEN_EDGE`) edge of `clip`, padded
/// outward by [`TILE_CULL_PAD`]. Returns `None` when the intersection is empty.
#[inline]
fn intersect_clip_padded(rect: [f32; 4], clip: [f32; 4]) -> Option<[f32; 4]> {
    if clip == NO_CLIP {
        return Some(rect);
    }
    let [mut x0, mut y0, mut x1, mut y1] = rect;
    if clip[0].is_finite() && clip[0].abs() < OPEN_EDGE {
        x0 = x0.max(clip[0] - TILE_CULL_PAD);
    }
    if clip[1].is_finite() && clip[1].abs() < OPEN_EDGE {
        y0 = y0.max(clip[1] - TILE_CULL_PAD);
    }
    if clip[2].is_finite() && clip[2].abs() < OPEN_EDGE {
        x1 = x1.min(clip[2] + TILE_CULL_PAD);
    }
    if clip[3].is_finite() && clip[3].abs() < OPEN_EDGE {
        y1 = y1.min(clip[3] + TILE_CULL_PAD);
    }
    (x1 > x0 && y1 > y0).then_some([x0, y0, x1, y1])
}

#[inline]
fn find_layer_draw<T>(
    draws: &[T],
    sorted: bool,
    layer_instance: u32,
    key: fn(&T) -> u32,
) -> Option<&T> {
    if sorted {
        draws
            .binary_search_by_key(&layer_instance, key)
            .ok()
            .map(|idx| &draws[idx])
    } else {
        draws.iter().find(|draw| key(draw) == layer_instance)
    }
}

/// Proportional initial capacity for the culled instance buffer, bounded so tiled captures do not
/// over-allocate `capture.instances.len()` entries per tile while avoiding repeated early growth.
#[inline]
fn estimate_tile_capacity(len: usize, cap_size: (u32, u32), tile_size: (u32, u32)) -> usize {
    if len == 0 {
        return 0;
    }
    let cap_area = u128::from(cap_size.0) * u128::from(cap_size.1);
    if cap_area == 0 {
        return len.min(64);
    }
    let tile_area = u128::from(tile_size.0) * u128::from(tile_size.1);
    let est = ((len as u128) * tile_area) / cap_area;
    let est = usize::try_from(est).unwrap_or(len);
    est.clamp(16.min(len), 4096.min(len))
}

#[inline]
fn empty_tile<S: Clone>(
    capture: &SubtreeCapture<S>,
    width: u32,
    height: u32,
) -> SubtreeCapture<S> {
    SubtreeCapture {
        instances: Vec::new(),
        size: (width, height),
        srgb_blend: capture.srgb_blend,
        fade_stops: capture.fade_stops,
        font_smoothing: capture.font_smoothing.clone(),
        has_surfaces: capture.has_surfaces,
        element_shaders: Vec::new(),
        layer_masks: Vec::new(),
        layer_motion_blurs: Vec::new(),
        layer_scroll_fade_blurs: Vec::new(),
        layer_drop_shadows: Vec::new(),
        backdrop_filters: Vec::new(),
        effect_backdrops: Vec::new(),
    }
}

#[cold]
#[inline(never)]
fn shifted_tile_unculled<S: Clone>(
    capture: &SubtreeCapture<S>,
    x: u32,
    y: u32,
    width: u32,
    height: u32,
) -> SubtreeCapture<S> {
    let mut out = capture.clone();
    out.size = (width, height);
    if x == 0 && y == 0 {
        return out;
    }
    let (dx, dy) = (-(x as f32), -(y as f32));
    for inst in &mut out.instances {
        inst.translate(dx, dy);
    }
    macro_rules! shift_draws {
        ($draws:expr) => {
            for d in &mut $draws {
                d.translate(dx, dy);
                if let Some(inst) = out.instances.get_mut(d.layer_instance as usize) {
                    inst.uv = crate::pack_u64_f32(d.state_hash);
                }
            }
        };
    }
    shift_draws!(out.element_shaders);
    shift_draws!(out.layer_masks);
    shift_draws!(out.layer_motion_blurs);
    shift_draws!(out.layer_scroll_fade_blurs);
    shift_draws!(out.layer_drop_shadows);
    for d in &mut out.effect_backdrops {
        d.translate(dx, dy);
    }
    out
}

/// Returns conservative `[left, top, right, bottom]` input-sampling expansion pads (device pixels)
/// for a non-cached, non-shader, unblurred, untransformed, normal-blend `Kind::Layer`, or `None`
/// when the layer must fail closed (`ScopeMode::KeepAll`).
fn layer_filter_pads<S>(
    capture: &SubtreeCapture<S>,
    order: SidecarOrder,
    layer_idx: u32,
    inst: &Instance,
    p3: f32,
) -> Option<[f32; 4]> {
    let base = if inst.layer_filter().is_linear() { 0.0 } else { 1.0 };
    let [mut pl, mut pt, mut pr, mut pb] = [base; 4];
    if p3 == 0.0 || p3 == LAYER_FADE_STOPS_PARAM {
        return Some([pl, pt, pr, pb]);
    }
    if p3 == LAYER_MASK_PARAM {
        let draw = find_layer_draw(&capture.layer_masks, order.masks_sorted, layer_idx, |d| {
            d.layer_instance
        })?;
        return (all_finite_4(draw.box_rect) && draw.angle.is_finite())
            .then_some([pl, pt, pr, pb]);
    }
    if p3 == LAYER_MOTION_BLUR_PARAM {
        let draw = find_layer_draw(
            &capture.layer_motion_blurs,
            order.motion_blurs_sorted,
            layer_idx,
            |d| d.layer_instance,
        )?;
        if !draw.reach_px[0].is_finite()
            || !draw.reach_px[1].is_finite()
            || draw.reach_px[0] < 0.0
            || draw.reach_px[1] < 0.0
            || !draw.max_radius.is_finite()
            || draw.max_radius < 0.0
            || !all_finite_4(draw.linear)
        {
            return None;
        }
        let (rx, ry) = if draw.linear == [0.0; 4] {
            (draw.reach_px[0], draw.reach_px[1])
        } else {
            let half = draw.max_radius * 0.5;
            (draw.reach_px[0].max(half), draw.reach_px[1].max(half))
        };
        let px = if rx > 0.0 { rx.ceil() + 1.0 } else { 0.0 };
        let py = if ry > 0.0 { ry.ceil() + 1.0 } else { 0.0 };
        pl += px;
        pt += py;
        pr += px;
        pb += py;
        return Some([pl, pt, pr, pb]);
    }
    if p3 == LAYER_SCROLL_FADE_BLUR_PARAM {
        let draw = find_layer_draw(
            &capture.layer_scroll_fade_blurs,
            order.scroll_fade_blurs_sorted,
            layer_idx,
            |d| d.layer_instance,
        )?;
        let mut max_sigma = 0.0_f32;
        for edge in draw.edges {
            if !edge.strip_width_px.is_finite() || !edge.sigma_edge_px.is_finite() {
                return None;
            }
            if edge.is_active() {
                max_sigma = max_sigma.max(edge.sigma_edge_px);
            }
        }
        let pad = if max_sigma > 0.0 {
            (3.0 * max_sigma).ceil() + 2.0
        } else {
            0.0
        };
        pl += pad;
        pt += pad;
        pr += pad;
        pb += pad;
        return Some([pl, pt, pr, pb]);
    }
    if p3 == LAYER_DROP_SHADOW_PARAM {
        let draw = find_layer_draw(
            &capture.layer_drop_shadows,
            order.drop_shadows_sorted,
            layer_idx,
            |d| d.layer_instance,
        )?;
        // Blurred drop shadows build a reduced-resolution grid (`blur_dimensions(content_size,
        // sigma)`) from tight child bounds (`drop_shadow/gpu.rs`), so retain all children intact.
        // Sharp-only entries (`sigma_px == 0.0`) sample full-resolution texels directly.
        if !all_finite_4(draw.reach_px)
            || draw.reach_px.iter().any(|&v| v < 0.0)
            || draw
                .entries()
                .iter()
                .any(|e| !e.sigma_px.is_finite() || e.sigma_px > 0.0)
        {
            return None;
        }
        // An output shadow shifted by `+offset` samples source pixels at `x - offset`, so left/top
        // output edges pull from right/bottom reach and vice versa (matching `layers/scan.rs`).
        let [dsl, dst, dsr, dsb] = draw.reach_px;
        pl += dsr.ceil();
        pt += dsb.ceil();
        pr += dsl.ceil();
        pb += dst.ceil();
        return Some([pl, pt, pr, pb]);
    }
    None
}

fn enter_layer<S>(
    capture: &SubtreeCapture<S>,
    order: SidecarOrder,
    old_idx: usize,
    inst: &Instance,
    spatial_id: u16,
    parent_mode: ScopeMode,
    has_parent: bool,
) -> LayerDecision {
    let keep_all = LayerDecision::Enter {
        mode: ScopeMode::KeepAll,
        can_elide_empty: false,
    };
    let ScopeMode::Cull(parent_rect) = parent_mode else {
        return keep_all;
    };
    let r = inst.rect;
    if spatial_id != 0
        || inst.clip.iter().any(|v| v.is_nan())
        || !all_finite_4(r)
        || r[2] < 0.0
        || r[3] < 0.0
    {
        return keep_all;
    }
    let p3 = inst.params[3];
    let blend_mode = inst.layer_blend_mode();
    let blur_sigma = layer_blur_sigma(inst.params[2]);
    // In `layers/scan.rs`, own filter support expands `raw_vis` before clamping to
    // `[-support, viewport + support]`; inside a parent, a non-normal `BlendMode` child whose
    // `raw_vis` stays non-empty forces parent isolation (`scopes_blend` in `plan/decide.rs`).
    if has_parent
        && !blend_mode.is_normal()
        && (!inst.params[2].is_finite()
            || blur_sigma > 0.0
            || p3 == LAYER_MOTION_BLUR_PARAM
            || p3 == LAYER_DROP_SHADOW_PARAM)
    {
        return keep_all;
    }
    // `Instance::clip` applies after layer filtering and transforms, so a disjoint clip guarantees
    // zero output contribution into `parent_rect`. Plain layers do not cull on `inst.rect` because
    // children may overflow their content-bound hint (`Instance::begin_layer`).
    let Some(eff) = intersect_clip_padded(parent_rect, inst.clip) else {
        return LayerDecision::Skip;
    };
    let turn = inst.layer_transform();
    if p3 == LAYER_CACHE_PARAM {
        // Cached layers fix `edges` to `inst.rect` (`layers/scan.rs`). Skip when disjoint, but once
        // retained keep every child so no tile can populate a half-drawn retained cache target.
        if turn.is_none() && inst.params[2].is_finite() {
            let blur_pad = (3.0 * blur_sigma).ceil();
            let pad = shader_consts::GROW_FLAT + TILE_CULL_PAD + blur_pad;
            let bounds = [r[0] - pad, r[1] - pad, r[0] + r[2] + pad, r[1] + r[3] + pad];
            if all_finite_4(bounds) && !rects_overlap(bounds, eff) {
                return LayerDecision::Skip;
            }
        }
        return keep_all;
    }
    // Gaussian blur derives a reduced-resolution grid (`scale = size / reduced`) from tight child
    // bounds (`layer_blur.rs`, `blur_atlas/pipelines.rs`), and any non-normal `BlendMode` layer
    // forces parent isolation (`plan/decide.rs`), so retain both scope and children once visible.
    if p3 == LAYER_SHADER_PARAM
        || turn.is_some()
        || inst.layer_mips()
        || !blend_mode.is_normal()
        || !inst.params[2].is_finite()
        || blur_sigma > 0.0
    {
        return keep_all;
    }
    let Some([pl, pt, pr, pb]) = layer_filter_pads(capture, order, old_idx as u32, inst, p3) else {
        return keep_all;
    };
    let expanded = [
        (eff[0] - pl).floor(),
        (eff[1] - pt).floor(),
        (eff[2] + pr).ceil(),
        (eff[3] + pb).ceil(),
    ];
    if !all_finite_4(expanded) {
        return keep_all;
    }
    LayerDecision::Enter {
        mode: ScopeMode::Cull(expanded),
        can_elide_empty: true,
    }
}

/// Returns `true` when non-scope instance `inst` may contribute to `cull_rect` (or must fail
/// closed). Caller guarantees `kind` is neither `Some(Kind::Layer)` nor `Some(Kind::LayerEnd)`.
#[inline]
fn should_keep_instance(
    inst: &Instance,
    kind: Option<Kind>,
    spatial_id: u16,
    cull_rect: [f32; 4],
) -> bool {
    if spatial_id != 0 {
        return true;
    }
    match kind {
        None | Some(Kind::Effect | Kind::BackdropBlur | Kind::Layer | Kind::LayerEnd) => {
            return true;
        }
        Some(Kind::Glyph) if inst.params[0] != 0.0 => return true,
        _ => {}
    }
    let r = inst.rect;
    if !all_finite_4(r) || r[2] < 0.0 || r[3] < 0.0 || inst.clip.iter().any(|v| v.is_nan()) {
        return true;
    }
    let Some((x0, y0, x1, y1)) = inst.damage_quad_bounds() else {
        return true;
    };
    if !(x0.is_finite() && y0.is_finite() && x1.is_finite() && y1.is_finite())
        || x1 < x0
        || y1 < y0
    {
        return true;
    }
    let padded = [
        x0 - TILE_CULL_PAD,
        y0 - TILE_CULL_PAD,
        x1 + TILE_CULL_PAD,
        y1 + TILE_CULL_PAD,
    ];
    if !all_finite_4(padded) {
        return true;
    }
    let Some(clipped) = intersect_clip_padded(padded, inst.clip) else {
        return false;
    };
    rects_overlap(clipped, cull_rect)
}

fn remap_scroll_fade_blurs(
    src: &[LayerScrollFadeBlurDraw],
    kept_old: &[u32],
    out_instances: &mut [Instance],
    dx: f32,
    dy: f32,
    shifted: bool,
) -> Vec<LayerScrollFadeBlurDraw> {
    let mut dst = Vec::new();
    for draw in src {
        let Ok(pos) = kept_old.binary_search(&draw.layer_instance) else {
            continue;
        };
        let mut item = draw.clone();
        item.layer_instance = pos as u32;
        let mut ranges_changed = false;
        if !item.exempt_ranges.is_empty() {
            let mut remapped = Vec::with_capacity(item.exempt_ranges.len());
            for ex in &item.exempt_ranges {
                if ex.start >= ex.end {
                    ranges_changed = true;
                    continue;
                }
                let start = kept_old.partition_point(|&old| old < ex.start) as u32;
                let end = kept_old.partition_point(|&old| old < ex.end) as u32;
                if start < end {
                    if start != ex.start || end != ex.end {
                        ranges_changed = true;
                    }
                    remapped.push(ScrollFadeExemptRange {
                        start,
                        end,
                        edge_mask: ex.edge_mask,
                    });
                } else {
                    ranges_changed = true;
                }
            }
            item.exempt_ranges = remapped;
        }
        if shifted {
            // `LayerScrollFadeBlurDraw::translate` also refreshes `state_hash`.
            item.translate(dx, dy);
            out_instances[pos].uv = crate::pack_u64_f32(item.state_hash);
        } else if ranges_changed {
            item.refresh_hash();
            out_instances[pos].uv = crate::pack_u64_f32(item.state_hash);
        }
        dst.push(item);
    }
    dst
}

fn remap_backdrop_filters(src: &[BackdropFilterDraw], kept_old: &[u32]) -> Vec<BackdropFilterDraw> {
    let mut dst = Vec::new();
    for draw in src {
        if let Ok(pos) = kept_old.binary_search(&draw.instance) {
            let mut item = *draw;
            item.instance = pos as u32;
            dst.push(item);
        }
    }
    dst
}

fn remap_effect_backdrops(
    src: &[EffectBackdropDraw],
    kept_old: &[u32],
    dx: f32,
    dy: f32,
    shifted: bool,
) -> Vec<EffectBackdropDraw> {
    let mut dst = Vec::new();
    for draw in src {
        if let Ok(pos) = kept_old.binary_search(&draw.at) {
            let mut item = *draw;
            item.at = pos as u32;
            if shifted {
                item.translate(dx, dy);
            }
            dst.push(item);
        }
    }
    dst
}

pub(super) fn shifted_tile<S: Clone>(
    capture: &SubtreeCapture<S>,
    x: u32,
    y: u32,
    width: u32,
    height: u32,
) -> SubtreeCapture<S> {
    if x == 0
        && y == 0
        && capture.size.0 > 0
        && capture.size.1 > 0
        && width >= capture.size.0
        && height >= capture.size.1
    {
        let mut out = capture.clone();
        out.size = (width, height);
        return out;
    }
    if width == 0 || height == 0 || capture.instances.is_empty() {
        return empty_tile(capture, width, height);
    }
    let Some(x_end) = x.checked_add(width) else {
        return shifted_tile_unculled(capture, x, y, width, height);
    };
    let Some(y_end) = y.checked_add(height) else {
        return shifted_tile_unculled(capture, x, y, width, height);
    };
    if x_end > MAX_EXACT_F32_U32
        || y_end > MAX_EXACT_F32_U32
        || u32::try_from(capture.instances.len()).is_err()
    {
        return shifted_tile_unculled(capture, x, y, width, height);
    }

    let has_sidecars = !(capture.element_shaders.is_empty()
        && capture.layer_masks.is_empty()
        && capture.layer_motion_blurs.is_empty()
        && capture.layer_scroll_fade_blurs.is_empty()
        && capture.layer_drop_shadows.is_empty()
        && capture.backdrop_filters.is_empty()
        && capture.effect_backdrops.is_empty());
    let order = SidecarOrder {
        masks_sorted: capture.layer_masks.is_sorted_by_key(|d| d.layer_instance),
        motion_blurs_sorted: capture
            .layer_motion_blurs
            .is_sorted_by_key(|d| d.layer_instance),
        scroll_fade_blurs_sorted: capture
            .layer_scroll_fade_blurs
            .is_sorted_by_key(|d| d.layer_instance),
        drop_shadows_sorted: capture
            .layer_drop_shadows
            .is_sorted_by_key(|d| d.layer_instance),
    };

    let root_mode = ScopeMode::Cull([x as f32, y as f32, x_end as f32, y_end as f32]);
    let shifted = x != 0 || y != 0;
    let (dx, dy) = if shifted {
        (-(x as f32), -(y as f32))
    } else {
        (0.0, 0.0)
    };
    let mut out = CullOut {
        instances: Vec::new(),
        kept_old: Vec::new(),
        init_cap: estimate_tile_capacity(capture.instances.len(), capture.size, (width, height)),
        track_old: has_sidecars,
        dx,
        dy,
        shifted,
    };
    let mut stack: Vec<ScopeFrame> = Vec::new();
    let mut skip_depth = 0usize;

    for (old_idx, inst) in capture.instances.iter().enumerate() {
        let (kind, spatial_id) = unpack_kind_spatial(inst.params[1]);
        if skip_depth > 0 {
            match kind {
                Some(Kind::Layer) => skip_depth += 1,
                Some(Kind::LayerEnd) => skip_depth -= 1,
                _ => {}
            }
            continue;
        }
        match kind {
            Some(Kind::Layer) => {
                let parent_mode = stack.last().map_or(root_mode, |frame| frame.mode);
                match enter_layer(
                    capture,
                    order,
                    old_idx,
                    inst,
                    spatial_id,
                    parent_mode,
                    !stack.is_empty(),
                ) {
                    LayerDecision::Skip => {
                        skip_depth = 1;
                    }
                    LayerDecision::Enter {
                        mode,
                        can_elide_empty,
                    } => {
                        let open_out_idx = out.instances.len();
                        out.push(old_idx, *inst);
                        stack.push(ScopeFrame {
                            mode,
                            open_out_idx,
                            can_elide_empty,
                        });
                    }
                }
            }
            Some(Kind::LayerEnd) => {
                if let Some(frame) = stack.pop() {
                    if frame.can_elide_empty && out.instances.len() == frame.open_out_idx + 1 {
                        out.truncate(frame.open_out_idx);
                    } else {
                        out.push(old_idx, *inst);
                    }
                } else {
                    // Stray end marker closes nothing; preserve it conservatively.
                    out.push(old_idx, *inst);
                }
            }
            _ => {
                let active_mode = stack.last().map_or(root_mode, |frame| frame.mode);
                let keep = match active_mode {
                    ScopeMode::KeepAll => true,
                    ScopeMode::Cull(cull_rect) => {
                        should_keep_instance(inst, kind, spatial_id, cull_rect)
                    }
                };
                if keep {
                    out.push(old_idx, *inst);
                }
            }
        }
    }

    if skip_depth > 0 {
        return shifted_tile_unculled(capture, x, y, width, height);
    }

    let (
        element_shaders,
        layer_masks,
        layer_motion_blurs,
        layer_scroll_fade_blurs,
        layer_drop_shadows,
        backdrop_filters,
        effect_backdrops,
    ) = if has_sidecars {
        macro_rules! remap_layer_draws {
            ($draws:expr) => {{
                let mut dst = Vec::new();
                for draw in $draws {
                    let Ok(pos) = out.kept_old.binary_search(&draw.layer_instance) else {
                        continue;
                    };
                    let mut item = draw.clone();
                    item.layer_instance = pos as u32;
                    if shifted {
                        item.translate(dx, dy);
                        out.instances[pos].uv = crate::pack_u64_f32(item.state_hash);
                    }
                    dst.push(item);
                }
                dst
            }};
        }
        (
            remap_layer_draws!(&capture.element_shaders),
            remap_layer_draws!(&capture.layer_masks),
            remap_layer_draws!(&capture.layer_motion_blurs),
            remap_scroll_fade_blurs(
                &capture.layer_scroll_fade_blurs,
                &out.kept_old,
                &mut out.instances,
                dx,
                dy,
                shifted,
            ),
            remap_layer_draws!(&capture.layer_drop_shadows),
            remap_backdrop_filters(&capture.backdrop_filters, &out.kept_old),
            remap_effect_backdrops(&capture.effect_backdrops, &out.kept_old, dx, dy, shifted),
        )
    } else {
        (
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
        )
    };

    SubtreeCapture {
        instances: out.instances,
        size: (width, height),
        srgb_blend: capture.srgb_blend,
        fade_stops: capture.fade_stops,
        font_smoothing: capture.font_smoothing.clone(),
        has_surfaces: capture.has_surfaces,
        element_shaders,
        layer_masks,
        layer_motion_blurs,
        layer_scroll_fade_blurs,
        layer_drop_shadows,
        backdrop_filters,
        effect_backdrops,
    }
}

#[cfg(test)]
#[path = "cull_tests.rs"]
mod cull_tests;
