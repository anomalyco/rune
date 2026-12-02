//! Monochrome SMIL SVG animation evaluator, pooled opacity-layer stack, and keyframe sampler.

use swash::zeno::{Cap, Fill, Join, Point, Transform};

use super::AnimState;
use super::parse::{
    AttrKind, BaseGeom, CalcMode, CompiledAnim, KeyVal, MAX_COORD, MAX_LAYERS, MAX_SCALE, MAX_SKEW_DEG,
    MAX_STROKE_WIDTH, Op, PaintProps, Track, TrackValues, TransformKind, rotate_transform,
};
use super::super::area;
use super::super::convex;
use super::super::dash::{self, DashArray, MAX_DASH_VAL, StrokeDashSpec};
use super::super::{then, union};

/// User-space composed transform safety bound (enforced inside `parse_transform_bounded` and
/// `resolve_transform` before multiplying by device scale `size / view`).
pub(crate) fn local_ctm_is_safe(m: Transform) -> bool {
    let vals = [m.xx, m.xy, m.yx, m.yy, m.x, m.y];
    vals.iter().all(|v| v.is_finite())
        && m.xx.abs().max(m.xy.abs()).max(m.yx.abs()).max(m.yy.abs()) <= MAX_SCALE
        && m.x.abs().max(m.y.abs()) <= MAX_COORD
}

/// Reusable stack of opacity-layer coverage buffers (zero heap allocation in steady state).
/// Active layers occupy `slots[..depth]`; popped slots keep their `Vec<u8>` allocations for
/// subsequent sibling groups and later frames.
#[derive(Default)]
pub(super) struct LayerPool {
    slots: Vec<(Vec<u8>, f32)>,
    depth: usize,
}

impl LayerPool {
    #[inline]
    pub(super) fn reset(&mut self) {
        self.depth = 0;
    }

    #[inline]
    pub(super) fn depth(&self) -> usize {
        self.depth
    }

    /// Pushes a zeroed layer of length `len` and opacity `alpha`, reusing any pooled buffer at
    /// `slots[depth]` without allocating when capacity suffices.
    pub(super) fn push(&mut self, len: usize, alpha: f32) {
        if self.depth == self.slots.len() {
            self.slots.push((vec![0u8; len], alpha));
        } else {
            let (buf, a) = &mut self.slots[self.depth];
            buf.resize(len, 0);
            buf.fill(0);
            *a = alpha;
        }
        self.depth += 1;
    }

    /// Active rasterization target: the top opacity layer when `depth > 0`, otherwise `acc`.
    #[inline]
    pub(super) fn target<'a>(&'a mut self, acc: &'a mut [u8]) -> &'a mut [u8] {
        if self.depth == 0 {
            acc
        } else {
            &mut self.slots[self.depth - 1].0
        }
    }

    /// Pops the top active layer and composites it into its parent (or `acc`) via `union`,
    /// retaining the popped `Vec<u8>` allocation in the pool.
    pub(super) fn pop_into(&mut self, acc: &mut [u8]) {
        if self.depth == 0 {
            return;
        }
        self.depth -= 1;
        if self.depth == 0 {
            let (top, alpha) = &self.slots[0];
            union(acc, top, *alpha);
        } else {
            let (below, top_slice) = self.slots.split_at_mut(self.depth);
            let parent = &mut below[self.depth - 1].0;
            let (top, alpha) = &top_slice[0];
            union(parent, top, *alpha);
        }
    }

    #[cfg(test)]
    pub(super) fn slot_ptrs(&self) -> Vec<(*const u8, usize)> {
        self.slots.iter().map(|(v, _)| (v.as_ptr(), v.capacity())).collect()
    }
}

/// Evaluated per-node animated overrides for one frame (reused in scratch vec, zero per-frame alloc).
#[derive(Default)]
pub(super) struct NodeOverrides {
    /// Numeric attribute overrides: `(AttrKind, value, additive_sum)`.
    nums: [Option<(f32, bool)>; 18],
    /// Animated `stroke-dasharray` override: `(DashArray, additive_sum)`.
    dash_array: Option<(DashArray, bool)>,
    /// Transform tracks applied in document order: `(Transform, additive_sum)`.
    transforms: Vec<(Transform, bool)>,
    has_any: bool,
}

