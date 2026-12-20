//! Non-recursive fill/stroke path rasterization and paint compositing (solid, gradient, pattern spawn).

use crate::geom::Transform;

use crate::blit::gradient::{GradientLut, GradientSampler};
use crate::blit::mask::{clear_mask_rect, ensure_zeroed_mask, rasterize_path_mask_bounded};
use crate::blit::pattern::{PatternSampler, PreparedPattern};
use crate::blit::pixmap::{BlendMode, Pixmap, mul255, premul_rgba, scale_premul, src_over_pixel};
use crate::compile::{FillStyle, Paint, StrokeStyle};
use crate::limits::{CompileBudget, SvgError};
use crate::path_stroke::dash::{EmitDashResult, emit_dashed, measure_contours};
use crate::path_stroke::geom::transform_is_identity;
use crate::path_stroke::{PathBuf, Stroke, compute_resolution_scale};

use super::exec::{
    LayerFrame, PendingPatternDraw, RenderSession, ScratchPools, SecondPass, SessionCont,
};

#[allow(clippy::too_many_arguments)]
pub(super) fn run_fill_or_spawn<'a>(
    pm: &mut Pixmap,
    path: &'a PathBuf,
    dev_ctm: Transform,
    object_bbox: [f32; 4],
    fill: &'a FillStyle,
    crisp_edges: bool,
    vp: [f32; 2],
    current_color: [u8; 4],
    second_pass: Option<SecondPass<'a>>,
    pools: &mut ScratchPools,
    budget: &mut CompileBudget,
) -> Result<Option<RenderSession<'a>>, SvgError> {
    let dev_path = if transform_is_identity(&dev_ctm) {
        path
    } else {
        pools.dev_path.copy_from(path);
        if !pools.dev_path.transform_in_place(dev_ctm) {
            return Ok(None);
        }
        &pools.dev_path
    };
    let w = pm.width() as usize;
    let h = pm.height() as usize;
    let total = w * h;
    ensure_zeroed_mask(&mut pools.mask_buf, total);
    let Some(rect) = rasterize_path_mask_bounded(
        dev_path,
        fill.rule,
        w,
        h,
        crisp_edges,
        &mut pools.scratch,
        &mut pools.mask_buf[..total],
    ) else {
        return Ok(None);
    };
    let res = composite_or_spawn_pattern(
        pm,
        &pools.mask_buf[..total],
        rect,
        &fill.paint,
        fill.opacity,
        object_bbox,
        dev_ctm,
        vp,
        current_color,
        second_pass,
        &mut pools.grad_lut,
        budget,
    );
    clear_mask_rect(&mut pools.mask_buf[..total], w, rect);
    res
}

