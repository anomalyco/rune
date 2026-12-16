//! Non-recursive fill/stroke path rasterization and paint compositing (solid, gradient, pattern spawn).

use crate::geom::Transform;

use crate::blit::gradient::GradientSampler;
use crate::blit::mask::rasterize_path_mask;
use crate::blit::pattern::{PatternSampler, PreparedPattern};
use crate::blit::pixmap::{BlendMode, Pixmap, mul255, premul_rgba, scale_premul, src_over_pixel};
use crate::compile::{FillStyle, Paint, StrokeStyle};
use crate::limits::{CompileBudget, SvgError};
use crate::path_stroke::dash::{EmitDashResult, emit_dashed, measure_contours};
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
    let mut dev_path = path.clone();
    if !dev_path.transform_in_place(dev_ctm) {
        return Ok(None);
    }
    let w = pm.width() as usize;
    let h = pm.height() as usize;
    pools.mask_buf.resize(w * h, 0);
    rasterize_path_mask(
        &dev_path,
        fill.rule,
        w,
        h,
        crisp_edges,
        &mut pools.scratch,
        &mut pools.mask_buf,
    );
    composite_or_spawn_pattern(
        pm,
        &pools.mask_buf,
        &fill.paint,
        fill.opacity,
        object_bbox,
        dev_ctm,
        vp,
        current_color,
        second_pass,
        budget,
    )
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
    let mut work_path;
    let (src_path, res_scale, post_tf) = if st.non_scaling {
        work_path = path.clone();
        if !work_path.transform_in_place(dev_ctm) {
            return Ok(None);
        }
        (&work_path, 1.0f32, Transform::IDENTITY)
    } else {
        (path, compute_resolution_scale(&dev_ctm), dev_ctm)
    };
    let to_stroke: &PathBuf = if !st.dasharray.is_empty() {
        let mut intervals = st.dasharray.clone();
        if intervals.len() % 2 == 1 {
            intervals.extend_from_within(..);
        }
        let mut seg_budget = 65_536usize;
        if measure_contours(src_path, res_scale, &mut seg_budget, &mut pools.dash_scratch)
            .is_some()
        {
            match emit_dashed(
                &mut pools.dash_scratch,
                &intervals,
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
    pools.mask_buf.resize(w * h, 0);
    rasterize_path_mask(
        &pools.stroke_out,
        crate::aaa::Rule::NonZero,
        w,
        h,
        crisp_edges,
        &mut pools.scratch,
        &mut pools.mask_buf,
    );
    composite_or_spawn_pattern(
        pm,
        &pools.mask_buf,
        &st.paint,
        st.opacity,
        object_bbox,
        dev_ctm,
        vp,
        current_color,
        second_pass,
        budget,
    )
}

#[allow(clippy::too_many_arguments)]
fn composite_or_spawn_pattern<'a>(
    pm: &mut Pixmap,
    mask: &[u8],
    paint: &'a Paint,
    opacity: f32,
    object_bbox: [f32; 4],
    dev_ctm: Transform,
    vp: [f32; 2],
    current_color: [u8; 4],
    second_pass: Option<SecondPass<'a>>,
    budget: &mut CompileBudget,
) -> Result<Option<RenderSession<'a>>, SvgError> {
    let w = pm.width();
    let h = pm.height();
    let op_u8 = (opacity.clamp(0.0, 1.0) * 255.0).round() as u8;
    if op_u8 == 0 {
        return Ok(None);
    }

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
            for (dst, &cov) in pm.data_mut().chunks_exact_mut(4).zip(mask.iter()) {
                if cov == 0 {
                    continue;
                }
                src_over_pixel(dst, scale_premul(premul, cov));
            }
            Ok(None)
        }
        Paint::Gradient(gdef) => {
            let Some(sampler) =
                GradientSampler::new(gdef, object_bbox, dev_ctm, opacity, current_color, vp)
            else {
                return Ok(None);
            };
            for y in 0..h {
                let row = (y as usize) * (w as usize);
                for x in 0..w {
                    let cov = mask[row + x as usize];
                    if cov == 0 {
                        continue;
                    }
                    let sp = scale_premul(sampler.sample(x, y), cov);
                    let idx = (row + x as usize) * 4;
                    src_over_pixel(&mut pm.data_mut()[idx..idx + 4], sp);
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
            let mask_bytes = mask.len() as u64;
            if let Err(e) = budget.charge_bytes(mask_bytes) {
                budget.release_bytes(prep.charged_bytes);
                return Err(e);
            }
            let tile_tf = prep.tile_root_tf;
            let tile_vp = [prep.tile_w, prep.tile_h];
            let tile_charge = prep.charged_bytes;
            let saved_mask = mask.to_vec();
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
                    second_pass,
                }),
            }))
        }
    }
}

pub(super) fn composite_pattern_mask(pm: &mut Pixmap, mask: &[u8], sampler: &PatternSampler) {
    let w = pm.width();
    let h = pm.height();
    for y in 0..h {
        let row = (y as usize) * (w as usize);
        for x in 0..w {
            let cov = mask[row + x as usize];
            if cov == 0 {
                continue;
            }
            let sp = scale_premul(sampler.sample(x, y), cov);
            let idx = (row + x as usize) * 4;
            src_over_pixel(&mut pm.data_mut()[idx..idx + 4], sp);
        }
    }
}
