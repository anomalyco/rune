//! Non-recursive, budget-accounted SVG `<filter>` execution state machine supporting
//! `sRGB` / `linearRGB` color interpolation and cooperative `<feImage>` sub-rendering.

pub(crate) mod blur;
pub(crate) mod ops;
pub(crate) mod parse;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::rc::Rc;

use crate::blit::pixmap::{BlendMode, Pixmap};
use crate::compile::defs::Units;
use crate::compile::shapes::concat_tf;
use crate::compile::{
    ColorInterp, CompositeOp, DrawCmd, FilterInput, FilterPlan, FilterPrim, FilterPrimKind,
};
use crate::geom::Transform;
use crate::limits::{CompileBudget, SvgError};

/// Maximum number of primitive and `<feMergeNode>` entries allowed inside a single filter graph.
pub(crate) const MAX_FILTER_PRIMITIVES: usize = 256;

fn charge_and_make(
    budget: &mut CompileBudget,
    bytes: u64,
    f: impl FnOnce() -> Result<Pixmap, SvgError>,
) -> Result<Pixmap, SvgError> {
    budget.charge_bytes(bytes)?;
    match f() {
        Ok(pm) => Ok(pm),
        Err(e) => {
            budget.release_bytes(bytes);
            Err(e)
        }
    }
}

#[inline]
fn sub_live_bytes(extra: &mut u64, bytes: u64, budget: &mut CompileBudget) {
    debug_assert!(*extra >= bytes);
    *extra = extra.saturating_sub(bytes);
    budget.release_bytes(bytes);
}

/// Drops `rc` and releases one plane charge when `rc` was the last strong reference.
#[inline]
fn release_rc(rc: Rc<Pixmap>, extra: &mut u64, plane: u64, budget: &mut CompileBudget) {
    if Rc::try_unwrap(rc).is_ok() {
        sub_live_bytes(extra, plane, budget);
    }
}

fn for_each_prim_input(prim: &FilterPrim, mut visit: impl FnMut(&FilterInput)) {
    match &prim.kind {
        FilterPrimKind::GaussianBlur { input, .. }
        | FilterPrimKind::DropShadow { input, .. }
        | FilterPrimKind::Offset { input, .. }
        | FilterPrimKind::ColorMatrix { input, .. } => visit(input),
        FilterPrimKind::Blend { in1, in2, .. } | FilterPrimKind::Composite { in1, in2, .. } => {
            visit(in1);
            visit(in2);
        }
        FilterPrimKind::Merge { inputs } => inputs.iter().for_each(visit),
        FilterPrimKind::Flood { .. } | FilterPrimKind::Image { .. } => {}
    }
}

#[derive(Default)]
struct FilterLiveness {
    /// Last primitive index reading `SourceAlpha` (including inside `<feMergeNode>` lists).
    last_src_alpha: Option<usize>,
    /// Per defining primitive `idx`, last `j > idx` reading its `result` before shadowing (`None` if unread).
    last_named_use: Vec<Option<usize>>,
    /// Whether primitive `idx + 1` reads `self.last` (`Previous` or unresolved `Named` fallback).
    next_reads_prev: Vec<bool>,
}

impl FilterLiveness {
    fn compute(prims: &[FilterPrim]) -> Self {
        let len = prims.len();
        if len == 0 {
            return Self::default();
        }
        let mut last_src_alpha = None;
        let mut last_named_use = vec![None; len];
        let mut next_reads_prev = vec![false; len];
        // Active `result` name -> defining primitive index (SipHash: untrusted SVG names).
        let mut active_defs: HashMap<&str, usize> = HashMap::new();
        for (idx, prim) in prims.iter().enumerate() {
            for_each_prim_input(prim, |inp| match inp {
                FilterInput::SourceGraphic => {}
                FilterInput::SourceAlpha => last_src_alpha = Some(idx),
                FilterInput::Previous => {
                    if let Some(prev) = idx.checked_sub(1) {
                        next_reads_prev[prev] = true;
                    }
                }
                FilterInput::Named(name) => {
                    let key: &str = name;
                    if let Some(&def_idx) = active_defs.get(key) {
                        last_named_use[def_idx] = Some(idx);
                    } else if let Some(prev) = idx.checked_sub(1) {
                        // Unresolved names fall back to `self.last` at execution time.
                        next_reads_prev[prev] = true;
                    }
                }
            });
            if let Some(name) = prim.result.as_deref() {
                active_defs.insert(name, idx);
            }
        }
        Self { last_src_alpha, last_named_use, next_reads_prev }
    }
}