#[allow(clippy::too_many_arguments)]
pub(super) fn run_stroke_or_spawn<'a>(
    pm: &mut Pixmap,
    path: &'a PathBuf,
    dev_ctm: Transform,
    object_bbox: [f32; 4],
    st: &'a StrokeStyle,
    crisp_edges: bool,
    vp: [f32; 2],
    current_color: [u8; 4],
    stroke_scale: f32,
    second_pass: Option<SecondPass<'a>>,
    pools: &mut ScratchPools,
    budget: &mut CompileBudget,
) -> Result<Option<RenderSession<'a>>, SvgError> {
    let effective_width = if st.non_scaling {
        st.width
    } else {
        st.width * stroke_scale
    };
    if !effective_width.is_finite() || effective_width <= 0.0 {
        return Ok(None);
    }
    let stroke_spec = Stroke {
        width: effective_width,
        miter_limit: st.miter_limit,
        cap: st.cap,
        join: st.join,
    };
    let (src_path, res_scale, post_tf) = if st.non_scaling {
        if transform_is_identity(&dev_ctm) {
            (path, 1.0f32, Transform::IDENTITY)
        } else {
            pools.dev_path.copy_from(path);
            if !pools.dev_path.transform_in_place(dev_ctm) {
                return Ok(None);
            }
            (&pools.dev_path, 1.0f32, Transform::IDENTITY)
        }
    } else {
        (path, compute_resolution_scale(&dev_ctm), dev_ctm)
    };
    let to_stroke: &PathBuf = if !st.dasharray.is_empty() {
        let mut seg_budget = 65_536usize;
        if measure_contours(src_path, res_scale, &mut seg_budget, &mut pools.dash_scratch)
            .is_some()
        {
            let intervals: &[f32] = if st.dasharray.len() % 2 == 0 {
                &st.dasharray
            } else {
                pools.dash_intervals.clear();
                pools.dash_intervals.extend_from_slice(&st.dasharray);
                pools.dash_intervals.extend_from_within(..);
                &pools.dash_intervals
            };
            match emit_dashed(
                &mut pools.dash_scratch,
                intervals,
                st.dashoffset,
                65_536,
                &mut pools.dashed_out,
            ) {
                EmitDashResult::Dashed => &pools.dashed_out,
                EmitDashResult::Empty | EmitDashResult::BudgetExceeded => return Ok(None),
            }
        } else {
            src_path
        }
    } else {
        src_path
    };

    if !pools
        .stroker
        .stroke_into(to_stroke, &stroke_spec, res_scale, &mut pools.stroke_out)
    {
        return Ok(None);
    }
    if !pools.stroke_out.transform_in_place(post_tf) {
        return Ok(None);
    }
    let w = pm.width() as usize;
    let h = pm.height() as usize;
    let total = w * h;
    ensure_zeroed_mask(&mut pools.mask_buf, total);
    let Some(rect) = rasterize_path_mask_bounded(
        &pools.stroke_out,
        crate::aaa::Rule::NonZero,
        w,
        h,
        crisp_edges,
        &mut pools.scratch,
        &mut pools.mask_buf[..total],
    ) else {
        return Ok(None);
    };
    let res = composite_or_spawn_pattern(
        pm,
        &pools.mask_buf[..total],
        rect,
        &st.paint,
        st.opacity,
        object_bbox,
        dev_ctm,
        vp,
        current_color,
        second_pass,
        &mut pools.grad_lut,
        budget,
    );
    clear_mask_rect(&mut pools.mask_buf[..total], w, rect);
    res
}