impl NodeOverrides {
    fn clear(&mut self) {
        if self.has_any {
            self.nums = [None; 18];
            self.dash_array = None;
            self.transforms.clear();
            self.has_any = false;
        }
    }

    fn apply_num(&mut self, attr: AttrKind, val: f32, sum: bool) {
        let Some(slot) = attr_slot(attr) else { return };
        self.has_any = true;
        self.nums[slot] = match (self.nums[slot], sum) {
            (Some((prev, prev_sum)), true) => Some((prev + val, prev_sum)),
            _ => Some((val, sum)),
        };
    }

    fn apply_dash(&mut self, val: DashArray, sum: bool) {
        self.has_any = true;
        self.dash_array = match (self.dash_array, sum) {
            (Some((prev, prev_sum)), true) => {
                Some((dash::add_dash_array(prev, val, !prev_sum).unwrap_or(prev), prev_sum))
            }
            _ => Some((val, sum)),
        };
    }

    fn resolve(&self, attr: AttrKind, base: f32) -> f32 {
        let Some(slot) = attr_slot(attr) else { return base };
        match self.nums[slot] {
            Some((v, true)) => base + v,
            Some((v, false)) => v,
            None => base,
        }
    }

    fn resolve_dash(&self, base: DashArray) -> DashArray {
        match self.dash_array {
            Some((v, true)) => dash::add_dash_array(base, v, true).unwrap_or(base),
            Some((v, false)) => v,
            None => base,
        }
    }

    fn resolve_opt(&self, attr: AttrKind, base: Option<f32>) -> Option<f32> {
        let Some(slot) = attr_slot(attr) else { return base };
        match self.nums[slot] {
            Some((v, true)) => Some(base.unwrap_or(0.0) + v),
            Some((v, false)) => Some(v),
            None => base,
        }
    }

    fn resolve_transform(&self, base: Transform) -> Option<Transform> {
        if self.transforms.is_empty() {
            return Some(base);
        }
        let mut cur = base;
        for &(tr, sum) in &self.transforms {
            cur = if sum { then(tr, cur) } else { tr };
            if !local_ctm_is_safe(cur) {
                return None;
            }
        }
        Some(cur)
    }
}

fn attr_slot(attr: AttrKind) -> Option<usize> {
    Some(match attr {
        AttrKind::R => 0,
        AttrKind::Cx => 1,
        AttrKind::Cy => 2,
        AttrKind::Rx => 3,
        AttrKind::Ry => 4,
        AttrKind::X => 5,
        AttrKind::Y => 6,
        AttrKind::Width => 7,
        AttrKind::Height => 8,
        AttrKind::X1 => 9,
        AttrKind::Y1 => 10,
        AttrKind::X2 => 11,
        AttrKind::Y2 => 12,
        AttrKind::Opacity => 13,
        AttrKind::FillOpacity => 14,
        AttrKind::StrokeOpacity => 15,
        AttrKind::StrokeWidth => 16,
        AttrKind::StrokeDashoffset => 17,
        AttrKind::StrokeDasharray | AttrKind::Transform(_) => return None,
    })
}

impl CompiledAnim {
    /// Deterministic memory footprint (struct + decoded AST heap payloads) for `PLAN_BYTES_BUDGET`.
    pub(super) fn estimated_bytes(&self) -> usize {
        let mut total = std::mem::size_of::<Self>()
            + self.ops.len() * std::mem::size_of::<Op>()
            + self.tracks.len() * std::mem::size_of::<Track>();
        for op in &self.ops {
            if let Op::DrawShape { geom: BaseGeom::Path(els), .. } = op {
                total += els.len() * std::mem::size_of::<convex::El>();
            }
        }
        for tr in &self.tracks {
            total += match &tr.values {
                TrackValues::Scalar(v) => v.len() * std::mem::size_of::<KeyVal>(),
                TrackValues::Dash(v) => v.len() * std::mem::size_of::<DashArray>(),
            };
            total += tr.key_times.len() * std::mem::size_of::<f32>();
            total += tr.key_splines.len() * std::mem::size_of::<[f32; 4]>();
        }
        total
    }

