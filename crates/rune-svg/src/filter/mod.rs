//! Non-recursive, budget-accounted SVG `<filter>` execution state machine supporting
//! `sRGB` / `linearRGB` color interpolation and cooperative `<feImage>` sub-rendering.

pub(crate) mod blur;
pub(crate) mod ops;
pub(crate) mod parse;

use rune_core::HashMap as FxHashMap;
use crate::geom::Transform;

use crate::blit::pixmap::{BlendMode, Pixmap};
use crate::compile::defs::Units;
use crate::compile::shapes::{concat_tf, tf_scale};
use crate::compile::{ColorInterp, DrawCmd, FilterInput, FilterPlan, FilterPrimKind};
use crate::limits::{CompileBudget, SvgError};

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
    named: FxHashMap<Box<str>, Pixmap>,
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
        let (sx, sy) = tf_scale(concat_tf(layer_tf, plan.owner_ctm));
        let (unit_sx, unit_sy) = match (plan.primitive_units, plan.owner_bbox) {
            (Units::ObjectBoundingBox, Some(b)) => (
                sx * (b[2] - b[0]).max(0.0),
                sy * (b[3] - b[1]).max(0.0),
            ),
            _ => (sx, sy),
        };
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
            named: FxHashMap::default(),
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
        let prim_result = self.plan.prims[self.prim_idx].result.clone();
        self.store_result(pm, prim_result.as_deref(), budget)?;
        self.prim_idx += 1;
        Ok(())
    }

    /// Steps the filter graph iteratively until either a `<feImage>` sub-render is needed or
    /// the filter completes.
    pub(crate) fn step(
        mut self: Box<Self>,
        budget: &mut CompileBudget,
    ) -> Result<Result<Pixmap, (Box<Self>, FilterStep<'a>)>, SvgError> {
        let w = self.source_graphic.width();
        let h = self.source_graphic.height();
        let plane = self.plane_bytes;

        while self.prim_idx < self.plan.prims.len() {
            let prim = &self.plan.prims[self.prim_idx];
            let interp = prim.interp;
            let result_name = prim.result.clone();

            let res_pm: Result<Pixmap, SvgError> = match &prim.kind {
                FilterPrimKind::Image { pixmap: None, cmds } if !cmds.is_empty() => {
                    let step = FilterStep::NeedSubRender {
                        cmds,
                        width: w,
                        height: h,
                        layer_tf: self.layer_tf,
                        vp: self.vp,
                    };
                    return Ok(Err((self, step)));
                }
                FilterPrimKind::Image { pixmap, .. } => {
                    budget.charge_bytes(plane).and_then(|_| {
                        self.extra_live_bytes += plane;
                        let mut out = Pixmap::new(w, h)
                            .ok_or_else(|| SvgError::new("SVG filter buffer is empty"))?;
                        if let Some(pm) = pixmap {
                            out.composite_pixmap(pm, 0, 0, 1.0, BlendMode::Normal);
                        }
                        Ok(out)
                    })
                }
                FilterPrimKind::GaussianBlur { input, std_x, std_y } => {
                    let (sx, sy) = (*std_x * self.unit_sx, *std_y * self.unit_sy);
                    self.ensure_input_ready(input, budget)?;
                    let inp_ref = self.borrow_input(input);
                    let res = if interp == ColorInterp::LinearRgb {
                        budget.charge_bytes(plane)?;
                        let lin = ops::srgb_to_linear_pixmap(inp_ref);
                        let blurred = blur::gaussian_blur(&lin, sx, sy, budget);
                        drop(lin);
                        budget.release_bytes(plane);
                        let blurred = blurred?;
                        budget.charge_bytes(plane)?;
                        let srgb = ops::linear_to_srgb_pixmap(&blurred);
                        drop(blurred);
                        budget.release_bytes(plane);
                        Ok(srgb)
                    } else {
                        blur::gaussian_blur(inp_ref, sx, sy, budget)
                    };
                    if res.is_ok() {
                        self.extra_live_bytes += plane;
                    }
                    res
                }
                FilterPrimKind::DropShadow {
                    input,
                    dx,
                    dy,
                    std_x,
                    std_y,
                    color,
                } => {
                    let (odx, ody) = (*dx * self.unit_sx, *dy * self.unit_sy);
                    let (sx, sy) = (*std_x * self.unit_sx, *std_y * self.unit_sy);
                    let col = *color;
                    self.ensure_input_ready(input, budget)?;
                    let inp_ref = self.borrow_input(input);
                    let res = blur::drop_shadow(inp_ref, odx, ody, sx, sy, col, budget);
                    if res.is_ok() {
                        self.extra_live_bytes += plane;
                    }
                    res
                }
                FilterPrimKind::Offset { input, dx, dy } => {
                    let (odx, ody) = (*dx * self.unit_sx, *dy * self.unit_sy);
                    self.ensure_input_ready(input, budget)?;
                    budget.charge_bytes(plane).map(|_| {
                        self.extra_live_bytes += plane;
                        ops::fe_offset(self.borrow_input(input), odx, ody)
                    })
                }
                FilterPrimKind::Flood { color } => {
                    let col = *color;
                    budget.charge_bytes(plane).and_then(|_| {
                        self.extra_live_bytes += plane;
                        ops::fe_flood(w, h, col)
                            .ok_or_else(|| SvgError::new("SVG filter buffer is empty"))
                    })
                }
                FilterPrimKind::ColorMatrix { input, op } => {
                    self.ensure_input_ready(input, budget)?;
                    self.run_single_input_op(input, interp, budget, |p| ops::fe_color_matrix(p, op))
                }
                FilterPrimKind::Blend { in1, in2, mode } => {
                    let m = *mode;
                    self.ensure_input_ready(in1, budget)?;
                    self.ensure_input_ready(in2, budget)?;
                    self.run_dual_input_op(in1, in2, interp, budget, |a, b| ops::fe_blend(a, b, m))
                }
                FilterPrimKind::Composite { in1, in2, op } => {
                    let o = *op;
                    self.ensure_input_ready(in1, budget)?;
                    self.ensure_input_ready(in2, budget)?;
                    self.run_dual_input_op(in1, in2, interp, budget, |a, b| {
                        ops::fe_composite(a, b, o)
                    })
                }
                FilterPrimKind::Merge { inputs } => {
                    for inp in inputs {
                        self.ensure_input_ready(inp, budget)?;
                    }
                    budget.charge_bytes(plane).and_then(|_| {
                        let mut out = Pixmap::new(w, h)
                            .ok_or_else(|| SvgError::new("SVG filter buffer is empty"))?;
                        for inp in inputs {
                            let layer = self.borrow_input(inp);
                            if interp == ColorInterp::LinearRgb {
                                budget.charge_bytes(plane)?;
                                let lin = ops::srgb_to_linear_pixmap(layer);
                                out.composite_pixmap(&lin, 0, 0, 1.0, BlendMode::Normal);
                                drop(lin);
                                budget.release_bytes(plane);
                            } else {
                                out.composite_pixmap(layer, 0, 0, 1.0, BlendMode::Normal);
                            }
                        }
                        if interp == ColorInterp::LinearRgb {
                            budget.charge_bytes(plane)?;
                            let srgb = ops::linear_to_srgb_pixmap(&out);
                            drop(out);
                            budget.release_bytes(plane);
                            out = srgb;
                        }
                        self.extra_live_bytes += plane;
                        Ok(out)
                    })
                }
            };

            let pm = match res_pm {
                Ok(pm) => pm,
                Err(e) => {
                    self.release_all_extra(budget);
                    return Err(e);
                }
            };
            if let Err(e) = self.store_result(pm, result_name.as_deref(), budget) {
                self.release_all_extra(budget);
                return Err(e);
            }
            self.prim_idx += 1;
        }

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

    fn ensure_input_ready(
        &mut self,
        inp: &FilterInput,
        budget: &mut CompileBudget,
    ) -> Result<(), SvgError> {
        if matches!(inp, FilterInput::SourceAlpha) && self.src_alpha.is_none() {
            budget.charge_bytes(self.plane_bytes)?;
            self.extra_live_bytes += self.plane_bytes;
            self.src_alpha = Some(ops::source_alpha(&self.source_graphic));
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

    fn run_single_input_op<F>(
        &mut self,
        input: &FilterInput,
        interp: ColorInterp,
        budget: &mut CompileBudget,
        op: F,
    ) -> Result<Pixmap, SvgError>
    where
        F: FnOnce(&Pixmap) -> Pixmap,
    {
        let plane = self.plane_bytes;
        let out = if interp == ColorInterp::LinearRgb {
            budget.charge_bytes(plane)?;
            let lin = ops::srgb_to_linear_pixmap(self.borrow_input(input));
            if let Err(e) = budget.charge_bytes(plane) {
                drop(lin);
                budget.release_bytes(plane);
                return Err(e);
            }
            let out_lin = op(&lin);
            drop(lin);
            budget.release_bytes(plane);
            if let Err(e) = budget.charge_bytes(plane) {
                drop(out_lin);
                budget.release_bytes(plane);
                return Err(e);
            }
            let srgb = ops::linear_to_srgb_pixmap(&out_lin);
            drop(out_lin);
            budget.release_bytes(plane);
            srgb
        } else {
            budget.charge_bytes(plane)?;
            op(self.borrow_input(input))
        };
        self.extra_live_bytes += plane;
        Ok(out)
    }

    fn run_dual_input_op<F>(
        &mut self,
        in1: &FilterInput,
        in2: &FilterInput,
        interp: ColorInterp,
        budget: &mut CompileBudget,
        op: F,
    ) -> Result<Pixmap, SvgError>
    where
        F: FnOnce(&Pixmap, &Pixmap) -> Pixmap,
    {
        let plane = self.plane_bytes;
        let out = if interp == ColorInterp::LinearRgb {
            budget.charge_bytes(plane)?;
            let a_lin = ops::srgb_to_linear_pixmap(self.borrow_input(in1));
            if let Err(e) = budget.charge_bytes(plane) {
                drop(a_lin);
                budget.release_bytes(plane);
                return Err(e);
            }
            let b_lin = ops::srgb_to_linear_pixmap(self.borrow_input(in2));
            if let Err(e) = budget.charge_bytes(plane) {
                drop(a_lin);
                drop(b_lin);
                budget.release_bytes(plane * 2);
                return Err(e);
            }
            let out_lin = op(&a_lin, &b_lin);
            drop(a_lin);
            drop(b_lin);
            budget.release_bytes(plane * 2);
            if let Err(e) = budget.charge_bytes(plane) {
                drop(out_lin);
                budget.release_bytes(plane);
                return Err(e);
            }
            let srgb = ops::linear_to_srgb_pixmap(&out_lin);
            drop(out_lin);
            budget.release_bytes(plane);
            srgb
        } else {
            budget.charge_bytes(plane)?;
            op(self.borrow_input(in1), self.borrow_input(in2))
        };
        self.extra_live_bytes += plane;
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
            let replacing = self.named.contains_key(name);
            if !replacing {
                budget.charge_bytes(plane)?;
                self.extra_live_bytes += plane;
            }
            self.named.insert(name.into(), pm.clone());
        }
        // Release previous `self.last` if one was stored.
        if self.last.replace(pm).is_some() {
            self.extra_live_bytes = self.extra_live_bytes.saturating_sub(plane);
            budget.release_bytes(plane);
        }
        Ok(())
    }
}