struct NamedEntry {
    pm: Rc<Pixmap>,
    last_use: usize,
}

#[derive(Clone, Copy)]
enum DualOp {
    Blend(BlendMode),
    Composite(CompositeOp),
}

#[inline]
fn sanitize_unit_scale(v: f64) -> f32 {
    if v.is_finite() && v > 0.0 { v.min(f64::from(f32::MAX)) as f32 } else { 0.0 }
}

#[inline]
fn scale_blur(std_dev: f32, unit_scale: f32) -> f32 {
    (f64::from(std_dev.max(0.0)) * f64::from(unit_scale)).min(f64::from(f32::MAX)) as f32
}

#[inline]
fn scale_offset(delta: f32, unit_scale: f32) -> f32 {
    (f64::from(delta) * f64::from(unit_scale)).clamp(f64::from(f32::MIN), f64::from(f32::MAX))
        as f32
}

/// Outcome of one cooperative step of [`FilterExecState`].
pub(crate) enum FilterStep<'a> {
    /// Filter needs the blitter to render `<feImage>` commands into a fresh `w x h` pixmap
    /// on its explicit heap worklist (zero recursion!).
    NeedSubRender {
        cmds: &'a [DrawCmd],
        width: u32,
        height: u32,
        layer_tf: Transform,
        vp: [f32; 2],
    },
}

/// Heap-allocated iterative filter execution state with liveness-driven `Rc<Pixmap>` sharing,
/// single-owner in-place reuse, and exact live-byte accounting.
///
/// Strictly single-threaded (lives only on the synchronous `render_compiled` worklist), so `Rc`
/// avoids atomic reference-count overhead. Each distinct live `Rc<Pixmap>` allocation held by
/// `src_alpha`, `named`, and `last` accounts for exactly `plane_bytes` in `extra_live_bytes`.
pub(crate) struct FilterExecState<'a> {
    plan: &'a FilterPlan,
    prim_idx: usize,
    layer_tf: Transform,
    vp: [f32; 2],
    unit_sx: f32,
    unit_sy: f32,
    /// Original source graphic (never mutated in place; charged on the enclosing `LayerFrame`).
    source_graphic: Pixmap,
    /// Lazily allocated `SourceAlpha` buffer (charged on creation, retired after its last reader).
    src_alpha: Option<Rc<Pixmap>>,
    /// Live named primitive results keyed by borrowed `result` name (SipHash: untrusted SVG keys).
    named: HashMap<&'a str, NamedEntry>,
    /// Previous primitive's result when read by `prim_idx` (or retained as the final output).
    last: Option<Rc<Pixmap>>,
    /// Precomputed per-primitive liveness populated once after primitive-count validation.
    liveness: Option<FilterLiveness>,
    /// Total extra bytes currently charged inside this filter state (excluding `source_graphic`).
    extra_live_bytes: u64,
    /// Size of one `w x h` RGBA8 buffer in bytes.
    plane_bytes: u64,
}

impl<'a> FilterExecState<'a> {
    pub(crate) fn new(
        source_graphic: Pixmap,
        plan: &'a FilterPlan,
        layer_tf: Transform,
        vp: [f32; 2],
    ) -> Self {
        let combined = concat_tf(layer_tf, plan.owner_ctm);
        let sx = f64::from(combined.xx).hypot(f64::from(combined.xy));
        let sy = f64::from(combined.yx).hypot(f64::from(combined.yy));
        let (raw_ux, raw_uy) = match (plan.primitive_units, plan.owner_bbox) {
            (Units::ObjectBoundingBox, Some(b)) => (
                sx * (f64::from(b[2]) - f64::from(b[0])).max(0.0),
                sy * (f64::from(b[3]) - f64::from(b[1])).max(0.0),
            ),
            _ => (sx, sy),
        };
        let (unit_sx, unit_sy) = (sanitize_unit_scale(raw_ux), sanitize_unit_scale(raw_uy));
        let plane_bytes = source_graphic.data().len() as u64;
        Self {
            plan,
            prim_idx: 0,
            layer_tf,
            vp,
            unit_sx,
            unit_sy,
            source_graphic,
            src_alpha: None,
            named: HashMap::new(),
            last: None,
            liveness: None,
            extra_live_bytes: 0,
            plane_bytes,
        }
    }

