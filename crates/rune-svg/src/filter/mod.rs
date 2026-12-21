//! Non-recursive, budget-accounted SVG `<filter>` execution state machine supporting
//! `sRGB` / `linearRGB` color interpolation and cooperative `<feImage>` sub-rendering.

pub(crate) mod blur;
pub(crate) mod ops;
pub(crate) mod parse;
#[cfg(test)]
mod tests;

use std::collections::HashMap;

use crate::geom::Transform;

use crate::blit::pixmap::{BlendMode, Pixmap};
use crate::compile::defs::Units;
use crate::compile::shapes::concat_tf;
use crate::compile::{ColorInterp, DrawCmd, FilterInput, FilterPlan, FilterPrimKind};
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
fn sanitize_unit_scale(v: f64) -> f32 {
    if v.is_finite() && v > 0.0 {
        v.min(f64::from(f32::MAX)) as f32
    } else {
        0.0
    }
}

#[inline]
fn scale_blur(std_dev: f32, unit_scale: f32) -> f32 {
    (f64::from(std_dev.max(0.0)) * f64::from(unit_scale)).min(f64::from(f32::MAX)) as f32
}

#[inline]
fn scale_offset(delta: f32, unit_scale: f32) -> f32 {
    (f64::from(delta) * f64::from(unit_scale))
        .clamp(f64::from(f32::MIN), f64::from(f32::MAX)) as f32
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

/// Heap-allocated iterative filter execution state with exact live-byte accounting.
pub(crate) struct FilterExecState<'a> {
    plan: &'a FilterPlan,
    prim_idx: usize,
    layer_tf: Transform,
    vp: [f32; 2],
    unit_sx: f32,
    unit_sy: f32,
    /// Original source graphic (its byte charge is owned by the enclosing `LayerFrame` until finish).
    source_graphic: Pixmap,
    /// Lazily allocated `SourceAlpha` buffer (charged on creation, released on drop/finish).
    src_alpha: Option<Pixmap>,
    /// Named primitive result buffers (each charged when inserted, released on overwrite/finish).
    /// Uses `std::collections::HashMap` (SipHash) because `result` keys come from untrusted SVG.
    named: HashMap<Box<str>, Pixmap>,
    /// Last primitive's result (`None` before primitive 0; charged once allocated).
    last: Option<Pixmap>,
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
            extra_live_bytes: 0,
            plane_bytes,
        }
    }

    /// Releases all extra filter working buffers on error unwind.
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
        let Some(prim) = self.plan.prims.get(self.prim_idx) else {
            self.release_all_extra(budget);
            return Err(SvgError::new("SVG filter sub-render index out of range"));
        };
        let prim_result = prim.result.as_deref();
        if let Err(e) = self.store_result(pm, prim_result, budget) {
            self.release_all_extra(budget);
            return Err(e);
        }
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
                // Finish: transfer the single final pixmap's charge to caller and release all other buffers.
                let final_pm = match self.last.take() {
                    Some(pm) => {
                        // `last` accounts for `plane` inside `extra_live_bytes`, while `source_graphic`
                        // accounts for `plane` in the caller's `LayerFrame`. Releasing all `extra_live_bytes`
                        // leaves exactly `plane` charged on the caller's `LayerFrame` for `final_pm`!
                        self.release_all_extra(budget);
                        pm
                    }
                    None => {
                        self.release_all_extra(budget);
                        self.source_graphic
                    }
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
        let w = self.source_graphic.width();
        let h = self.source_graphic.height();
        let plane = self.plane_bytes;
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
        }

        while self.prim_idx < prims.len() {
            budget.charge_resource_ref(1)?;
            let prim = &prims[self.prim_idx];
            let interp = prim.interp;
            let result_name = prim.result.as_deref();

            let pm = match &prim.kind {
                FilterPrimKind::Image { pixmap: None, cmds } if !cmds.is_empty() => {
                    return Ok(Some(FilterStep::NeedSubRender {
                        cmds,
                        width: w,
                        height: h,
                        layer_tf: self.layer_tf,
                        vp: self.vp,
                    }));
                }
                FilterPrimKind::Image { pixmap, .. } => {
                    budget.charge_bytes(plane)?;
                    self.extra_live_bytes = self.extra_live_bytes.saturating_add(plane);
                    let mut out = blur::try_new_pixmap(w, h)?;
                    if let Some(pm) = pixmap {
                        out.composite_pixmap(pm, 0, 0, 1.0, BlendMode::Normal);
                    }
                    out
                }
                FilterPrimKind::GaussianBlur { input, std_x, std_y } => {
                    if !std_x.is_finite() || !std_y.is_finite() {
                        return Err(SvgError::new("SVG blur stdDeviation is non-finite"));
                    }
                    let (sx, sy) = (scale_blur(*std_x, self.unit_sx), scale_blur(*std_y, self.unit_sy));
                    self.ensure_input_ready(input, budget)?;
                    let out = if interp == ColorInterp::LinearRgb {
                        let lin = charge_and_make(budget, plane, || {
                            ops::srgb_to_linear_pixmap(self.borrow_input(input))
                        })?;
                        let mut blurred = blur::gaussian_blur_owned(lin, sx, sy, budget)?;
                        ops::linear_to_srgb_in_place(&mut blurred);
                        blurred
                    } else if matches!(input, FilterInput::Previous) {
                        match self.last.take() {
                            Some(prev) => {
                                // `self.last` holds an unaliased owned `Pixmap` (named entries
                                // store clones) and is immediately replaced on `Ok`; detach its
                                // charge before transferring ownership to `gaussian_blur_owned`.
                                debug_assert!(self.extra_live_bytes >= plane);
                                self.extra_live_bytes = self.extra_live_bytes.saturating_sub(plane);
                                blur::gaussian_blur_owned(prev, sx, sy, budget)?
                            }
                            None => blur::gaussian_blur(&self.source_graphic, sx, sy, budget)?,
                        }
                    } else {
                        blur::gaussian_blur(self.borrow_input(input), sx, sy, budget)?
                    };
                    self.extra_live_bytes = self.extra_live_bytes.saturating_add(plane);
                    out
                }
                FilterPrimKind::DropShadow {
                    input,
                    dx,
                    dy,
                    std_x,
                    std_y,
                    color,
                } => {
                    if !dx.is_finite() || !dy.is_finite() || !std_x.is_finite() || !std_y.is_finite() {
                        return Err(SvgError::new("SVG drop-shadow parameter is non-finite"));
                    }
                    let (odx, ody) = (scale_offset(*dx, self.unit_sx), scale_offset(*dy, self.unit_sy));
                    let (sx, sy) = (scale_blur(*std_x, self.unit_sx), scale_blur(*std_y, self.unit_sy));
                    let col = *color;
                    self.ensure_input_ready(input, budget)?;
                    let inp_ref = self.borrow_input(input);
                    let out = blur::drop_shadow(inp_ref, odx, ody, sx, sy, col, budget)?;
                    self.extra_live_bytes = self.extra_live_bytes.saturating_add(plane);
                    out
                }
                FilterPrimKind::Offset { input, dx, dy } => {
                    if !dx.is_finite() || !dy.is_finite() {
                        return Err(SvgError::new("SVG offset parameter is non-finite"));
                    }
                    let (odx, ody) = (scale_offset(*dx, self.unit_sx), scale_offset(*dy, self.unit_sy));
                    self.ensure_input_ready(input, budget)?;
                    budget.charge_bytes(plane)?;
                    self.extra_live_bytes = self.extra_live_bytes.saturating_add(plane);
                    ops::fe_offset(self.borrow_input(input), odx, ody)?
                }
                FilterPrimKind::Flood { color } => {
                    let col = *color;
                    budget.charge_bytes(plane)?;
                    self.extra_live_bytes = self.extra_live_bytes.saturating_add(plane);
                    ops::fe_flood(w, h, col)?
                }
                FilterPrimKind::ColorMatrix { input, op } => {
                    self.ensure_input_ready(input, budget)?;
                    self.run_single_input_op(
                        input,
                        interp,
                        budget,
                        |p| ops::fe_color_matrix(p, op),
                        |p| ops::fe_color_matrix_in_place(p, op),
                    )?
                }
                FilterPrimKind::Blend { in1, in2, mode } => {
                    let m = *mode;
                    self.ensure_input_ready(in1, budget)?;
                    self.ensure_input_ready(in2, budget)?;
                    self.run_dual_input_op(
                        in1,
                        in2,
                        interp,
                        budget,
                        |a, b| ops::fe_blend(a, b, m),
                        |a, mut b| {
                            ops::fe_blend_in_place(&a, &mut b, m);
                            drop(a);
                            b
                        },
                    )?
                }
                FilterPrimKind::Composite { in1, in2, op } => {
                    let o = *op;
                    self.ensure_input_ready(in1, budget)?;
                    self.ensure_input_ready(in2, budget)?;
                    self.run_dual_input_op(
                        in1,
                        in2,
                        interp,
                        budget,
                        |a, b| ops::fe_composite(a, b, o),
                        |mut a, b| {
                            ops::fe_composite_in_place(&mut a, &b, o);
                            drop(b);
                            a
                        },
                    )?
                }
                FilterPrimKind::Merge { inputs } => {
                    for inp in inputs {
                        self.ensure_input_ready(inp, budget)?;
                    }
                    budget.charge_bytes(plane)?;
                    self.extra_live_bytes = self.extra_live_bytes.saturating_add(plane);
                    let mut out = blur::try_new_pixmap(w, h)?;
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
                                    charge_and_make(budget, plane, || {
                                        ops::srgb_to_linear_pixmap(layer)
                                    })?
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
                    out
                }
            };

            self.store_result(pm, result_name, budget)?;
            self.prim_idx += 1;
        }
        Ok(None)
    }

    fn ensure_input_ready(
        &mut self,
        inp: &FilterInput,
        budget: &mut CompileBudget,
    ) -> Result<(), SvgError> {
        if matches!(inp, FilterInput::SourceAlpha) && self.src_alpha.is_none() {
            budget.charge_bytes(self.plane_bytes)?;
            self.extra_live_bytes = self.extra_live_bytes.saturating_add(self.plane_bytes);
            self.src_alpha = Some(ops::source_alpha(&self.source_graphic)?);
        }
        Ok(())
    }

    fn borrow_input(&self, inp: &FilterInput) -> &Pixmap {
        match inp {
            FilterInput::SourceGraphic => &self.source_graphic,
            FilterInput::SourceAlpha => self.src_alpha.as_ref().unwrap_or(&self.source_graphic),
            FilterInput::Previous => self.last.as_ref().unwrap_or(&self.source_graphic),
            FilterInput::Named(name) => self
                .named
                .get(name)
                .or(self.last.as_ref())
                .unwrap_or(&self.source_graphic),
        }
    }

    fn run_single_input_op(
        &mut self,
        input: &FilterInput,
        interp: ColorInterp,
        budget: &mut CompileBudget,
        op_srgb: impl FnOnce(&Pixmap) -> Result<Pixmap, SvgError>,
        op_in_place: impl FnOnce(&mut Pixmap),
    ) -> Result<Pixmap, SvgError> {
        let plane = self.plane_bytes;
        let out = if interp == ColorInterp::LinearRgb {
            let mut lin = charge_and_make(budget, plane, || {
                ops::srgb_to_linear_pixmap(self.borrow_input(input))
            })?;
            op_in_place(&mut lin);
            ops::linear_to_srgb_in_place(&mut lin);
            lin
        } else {
            charge_and_make(budget, plane, || op_srgb(self.borrow_input(input)))?
        };
        self.extra_live_bytes = self.extra_live_bytes.saturating_add(plane);
        Ok(out)
    }

    fn run_dual_input_op(
        &mut self,
        in1: &FilterInput,
        in2: &FilterInput,
        interp: ColorInterp,
        budget: &mut CompileBudget,
        op_srgb: impl FnOnce(&Pixmap, &Pixmap) -> Result<Pixmap, SvgError>,
        op_in_place: impl FnOnce(Pixmap, Pixmap) -> Pixmap,
    ) -> Result<Pixmap, SvgError> {
        let plane = self.plane_bytes;
        let out = if interp == ColorInterp::LinearRgb {
            let a_lin = charge_and_make(budget, plane, || {
                ops::srgb_to_linear_pixmap(self.borrow_input(in1))
            })?;
            let b_lin = match charge_and_make(budget, plane, || {
                ops::srgb_to_linear_pixmap(self.borrow_input(in2))
            }) {
                Ok(pm) => pm,
                Err(e) => {
                    drop(a_lin);
                    budget.release_bytes(plane);
                    return Err(e);
                }
            };
            let mut out_lin = op_in_place(a_lin, b_lin);
            budget.release_bytes(plane);
            ops::linear_to_srgb_in_place(&mut out_lin);
            out_lin
        } else {
            charge_and_make(budget, plane, || {
                op_srgb(self.borrow_input(in1), self.borrow_input(in2))
            })?
        };
        self.extra_live_bytes = self.extra_live_bytes.saturating_add(plane);
        Ok(out)
    }

    fn store_result(
        &mut self,
        pm: Pixmap,
        result_name: Option<&str>,
        budget: &mut CompileBudget,
    ) -> Result<(), SvgError> {
        let plane = self.plane_bytes;
        if let Some(name) = result_name {
            if let Some(slot) = self.named.get_mut(name) {
                *slot = pm.clone();
            } else {
                budget.charge_bytes(plane)?;
                self.extra_live_bytes = self.extra_live_bytes.saturating_add(plane);
                self.named.insert(name.into(), pm.clone());
            }
        }
        // Release previous `self.last` if one was stored.
        if self.last.replace(pm).is_some() {
            self.extra_live_bytes = self.extra_live_bytes.saturating_sub(plane);
            budget.release_bytes(plane);
        }
        Ok(())
    }
}