    #[cfg(test)]
    pub(crate) fn render_test(&self, px: u32, t: f64) -> (Vec<u8>, AnimState) {
        let len = (px as usize) * (px as usize);
        let mut acc = vec![0u8; len];
        let mut buf = vec![0u8; len];
        let mut layers = LayerPool::default();
        let mut overrides = Vec::new();
        let mut scopes = Vec::with_capacity(super::parse::MAX_DEPTH);
        let st = self.render_into(
            px,
            px as f32,
            Point::new(0.0, 0.0),
            1.0,
            t,
            t,
            &mut acc,
            &mut buf,
            &mut layers,
            &mut overrides,
            &mut scopes,
        );
        (acc, st)
    }

    /// Natural clip duration in seconds: maximum end time across all tracks (single-cycle end
    /// time `begin + dur` for indefinite tracks, `begin + dur * repeat` for finite tracks).
    pub(super) fn duration(&self) -> f64 {
        let mut max_end = 0.0f64;
        for tr in &self.tracks {
            let begin = (tr.begin as f64).max(0.0);
            let end = if tr.is_set {
                begin + tr.dur.map_or(0.0, |d| (d as f64).max(0.0))
            } else {
                let dur = (tr.dur.unwrap_or(1.0) as f64).max(0.0);
                let rep = tr.repeat.map_or(1.0, |r| (r as f64).max(0.0));
                begin + dur * rep
            };
            if end.is_finite() && end > max_end {
                max_end = end;
            }
        }
        max_end
    }