    #[inline]
    fn add_live_plane(&mut self) {
        self.extra_live_bytes = self.extra_live_bytes.saturating_add(self.plane_bytes);
    }

    fn ensure_liveness(&mut self) {
        if self.liveness.is_none() && self.plan.prims.len() <= MAX_FILTER_PRIMITIVES {
            self.liveness = Some(FilterLiveness::compute(self.plan.prims.as_slice()));
        }
    }

    /// Releases all extra filter working buffers on error unwind or finish.
    pub(crate) fn release_all_extra(&mut self, budget: &mut CompileBudget) {
        if self.extra_live_bytes > 0 {
            budget.release_bytes(self.extra_live_bytes);
            self.extra_live_bytes = 0;
        }
        self.named.clear();
        self.src_alpha = None;
        self.last = None;
    }

    /// Feeds back the pixmap rendered for the active `<feImage>` primitive (whose charge is
    /// already accounted in `budget`) and advances `prim_idx`.
    pub(crate) fn supply_sub_render(
        &mut self,
        pm: Pixmap,
        charged_bytes: u64,
        budget: &mut CompileBudget,
    ) -> Result<(), SvgError> {
        self.extra_live_bytes = self.extra_live_bytes.saturating_add(charged_bytes);
        let Some(prim) = self.plan.prims.as_slice().get(self.prim_idx) else {
            drop(pm);
            self.release_all_extra(budget);
            return Err(SvgError::new("SVG filter sub-render index out of range"));
        };
        if charged_bytes != self.plane_bytes
            || pm.width() != self.source_graphic.width()
            || pm.height() != self.source_graphic.height()
            || pm.data().len() as u64 != self.plane_bytes
        {
            drop(pm);
            self.release_all_extra(budget);
            return Err(SvgError::new("SVG filter sub-render buffer size mismatch"));
        }
        let prim_result = prim.result.as_deref();
        self.ensure_liveness();
        self.store_result(pm, prim_result, budget);
        self.prim_idx += 1;
        Ok(())
    }

    /// Steps the filter graph iteratively until either a `<feImage>` sub-render is needed or
    /// the filter completes, releasing all extra tracked buffer bytes on any error exit.
    pub(crate) fn step(
        mut self: Box<Self>,
        budget: &mut CompileBudget,
    ) -> Result<Result<Pixmap, (Box<Self>, FilterStep<'a>)>, SvgError> {
        match self.step_inner(budget) {
            Ok(Some(step)) => Ok(Err((self, step))),
            Ok(None) => {
                // Taking `last` before clearing `named` and `src_alpha` leaves `last` as the sole
                // strong reference; releasing `extra_live_bytes` leaves only the caller's charge.
                let last = self.last.take();
                self.release_all_extra(budget);
                let final_pm = match last {
                    Some(rc) => {
                        debug_assert_eq!(Rc::strong_count(&rc), 1);
                        Rc::try_unwrap(rc)
                            .map_err(|_| SvgError::new("SVG filter result buffer still shared"))?
                    }
                    None => self.source_graphic,
                };
                Ok(Ok(final_pm))
            }
            Err(e) => {
                self.release_all_extra(budget);
                Err(e)
            }
        }
    }

    fn step_inner(&mut self, budget: &mut CompileBudget) -> Result<Option<FilterStep<'a>>, SvgError> {
        let (w, h, plane) = (self.source_graphic.width(), self.source_graphic.height(), self.plane_bytes);
        let expected_len = blur::checked_rgba_len(w, h)?;
        if self.source_graphic.data().len() != expected_len || plane != expected_len as u64 {
            return Err(SvgError::new("SVG filter buffer size mismatch"));
        }
        let prims = self.plan.prims.as_slice();
        if self.prim_idx == 0 {
            let total_entries = prims.iter().try_fold(0usize, |acc, prim| {
                let extra = match &prim.kind {
                    FilterPrimKind::Merge { inputs } => inputs.len(),
                    _ => 0,
                };
                acc.checked_add(1)?.checked_add(extra)
            });
            if total_entries.is_none_or(|n| n > MAX_FILTER_PRIMITIVES) {
                return Err(SvgError::new(format!(
                    "SVG filter exceeds maximum primitive count of {MAX_FILTER_PRIMITIVES}"
                )));
            }
            self.ensure_liveness();
        }