#[allow(clippy::too_many_arguments)]
fn composite_or_spawn_pattern<'a>(
    pm: &mut Pixmap,
    mask: &[u8],
    rect: [u32; 4],
    paint: &'a Paint,
    opacity: f32,
    object_bbox: [f32; 4],
    dev_ctm: Transform,
    vp: [f32; 2],
    current_color: [u8; 4],
    second_pass: Option<SecondPass<'a>>,
    grad_lut: &mut Option<Box<GradientLut>>,
    budget: &mut CompileBudget,
) -> Result<Option<RenderSession<'a>>, SvgError> {
    let w = pm.width();
    let h = pm.height();
    let x0 = rect[0].min(w);
    let y0 = rect[1].min(h);
    let x1 = rect[2].min(w);
    let y1 = rect[3].min(h);
    if x1 <= x0 || y1 <= y0 {
        return Ok(None);
    }
    let op_u8 = (opacity.clamp(0.0, 1.0) * 255.0).round() as u8;
    if op_u8 == 0 {
        return Ok(None);
    }
    let w_usize = w as usize;
    let (x0_u, x1_u) = (x0 as usize, x1 as usize);

    match paint {
        Paint::CurrentColor | Paint::Solid(_) => {
            let mut col = match paint {
                Paint::CurrentColor => current_color,
                Paint::Solid(c) => *c,
                _ => unreachable!(),
            };
            if op_u8 < 255 {
                col[3] = mul255(col[3], u16::from(op_u8));
            }
            if col[3] == 0 {
                return Ok(None);
            }
            let premul = premul_rgba(col[0], col[1], col[2], col[3]);
            let data = pm.data_mut();
            for y in y0 as usize..y1 as usize {
                let row = y * w_usize;
                for (dst, &cov) in data[(row + x0_u) * 4..(row + x1_u) * 4]
                    .chunks_exact_mut(4)
                    .zip(&mask[row + x0_u..row + x1_u])
                {
                    if cov == 0 {
                        continue;
                    }
                    src_over_pixel(dst, scale_premul(premul, cov));
                }
            }
            Ok(None)
        }
        Paint::Gradient(gdef) => {
            let Some(sampler) = GradientSampler::new(
                gdef,
                object_bbox,
                dev_ctm,
                opacity,
                current_color,
                vp,
                grad_lut,
            ) else {
                return Ok(None);
            };
            let data = pm.data_mut();
            for y in y0..y1 {
                let row = (y as usize) * w_usize;
                for x in x0..x1 {
                    let cov = mask[row + x as usize];
                    if cov == 0 {
                        continue;
                    }
                    let sp = scale_premul(sampler.sample(x, y), cov);
                    let idx = (row + x as usize) * 4;
                    src_over_pixel(&mut data[idx..idx + 4], sp);
                }
            }
            Ok(None)
        }
        Paint::Pattern(pat) => {
            let Some(prep) = PreparedPattern::prepare(pat, dev_ctm, opacity, budget)? else {
                return Ok(None);
            };
            let Some(tile_pm) = Pixmap::new(prep.pw, prep.ph) else {
                budget.release_bytes(prep.charged_bytes);
                return Ok(None);
            };
            let dirty_rect = [x0, y0, x1, y1];
            let sub_w = x1_u - x0_u;
            let sub_h = (y1 - y0) as usize;
            let sub_len = sub_w * sub_h;
            let mask_bytes = sub_len as u64;
            if let Err(e) = budget.charge_bytes(mask_bytes) {
                budget.release_bytes(prep.charged_bytes);
                return Err(e);
            }
            let tile_tf = prep.tile_root_tf;
            let tile_vp = [prep.tile_w, prep.tile_h];
            let tile_charge = prep.charged_bytes;
            let mut saved_mask = Vec::with_capacity(sub_len);
            for y in y0 as usize..y1 as usize {
                let row = y * w_usize;
                saved_mask.extend_from_slice(&mask[row + x0_u..row + x1_u]);
            }
            Ok(Some(RenderSession {
                cmds: &pat.cmds,
                pc: 0,
                root_tf: tile_tf,
                vp: tile_vp,
                stack: vec![LayerFrame {
                    pixmap: tile_pm,
                    charged_bytes: tile_charge,
                    origin: [0, 0],
                    layer_tf: tile_tf,
                    opacity: 1.0,
                    blend_mode: BlendMode::Normal,
                    rect_clip: None,
                    clip: None,
                    mask: None,
                    filter: None,
                }],
                skip_depth: 0,
                cont: SessionCont::FinishPattern(PendingPatternDraw {
                    prepared: prep,
                    mask: saved_mask,
                    mask_bytes,
                    rect: dirty_rect,
                    second_pass,
                }),
            }))
        }
    }
}

pub(super) fn composite_pattern_mask(
    pm: &mut Pixmap,
    mask: &[u8],
    rect: [u32; 4],
    sampler: &PatternSampler,
) {
    let w = pm.width();
    let h = pm.height();
    let x0 = rect[0].min(w);
    let y0 = rect[1].min(h);
    let x1 = rect[2].min(w);
    let y1 = rect[3].min(h);
    if x1 <= x0 || y1 <= y0 {
        return;
    }
    let raw_sub_w = (rect[2] - rect[0]) as usize;
    let Some(last_row) = ((y1 - y0 - 1) as usize).checked_mul(raw_sub_w) else {
        return;
    };
    let Some(needed) = last_row.checked_add((x1 - x0) as usize) else {
        return;
    };
    if mask.len() < needed {
        return;
    }
    let w_usize = w as usize;
    let data = pm.data_mut();
    for y in y0..y1 {
        let pm_row = (y as usize) * w_usize;
        let sub_row = (y - y0) as usize * raw_sub_w;
        for x in x0..x1 {
            let cov = mask[sub_row + (x - x0) as usize];
            if cov == 0 {
                continue;
            }
            let sp = scale_premul(sampler.sample(x, y), cov);
            let idx = (pm_row + x as usize) * 4;
            src_over_pixel(&mut data[idx..idx + 4], sp);
        }
    }
}