    pub(super) fn state_at(&self, sample_t: f64, runtime_t: f64) -> AnimState {
        let mut state = AnimState::Finished;
        for tr in &self.tracks {
            let s = tr.sample(sample_t, runtime_t, false).1;
            state = merge_state(state, s);
        }
        state
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_into(
        &self,
        px: u32,
        size: f32,
        origin: Point,
        stroke_scale: f32,
        sample_t: f64,
        runtime_t: f64,
        acc: &mut [u8],
        buf: &mut [u8],
        layers: &mut LayerPool,
        overrides: &mut Vec<NodeOverrides>,
        scope_stack: &mut Vec<RenderScope>,
    ) -> AnimState {
        self.render_into_at(px, size, origin, stroke_scale, sample_t, runtime_t, false, acc, buf, layers, overrides, scope_stack)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_into_at(
        &self,
        px: u32,
        size: f32,
        origin: Point,
        stroke_scale: f32,
        sample_t: f64,
        runtime_t: f64,
        hold_end: bool,
        acc: &mut [u8],
        buf: &mut [u8],
        layers: &mut LayerPool,
        overrides: &mut Vec<NodeOverrides>,
        scope_stack: &mut Vec<RenderScope>,
    ) -> AnimState {
        acc.fill(0);
        layers.reset();
        scope_stack.clear();
        if overrides.len() < self.node_count {
            overrides.resize_with(self.node_count, NodeOverrides::default);
        }
        for ov in overrides.iter_mut().take(self.node_count) {
            ov.clear();
        }

        let mut combined_state = AnimState::Finished;
        for tr in &self.tracks {
            let (val, st) = tr.sample(sample_t, runtime_t, hold_end);
            combined_state = merge_state(combined_state, st);
            if let Some(sampled) = val
                && let Some(ov) = overrides.get_mut(tr.target as usize)
            {
                match (tr.attr, sampled) {
                    (AttrKind::Transform(tk), SampledVal::Scalar(kv)) => {
                        ov.has_any = true;
                        ov.transforms.push((key_val_to_transform(tk, kv), tr.additive_sum));
                    }
                    (AttrKind::StrokeDasharray, SampledVal::Dash(da)) => {
                        ov.apply_dash(da, tr.additive_sum);
                    }
                    (other, SampledVal::Scalar(kv)) => ov.apply_num(other, kv.v[0], tr.additive_sum),
                    _ => {}
                }
            }
        }

        let root_paint = ResolvedPaint::default();
        let root_ctm = super::super::view_box::transform(self.view_box, size);

        for op in &self.ops {
            match op {
                Op::PushGroup { node_id, transform, opacity, display_none, paint, .. } => {
                    let up_ctm = scope_stack.last().map_or(root_ctm, |sc| sc.ctm);
                    let up_paints = scope_stack.last().is_none_or(|sc| sc.paints);
                    let up_paint = scope_stack.last().map_or(root_paint, |sc| sc.paint);
                    let ov = &overrides[*node_id as usize];
                    let (ctm, ctm_ok) = match ov.resolve_transform(*transform) {
                        Some(local_ctm) => {
                            let composed = then(local_ctm, up_ctm);
                            (composed, super::super::ctm_is_safe(composed))
                        }
                        None => (up_ctm, false),
                    };
                    let alpha = ov.resolve(AttrKind::Opacity, *opacity).clamp(0.0, 1.0);
                    let paints = up_paints && ctm_ok && !*display_none && alpha > 0.0;
                    let next_paint = up_paint.inherit(*paint, ov);
                    let layer = paints && alpha < 1.0 && layers.depth() < MAX_LAYERS;
                    if layer {
                        layers.push(acc.len(), alpha);
                    }
                    scope_stack.push(RenderScope { ctm, paints, paint: next_paint, layer });
                }
                Op::PopGroup => {
                    if scope_stack.pop().is_some_and(|sc| sc.layer) {
                        layers.pop_into(acc);
                    }
                }
                Op::DrawShape { node_id, geom, transform, opacity, display_none, paint, path_length, non_scaling_stroke } => {
                    let up_ctm = scope_stack.last().map_or(root_ctm, |sc| sc.ctm);
                    let up_paints = scope_stack.last().is_none_or(|sc| sc.paints);
                    if !up_paints || *display_none {
                        continue;
                    }
                    let ov = &overrides[*node_id as usize];
                    let whole = ov.resolve(AttrKind::Opacity, *opacity).clamp(0.0, 1.0);
                    if whole <= 0.0 {
                        continue;
                    }
                    let Some(local_ctm) = ov.resolve_transform(*transform) else { continue };
                    let ctm = then(local_ctm, up_ctm);
                    if !super::super::ctm_is_safe(ctm) {
                        continue;
                    }
                    let up_paint = scope_stack.last().map_or(root_paint, |sc| sc.paint);
                    let resolved = up_paint.inherit(*paint, ov);
                    let effective_scale = if *non_scaling_stroke { 1.0 } else { stroke_scale };
                    let into = layers.target(acc);
                    draw_compiled_shape(geom, *path_length, ov, ctm, origin, px, whole, resolved, effective_scale, buf, into);
                }
            }
        }

        while layers.depth() > 0 {
            layers.pop_into(acc);
        }
        combined_state
    }
}

#[derive(Clone, Copy)]
pub(super) struct RenderScope {
    ctm: Transform,
    paints: bool,
    paint: ResolvedPaint,
    layer: bool,
}

#[derive(Clone, Copy)]
struct ResolvedPaint {
    fill: Option<bool>,
    stroke: bool,
    stroke_width: f32,
    fill_rule: Fill,
    cap: Cap,
    join: Join,
    miter_limit: f32,
    fill_opacity: f32,
    stroke_opacity: f32,
    stroke_dasharray: DashArray,
    stroke_dashoffset: f32,
}

impl Default for ResolvedPaint {
    fn default() -> Self {
        Self {
            fill: None,
            stroke: false,
            stroke_width: 1.0,
            fill_rule: Fill::NonZero,
            cap: Cap::Butt,
            join: Join::Miter,
            miter_limit: 4.0,
            fill_opacity: 1.0,
            stroke_opacity: 1.0,
            stroke_dasharray: DashArray::NONE,
            stroke_dashoffset: 0.0,
        }
    }
}

impl ResolvedPaint {
    fn inherit(self, props: PaintProps, ov: &NodeOverrides) -> Self {
        let stroke_width = ov
            .resolve(AttrKind::StrokeWidth, props.stroke_width.unwrap_or(self.stroke_width))
            .clamp(0.0, MAX_STROKE_WIDTH);
        let fill_opacity = ov
            .resolve(AttrKind::FillOpacity, props.fill_opacity.unwrap_or(self.fill_opacity))
            .clamp(0.0, 1.0);
        let stroke_opacity = ov
            .resolve(AttrKind::StrokeOpacity, props.stroke_opacity.unwrap_or(self.stroke_opacity))
            .clamp(0.0, 1.0);
        let stroke_dasharray = ov.resolve_dash(props.stroke_dasharray.unwrap_or(self.stroke_dasharray));
        let stroke_dashoffset = ov
            .resolve(AttrKind::StrokeDashoffset, props.stroke_dashoffset.unwrap_or(self.stroke_dashoffset))
            .clamp(-MAX_DASH_VAL, MAX_DASH_VAL);
        Self {
            fill: props.fill.or(self.fill),
            stroke: props.stroke.unwrap_or(self.stroke),
            stroke_width,
            fill_rule: props.fill_rule.unwrap_or(self.fill_rule),
            cap: props.cap.unwrap_or(self.cap),
            join: props.join.unwrap_or(self.join),
            miter_limit: props.miter_limit.unwrap_or(self.miter_limit),
            fill_opacity,
            stroke_opacity,
            stroke_dasharray,
            stroke_dashoffset,
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_compiled_shape(
    geom: &BaseGeom,
    path_length: Option<f32>,
    ov: &NodeOverrides,
    ctm: Transform,
    origin: Point,
    px: u32,
    whole: f32,
    p: ResolvedPaint,
    stroke_scale: f32,
    buf: &mut [u8],
    into: &mut [u8],
) {
    let mut stack_path = [convex::El::Close; 10];
    let shape = match geom {
        BaseGeom::Circle { cx, cy, r } => {
            let r = ov.resolve(AttrKind::R, *r).clamp(0.0, MAX_COORD);
            if r <= 0.0 {
                return;
            }
            let cx = ov.resolve(AttrKind::Cx, *cx).clamp(-MAX_COORD, MAX_COORD);
            let cy = ov.resolve(AttrKind::Cy, *cy).clamp(-MAX_COORD, MAX_COORD);
            area::Shape::Oval { center: Point::new(cx, cy), radii: Point::new(r, r) }
        }
        BaseGeom::Ellipse { cx, cy, rx, ry } => {
            let rx = ov.resolve(AttrKind::Rx, *rx).clamp(0.0, MAX_COORD);
            let ry = ov.resolve(AttrKind::Ry, *ry).clamp(0.0, MAX_COORD);
            if rx <= 0.0 || ry <= 0.0 {
                return;
            }
            let cx = ov.resolve(AttrKind::Cx, *cx).clamp(-MAX_COORD, MAX_COORD);
            let cy = ov.resolve(AttrKind::Cy, *cy).clamp(-MAX_COORD, MAX_COORD);
            area::Shape::Oval { center: Point::new(cx, cy), radii: Point::new(rx, ry) }
        }
        BaseGeom::Rect { x, y, w, h, rx, ry } => {
            let w = ov.resolve(AttrKind::Width, *w).clamp(0.0, MAX_COORD);
            let h = ov.resolve(AttrKind::Height, *h).clamp(0.0, MAX_COORD);
            if w <= 0.0 || h <= 0.0 {
                return;
            }
            let x = ov.resolve(AttrKind::X, *x).clamp(-MAX_COORD, MAX_COORD);
            let y = ov.resolve(AttrKind::Y, *y).clamp(-MAX_COORD, MAX_COORD);
            let rx_v = ov.resolve_opt(AttrKind::Rx, *rx);
            let ry_v = ov.resolve_opt(AttrKind::Ry, *ry);
            let rx_c = rx_v.or(ry_v).unwrap_or(0.0).clamp(0.0, w * 0.5);
            let ry_c = ry_v.or(rx_v).unwrap_or(0.0).clamp(0.0, h * 0.5);
            if rx_c == 0.0 || (rx_c - ry_c).abs() <= 1e-4 {
                area::Shape::Rounded { lo: Point::new(x, y), hi: Point::new(x + w, y + h), r: rx_c }
            } else {
                // Non-uniform rounded rectangle (`rx != ry`) built directly onto stack with exact
                // 90-degree elliptical conics (`w = sqrt(2)/2`).
                let k = std::f32::consts::FRAC_1_SQRT_2;
                let v = convex::V::new;
                stack_path = [
                    convex::El::Move(v(x + rx_c, y)),
                    convex::El::Line(v(x + w - rx_c, y)),
                    convex::El::Conic(v(x + w, y), v(x + w, y + ry_c), k),
                    convex::El::Line(v(x + w, y + h - ry_c)),
                    convex::El::Conic(v(x + w, y + h), v(x + w - rx_c, y + h), k),
                    convex::El::Line(v(x + rx_c, y + h)),
                    convex::El::Conic(v(x, y + h), v(x, y + h - ry_c), k),
                    convex::El::Line(v(x, y + ry_c)),
                    convex::El::Conic(v(x, y), v(x + rx_c, y), k),
                    convex::El::Close,
                ];
                area::Shape::Path(&stack_path)
            }
        }
        BaseGeom::Line { x1, y1, x2, y2 } => {
            let x1 = ov.resolve(AttrKind::X1, *x1).clamp(-MAX_COORD, MAX_COORD);
            let y1 = ov.resolve(AttrKind::Y1, *y1).clamp(-MAX_COORD, MAX_COORD);
            let x2 = ov.resolve(AttrKind::X2, *x2).clamp(-MAX_COORD, MAX_COORD);
            let y2 = ov.resolve(AttrKind::Y2, *y2).clamp(-MAX_COORD, MAX_COORD);
            stack_path[0] = convex::El::Move(convex::V::new(x1, y1));
            stack_path[1] = convex::El::Line(convex::V::new(x2, y2));
            area::Shape::Path(&stack_path[..2])
        }
        BaseGeom::Path(els) => area::Shape::Path(els.as_slice()),
    };

    let do_fill = p.fill.unwrap_or(!p.stroke);
    if do_fill {
        super::super::paint_shape(&shape, ctm, origin, px, None, p.fill_rule, whole * p.fill_opacity, buf, into);
    }
    if p.stroke && p.stroke_width > 0.0 {
        let width = (p.stroke_width * stroke_scale).clamp(0.0, MAX_STROKE_WIDTH);
        if width > 0.0 {
            let dash = (!p.stroke_dasharray.is_none()).then_some(StrokeDashSpec {
                array: p.stroke_dasharray,
                offset: p.stroke_dashoffset,
                path_length,
            });
            let pen = area::Pen { width, cap: p.cap, join: p.join, miter_limit: p.miter_limit, dash };
            super::super::paint_shape(&shape, ctm, origin, px, Some(&pen), Fill::NonZero, whole * p.stroke_opacity, buf, into);
        }
    }
}

fn merge_state(a: AnimState, b: AnimState) -> AnimState {
    match (a, b) {
        (AnimState::Moving, _) | (_, AnimState::Moving) => AnimState::Moving,
        (AnimState::WaitingUntil(x), AnimState::WaitingUntil(y)) => AnimState::WaitingUntil(x.min(y)),
        (AnimState::WaitingUntil(x), AnimState::Finished) | (AnimState::Finished, AnimState::WaitingUntil(x)) => {
            AnimState::WaitingUntil(x)
        }
        (AnimState::Finished, AnimState::Finished) => AnimState::Finished,
    }
}

#[derive(Clone, Copy, Debug)]
enum SampledVal {
    Scalar(KeyVal),
    Dash(DashArray),
}

impl Track {
    fn first_val(&self) -> Option<SampledVal> {
        match &self.values {
            TrackValues::Scalar(v) => v.first().copied().map(SampledVal::Scalar),
            TrackValues::Dash(v) => v.first().copied().map(SampledVal::Dash),
        }
    }

    fn val_at(&self, i: usize) -> SampledVal {
        match &self.values {
            TrackValues::Scalar(v) => SampledVal::Scalar(v[i]),
            TrackValues::Dash(v) => SampledVal::Dash(v[i]),
        }
    }

    fn seg_is_flat(&self, seg: usize) -> bool {
        match &self.values {
            TrackValues::Scalar(v) => key_val_eq(v[seg], v[seg + 1]),
            TrackValues::Dash(v) => dash::dash_eq(v[seg], v[seg + 1]),
        }
    }

    fn lerp_seg(&self, seg: usize, frac: f32) -> SampledVal {
        match &self.values {
            TrackValues::Scalar(v) => SampledVal::Scalar(lerp_key_val(v[seg], v[seg + 1], frac)),
            TrackValues::Dash(v) => SampledVal::Dash(dash::lerp_dash_array(v[seg], v[seg + 1], frac, self.additive_sum)),
        }
    }

    /// Evaluates the track at `sample_t` (with `runtime_t` used to express `WaitingUntil` in the
    /// runtime clock domain). When `hold_end` is true, an indefinite track sampled at its cycle
    /// end evaluates `u = 1.0` instead of wrapping to `0.0`.
    fn sample(&self, sample_t: f64, runtime_t: f64, hold_end: bool) -> (Option<SampledVal>, AnimState) {
        let begin = self.begin as f64;
        if sample_t < begin {
            let delta = (begin - sample_t).max(0.0);
            return (None, AnimState::WaitingUntil(runtime_t + delta));
        }
        let elapsed = sample_t - begin;

        if self.is_set {
            return match self.dur {
                None => (self.first_val(), AnimState::Finished),
                Some(d) => {
                    let dur = d as f64;
                    if elapsed < dur {
                        (self.first_val(), AnimState::WaitingUntil(runtime_t + (dur - elapsed)))
                    } else if self.freeze {
                        (self.first_val(), AnimState::Finished)
                    } else {
                        (None, AnimState::Finished)
                    }
                }
            };
        }

        let dur = self.dur.unwrap_or(1.0) as f64;
        if let Some(rep) = self.repeat {
            let total = dur * rep as f64;
            if elapsed >= total {
                if !self.freeze {
                    return (None, AnimState::Finished);
                }
                // SMIL 3.0: fractional `repeatCount` with `fill="freeze"` freezes at `fract(rep)`.
                let frac = rep.fract();
                let end_u = if frac.abs() <= 1e-6 { 1.0 } else { frac };
                return (Some(self.eval_u(end_u)), AnimState::Finished);
            }
        }

        if hold_end && self.repeat.is_none() && elapsed >= dur - 1e-9 {
            return (Some(self.eval_u(1.0)), AnimState::Finished);
        }
        let cycle = (elapsed / dur).floor();
        let cycle_start = begin + cycle * dur;
        let local = (elapsed - cycle * dur).clamp(0.0, dur);
        let u = (local / dur) as f32;
        let (val, seg_state) = self.eval_u_with_state(u, cycle_start, dur, sample_t, runtime_t);
        (Some(val), seg_state)
    }

    fn eval_u(&self, u: f32) -> SampledVal {
        let n = self.values.len();
        if n <= 1 {
            return self.val_at(0);
        }
        let seg = self.segment_for(u);
        if self.calc_mode == CalcMode::Discrete {
            return self.val_at(seg);
        }
        let t0 = self.key_times[seg];
        let t1 = self.key_times[seg + 1];
        let span = t1 - t0;
        let raw = if span <= 1e-6 { 1.0 } else { ((u - t0) / span).clamp(0.0, 1.0) };
        let frac = match self.calc_mode {
            CalcMode::Spline => {
                let s = self.key_splines[seg];
                cubic_bezier(s[0], s[1], s[2], s[3], raw)
            }
            CalcMode::Linear | CalcMode::Paced => raw,
            CalcMode::Discrete => 0.0,
        };
        self.lerp_seg(seg, frac)
    }

    fn eval_u_with_state(&self, u: f32, cycle_start: f64, dur: f64, sample_t: f64, runtime_t: f64) -> (SampledVal, AnimState) {
        let n = self.values.len();
        if n <= 1 {
            return (self.val_at(0), AnimState::Finished);
        }
        let seg = self.segment_for(u);
        if self.calc_mode == CalcMode::Discrete {
            let next_u = if seg + 1 < n { self.key_times[seg + 1] as f64 } else { 1.0 };
            let next_sample = cycle_start + next_u * dur;
            let wake = self.clamp_wake(next_sample, sample_t, runtime_t);
            return (self.val_at(seg), wake);
        }
        let t0 = self.key_times[seg];
        let t1 = self.key_times[seg + 1];
        let span = t1 - t0;
        let flat = self.seg_is_flat(seg) || span <= 1e-6;
        if flat {
            let next_sample = cycle_start + (t1 as f64) * dur;
            let wake = self.clamp_wake(next_sample, sample_t, runtime_t);
            return (self.val_at(seg), wake);
        }
        let raw = ((u - t0) / span).clamp(0.0, 1.0);
        let frac = match self.calc_mode {
            CalcMode::Spline => {
                let s = self.key_splines[seg];
                cubic_bezier(s[0], s[1], s[2], s[3], raw)
            }
            CalcMode::Linear | CalcMode::Paced => raw,
            CalcMode::Discrete => 0.0,
        };
        (self.lerp_seg(seg, frac), AnimState::Moving)
    }

    fn clamp_wake(&self, next_sample: f64, sample_t: f64, runtime_t: f64) -> AnimState {
        let mut target = next_sample;
        if let Some(rep) = self.repeat {
            let end = self.begin as f64 + self.dur.unwrap_or(1.0) as f64 * rep as f64;
            if target > end {
                target = end;
            }
        }
        let delta = target - sample_t;
        if delta <= 1e-6 {
            // At a segment boundary right now: step one frame to enter the next segment.
            AnimState::Moving
        } else {
            AnimState::WaitingUntil(runtime_t + delta)
        }
    }

    fn segment_for(&self, u: f32) -> usize {
        let n = self.values.len();
        if self.calc_mode == CalcMode::Discrete {
            let mut seg = 0;
            for i in 1..n {
                if u >= self.key_times[i] {
                    seg = i;
                } else {
                    break;
                }
            }
            return seg;
        }
        let mut seg = 0;
        for i in 0..n - 1 {
            if u >= self.key_times[i] {
                seg = i;
            } else {
                break;
            }
        }
        seg
    }
}

fn key_val_eq(a: KeyVal, b: KeyVal) -> bool {
    let len = a.len.max(b.len) as usize;
    (0..len).all(|i| (a.v[i] - b.v[i]).abs() <= 1e-6)
}

fn lerp_key_val(a: KeyVal, b: KeyVal, frac: f32) -> KeyVal {
    let len = a.len.max(b.len);
    let mut v = [0.0f32; 3];
    for (i, slot) in v.iter_mut().enumerate().take(len as usize) {
        let out = a.v[i] + (b.v[i] - a.v[i]) * frac;
        *slot = if out.is_finite() { out } else { b.v[i] };
    }
    KeyVal { v, len }
}

fn cubic_bezier(x1: f32, y1: f32, x2: f32, y2: f32, x: f32) -> f32 {
    if (x1 - y1).abs() < 1e-5 && (x2 - y2).abs() < 1e-5 {
        return x;
    }
    let (x1, x2) = (x1.clamp(0.0, 1.0), x2.clamp(0.0, 1.0));
    let sample = |a: f32, b: f32, t: f32| -> f32 {
        let mt = 1.0 - t;
        3.0 * mt * mt * t * a + 3.0 * mt * t * t * b + t * t * t
    };
    let slope = |a: f32, b: f32, t: f32| -> f32 {
        let mt = 1.0 - t;
        3.0 * mt * mt * a + 6.0 * mt * t * (b - a) + 3.0 * t * t * (1.0 - b)
    };
    let mut s = x;
    for _ in 0..8 {
        let err = sample(x1, x2, s) - x;
        if err.abs() < 1e-6 {
            return sample(y1, y2, s);
        }
        let d = slope(x1, x2, s);
        if d.abs() < 1e-6 {
            break;
        }
        s = (s - err / d).clamp(0.0, 1.0);
    }
    let (mut lo, mut hi) = (0.0f32, 1.0f32);
    s = x;
    for _ in 0..20 {
        let v = sample(x1, x2, s);
        if (v - x).abs() < 1e-6 {
            break;
        }
        if v < x { lo = s; } else { hi = s; }
        s = 0.5 * (lo + hi);
    }
    sample(y1, y2, s)
}

fn key_val_to_transform(kind: TransformKind, kv: KeyVal) -> Transform {
    match kind {
        TransformKind::Translate => {
            Transform::translation(kv.v[0].clamp(-MAX_COORD, MAX_COORD), kv.v[1].clamp(-MAX_COORD, MAX_COORD))
        }
        TransformKind::Scale => {
            let sx = kv.v[0].clamp(-MAX_SCALE, MAX_SCALE);
            let sy = (if kv.len >= 2 { kv.v[1] } else { kv.v[0] }).clamp(-MAX_SCALE, MAX_SCALE);
            Transform::scale(sx, sy)
        }
        TransformKind::Rotate => rotate_transform(
            kv.v[0].clamp(-36_000.0, 36_000.0),
            kv.v[1].clamp(-MAX_COORD, MAX_COORD),
            kv.v[2].clamp(-MAX_COORD, MAX_COORD),
        ),
        TransformKind::SkewX => {
            Transform::new(1.0, 0.0, kv.v[0].clamp(-MAX_SKEW_DEG, MAX_SKEW_DEG).to_radians().tan(), 1.0, 0.0, 0.0)
        }
        TransformKind::SkewY => {
            Transform::new(1.0, kv.v[0].clamp(-MAX_SKEW_DEG, MAX_SKEW_DEG).to_radians().tan(), 0.0, 1.0, 0.0, 0.0)
        }
    }
}