        while self.prim_idx < prims.len() {
            budget.charge_resource_ref(1)?;
            let idx = self.prim_idx;
            let prim = &prims[idx];
            let (interp, result_name) = (prim.interp, prim.result.as_deref());

            let pm = match &prim.kind {
                FilterPrimKind::Image { pixmap: None, cmds } if !cmds.is_empty() => {
                    self.retire_inputs(idx, budget);
                    return Ok(Some(FilterStep::NeedSubRender {
                        cmds,
                        width: w,
                        height: h,
                        layer_tf: self.layer_tf,
                        vp: self.vp,
                    }));
                }
                FilterPrimKind::Image { pixmap, .. } => {
                    self.retire_inputs(idx, budget);
                    let mut out = charge_and_make(budget, plane, || blur::try_new_pixmap(w, h))?;
                    if let Some(pm) = pixmap {
                        out.composite_pixmap(pm, 0, 0, 1.0, BlendMode::Normal);
                    }
                    self.add_live_plane();
                    out
                }
                FilterPrimKind::GaussianBlur { input, std_x, std_y } => {
                    if !std_x.is_finite() || !std_y.is_finite() {
                        return Err(SvgError::new("SVG blur stdDeviation is non-finite"));
                    }
                    let (sx, sy) = (scale_blur(*std_x, self.unit_sx), scale_blur(*std_y, self.unit_sy));
                    let resolved = self.prepare_single_input(input, budget)?;
                    let out = if interp == ColorInterp::LinearRgb {
                        let lin = self.take_or_convert_linear(resolved, budget)?;
                        let mut blurred = blur::gaussian_blur_owned(lin, sx, sy, budget)?;
                        ops::linear_to_srgb_in_place(&mut blurred);
                        blurred
                    } else {
                        match self.try_take_owned(resolved) {
                            Ok(pm) => blur::gaussian_blur_owned(pm, sx, sy, budget)?,
                            Err(shared) => {
                                let res = blur::gaussian_blur(
                                    shared.as_deref().unwrap_or(&self.source_graphic),
                                    sx,
                                    sy,
                                    budget,
                                );
                                self.drop_input(shared, budget);
                                res?
                            }
                        }
                    };
                    self.add_live_plane();
                    out
                }
                FilterPrimKind::DropShadow { input, dx, dy, std_x, std_y, color } => {
                    if !dx.is_finite() || !dy.is_finite() || !std_x.is_finite() || !std_y.is_finite() {
                        return Err(SvgError::new("SVG drop-shadow parameter is non-finite"));
                    }
                    let (odx, ody) = (scale_offset(*dx, self.unit_sx), scale_offset(*dy, self.unit_sy));
                    let (sx, sy) = (scale_blur(*std_x, self.unit_sx), scale_blur(*std_y, self.unit_sy));
                    let col = *color;
                    self.run_borrowed_input(input, budget, |p, b| {
                        blur::drop_shadow(p, odx, ody, sx, sy, col, b)
                    })?
                }
                FilterPrimKind::Offset { input, dx, dy } => {
                    if !dx.is_finite() || !dy.is_finite() {
                        return Err(SvgError::new("SVG offset parameter is non-finite"));
                    }
                    let (odx, ody) = (scale_offset(*dx, self.unit_sx), scale_offset(*dy, self.unit_sy));
                    self.run_borrowed_input(input, budget, |p, b| {
                        charge_and_make(b, plane, || ops::fe_offset(p, odx, ody))
                    })?
                }
                FilterPrimKind::Flood { color } => {
                    let col = *color;
                    self.retire_inputs(idx, budget);
                    let out = charge_and_make(budget, plane, || ops::fe_flood(w, h, col))?;
                    self.add_live_plane();
                    out
                }
                FilterPrimKind::ColorMatrix { input, op } => self.run_single_input_op(
                    input,
                    interp,
                    budget,
                    |p| ops::fe_color_matrix(p, op),
                    |p| ops::fe_color_matrix_in_place(p, op),
                )?,
                FilterPrimKind::Blend { in1, in2, mode } => {
                    self.run_dual_input_op(in1, in2, interp, DualOp::Blend(*mode), budget)?
                }
                FilterPrimKind::Composite { in1, in2, op } => {
                    self.run_dual_input_op(in1, in2, interp, DualOp::Composite(*op), budget)?
                }
                FilterPrimKind::Merge { inputs } => self.run_merge(inputs, w, h, interp, budget)?,
            };

            self.store_result(pm, result_name, budget);
            self.prim_idx += 1;
        }
        Ok(None)
    }

    fn run_merge(
        &mut self,
        inputs: &[FilterInput],
        w: u32,
        h: u32,
        interp: ColorInterp,
        budget: &mut CompileBudget,
    ) -> Result<Pixmap, SvgError> {
        let plane = self.plane_bytes;
        for inp in inputs {
            self.ensure_input_ready(inp, budget)?;
        }
        let mut out = charge_and_make(budget, plane, || blur::try_new_pixmap(w, h))?;
        let mut scratch: Option<Pixmap> = None;
        for inp in inputs {
            let layer = self.borrow_input(inp);
            if interp == ColorInterp::LinearRgb {
                let lin = match scratch.take() {
                    Some(mut buf)
                        if buf.width() == layer.width()
                            && buf.height() == layer.height()
                            && buf.data().len() == layer.data().len() =>
                    {
                        buf.data_mut().copy_from_slice(layer.data());
                        ops::srgb_to_linear_in_place(&mut buf);
                        buf
                    }
                    other => {
                        if let Some(old) = other {
                            drop(old);
                            budget.release_bytes(plane);
                        }
                        match charge_and_make(budget, plane, || ops::srgb_to_linear_pixmap(layer)) {
                            Ok(buf) => buf,
                            Err(e) => {
                                drop(out);
                                budget.release_bytes(plane);
                                return Err(e);
                            }
                        }
                    }
                };
                out.composite_pixmap(&lin, 0, 0, 1.0, BlendMode::Normal);
                scratch = Some(lin);
            } else {
                out.composite_pixmap(layer, 0, 0, 1.0, BlendMode::Normal);
            }
        }
        if let Some(buf) = scratch {
            drop(buf);
            budget.release_bytes(plane);
        }
        if interp == ColorInterp::LinearRgb {
            ops::linear_to_srgb_in_place(&mut out);
        }
        self.retire_inputs(self.prim_idx, budget);
        self.add_live_plane();
        Ok(out)
    }

    fn ensure_input_ready(&mut self, inp: &FilterInput, budget: &mut CompileBudget) -> Result<(), SvgError> {
        if matches!(inp, FilterInput::SourceAlpha) && self.src_alpha.is_none() {
            let sa = charge_and_make(budget, self.plane_bytes, || {
                ops::source_alpha(&self.source_graphic)
            })?;
            self.add_live_plane();
            self.src_alpha = Some(Rc::new(sa));
        }
        Ok(())
    }

    fn resolve_slot(&self, inp: &FilterInput) -> Option<&Rc<Pixmap>> {
        match inp {
            FilterInput::SourceGraphic => None,
            FilterInput::SourceAlpha => self.src_alpha.as_ref(),
            FilterInput::Previous => self.last.as_ref(),
            FilterInput::Named(name) => {
                let key: &str = name;
                self.named.get(key).map(|e| &e.pm).or(self.last.as_ref())
            }
        }
    }

    /// Returns `Some(rc)` for a tracked filter plane, or `None` for the immutable `source_graphic`.
    fn resolve_input(&self, inp: &FilterInput) -> Option<Rc<Pixmap>> {
        self.resolve_slot(inp).map(Rc::clone)
    }

    fn borrow_input(&self, inp: &FilterInput) -> &Pixmap {
        self.resolve_slot(inp).map_or(&self.source_graphic, |rc| rc.as_ref())
    }

    fn prepare_single_input(
        &mut self,
        inp: &FilterInput,
        budget: &mut CompileBudget,
    ) -> Result<Option<Rc<Pixmap>>, SvgError> {
        self.ensure_input_ready(inp, budget)?;
        let resolved = self.resolve_input(inp);
        self.retire_inputs(self.prim_idx, budget);
        Ok(resolved)
    }

    /// Drops `last` and any `src_alpha` / `named` slots whose last reader is `<= idx`.
    /// Active inputs cloned beforehand via `resolve_input` stay alive, leaving uniquely-owned dead
    /// inputs at `strong_count == 1` for in-place reuse.
    fn retire_inputs(&mut self, idx: usize, budget: &mut CompileBudget) {
        let plane = self.plane_bytes;
        let extra = &mut self.extra_live_bytes;
        if let Some(prev) = self.last.take() {
            release_rc(prev, extra, plane, budget);
        }
        let drop_sa = self
            .liveness
            .as_ref()
            .is_some_and(|l| l.last_src_alpha.is_some_and(|last| last <= idx));
        if drop_sa {
            if let Some(sa) = self.src_alpha.take() {
                release_rc(sa, extra, plane, budget);
            }
        }
        if !self.named.is_empty() {
            let mut freed = 0u64;
            self.named.retain(|_, entry| {
                if entry.last_use <= idx {
                    if Rc::strong_count(&entry.pm) == 1 {
                        freed += 1;
                    }
                    false
                } else {
                    true
                }
            });
            let bytes = freed.saturating_mul(plane);
            if bytes > 0 {
                sub_live_bytes(extra, bytes, budget);
            }
        }
    }

    /// Unwraps `input` for in-place mutation when it is the sole remaining owner of a filter
    /// plane, detaching `plane_bytes` from `extra_live_bytes` (still charged in `budget`).
    /// Never unwraps `source_graphic` or any plane aliased by `named`, `src_alpha`, or a sibling operand.
    fn try_take_owned(&mut self, input: Option<Rc<Pixmap>>) -> Result<Pixmap, Option<Rc<Pixmap>>> {
        let Some(rc) = input else {
            return Err(None);
        };
        match Rc::try_unwrap(rc) {
            Ok(pm) => {
                debug_assert!(self.extra_live_bytes >= self.plane_bytes);
                self.extra_live_bytes = self.extra_live_bytes.saturating_sub(self.plane_bytes);
                Ok(pm)
            }
            Err(shared) => Err(Some(shared)),
        }
    }

    fn drop_input(&mut self, input: Option<Rc<Pixmap>>, budget: &mut CompileBudget) {
        if let Some(rc) = input {
            release_rc(rc, &mut self.extra_live_bytes, self.plane_bytes, budget);
        }
    }

    /// Returns a linear-RGB owned `Pixmap` whose `plane_bytes` charge is held by the caller,
    /// converting `input` in place when uniquely owned or allocating one plane otherwise.
    fn take_or_convert_linear(
        &mut self,
        input: Option<Rc<Pixmap>>,
        budget: &mut CompileBudget,
    ) -> Result<Pixmap, SvgError> {
        match self.try_take_owned(input) {
            Ok(mut pm) => {
                ops::srgb_to_linear_in_place(&mut pm);
                Ok(pm)
            }
            Err(shared) => {
                let res = charge_and_make(budget, self.plane_bytes, || {
                    ops::srgb_to_linear_pixmap(shared.as_deref().unwrap_or(&self.source_graphic))
                });
                self.drop_input(shared, budget);
                res
            }
        }
    }

    fn run_borrowed_input(
        &mut self,
        input: &FilterInput,
        budget: &mut CompileBudget,
        f: impl FnOnce(&Pixmap, &mut CompileBudget) -> Result<Pixmap, SvgError>,
    ) -> Result<Pixmap, SvgError> {
        let resolved = self.prepare_single_input(input, budget)?;
        let res = f(resolved.as_deref().unwrap_or(&self.source_graphic), budget);
        self.drop_input(resolved, budget);
        let out = res?;
        self.add_live_plane();
        Ok(out)
    }

    fn run_single_input_op(
        &mut self,
        input: &FilterInput,
        interp: ColorInterp,
        budget: &mut CompileBudget,
        op_srgb: impl FnOnce(&Pixmap) -> Result<Pixmap, SvgError>,
        op_in_place: impl FnOnce(&mut Pixmap),
    ) -> Result<Pixmap, SvgError> {
        let resolved = self.prepare_single_input(input, budget)?;
        let out = if interp == ColorInterp::LinearRgb {
            let mut lin = self.take_or_convert_linear(resolved, budget)?;
            op_in_place(&mut lin);
            ops::linear_to_srgb_in_place(&mut lin);
            lin
        } else {
            match self.try_take_owned(resolved) {
                Ok(mut pm) => {
                    op_in_place(&mut pm);
                    pm
                }
                Err(shared) => {
                    let res = charge_and_make(budget, self.plane_bytes, || {
                        op_srgb(shared.as_deref().unwrap_or(&self.source_graphic))
                    });
                    self.drop_input(shared, budget);
                    res?
                }
            }
        };
        self.add_live_plane();
        Ok(out)
    }

    fn run_dual_input_op(
        &mut self,
        in1: &FilterInput,
        in2: &FilterInput,
        interp: ColorInterp,
        op: DualOp,
        budget: &mut CompileBudget,
    ) -> Result<Pixmap, SvgError> {
        let plane = self.plane_bytes;
        self.ensure_input_ready(in1, budget)?;
        self.ensure_input_ready(in2, budget)?;
        let (r1, r2) = (self.resolve_input(in1), self.resolve_input(in2));
        self.retire_inputs(self.prim_idx, budget);
        let out = if interp == ColorInterp::LinearRgb {
            let a_lin = match self.take_or_convert_linear(r1, budget) {
                Ok(pm) => pm,
                Err(e) => {
                    self.drop_input(r2, budget);
                    return Err(e);
                }
            };
            let b_lin = match self.take_or_convert_linear(r2, budget) {
                Ok(pm) => pm,
                Err(e) => {
                    drop(a_lin);
                    budget.release_bytes(plane);
                    return Err(e);
                }
            };
            let mut out_lin = match op {
                DualOp::Blend(m) => {
                    let mut dst = b_lin;
                    ops::fe_blend_in_place(&a_lin, &mut dst, m);
                    drop(a_lin);
                    dst
                }
                DualOp::Composite(c) => {
                    let mut dst = a_lin;
                    ops::fe_composite_in_place(&mut dst, &b_lin, c);
                    drop(b_lin);
                    dst
                }
            };
            budget.release_bytes(plane);
            ops::linear_to_srgb_in_place(&mut out_lin);
            out_lin
        } else {
            let (target, other) = match op {
                DualOp::Blend(_) => (r2, r1),
                DualOp::Composite(_) => (r1, r2),
            };
            match self.try_take_owned(target) {
                Ok(mut dst) => {
                    let src = other.as_deref().unwrap_or(&self.source_graphic);
                    match op {
                        DualOp::Blend(m) => ops::fe_blend_in_place(src, &mut dst, m),
                        DualOp::Composite(c) => ops::fe_composite_in_place(&mut dst, src, c),
                    }
                    self.drop_input(other, budget);
                    dst
                }
                Err(target) => {
                    let (a, b) = match op {
                        DualOp::Blend(_) => (other, target),
                        DualOp::Composite(_) => (target, other),
                    };
                    let res = charge_and_make(budget, plane, || {
                        let pa = a.as_deref().unwrap_or(&self.source_graphic);
                        let pb = b.as_deref().unwrap_or(&self.source_graphic);
                        match op {
                            DualOp::Blend(m) => ops::fe_blend(pa, pb, m),
                            DualOp::Composite(c) => ops::fe_composite(pa, pb, c),
                        }
                    });
                    self.drop_input(a, budget);
                    self.drop_input(b, budget);
                    res?
                }
            }
        };
        self.add_live_plane();
        Ok(out)
    }

    fn store_result(&mut self, pm: Pixmap, result_name: Option<&'a str>, budget: &mut CompileBudget) {
        let (idx, plane, prim_len) = (self.prim_idx, self.plane_bytes, self.plan.prims.len());
        let retain_last = idx + 1 >= prim_len
            || self
                .liveness
                .as_ref()
                .is_none_or(|l| l.next_reads_prev.get(idx).copied().unwrap_or(true));
        let named_last_use = if result_name.is_some() {
            match &self.liveness {
                Some(l) => l.last_named_use.get(idx).copied().flatten(),
                None => Some(prim_len),
            }
        } else {
            None
        };
        if !retain_last && named_last_use.is_none() {
            drop(pm);
            sub_live_bytes(&mut self.extra_live_bytes, plane, budget);
            if let Some(prev) = self.last.take() {
                release_rc(prev, &mut self.extra_live_bytes, plane, budget);
            }
            return;
        }
        let rc = Rc::new(pm);
        if let (Some(name), Some(last_use)) = (result_name, named_last_use) {
            if let Some(old) = self.named.insert(name, NamedEntry { pm: Rc::clone(&rc), last_use }) {
                release_rc(old.pm, &mut self.extra_live_bytes, plane, budget);
            }
        }
        let next_last = if retain_last { Some(rc) } else { None };
        if let Some(prev) = std::mem::replace(&mut self.last, next_last) {
            release_rc(prev, &mut self.extra_live_bytes, plane, budget);
        }
    }
}
