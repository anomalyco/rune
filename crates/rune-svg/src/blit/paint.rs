//! Non-recursive fill/stroke path rasterization and paint compositing (solid, gradient, pattern spawn).

use crate::geom::Transform;

use crate::blit::gradient::{GradientLut, GradientSampler};
use crate::blit::mask::rasterize_path_mask_tight;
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
    let Some(rect) = rasterize_path_mask_tight(
        dev_path,
        fill.rule,
        w,
        h,
        crisp_edges,
        &mut pools.scratch,
        &mut pools.mask_buf,
    ) else {
        return Ok(None);
    };
    let tight_len = (rect[2] - rect[0]) as usize * (rect[3] - rect[1]) as usize;
    composite_or_spawn_pattern(
        pm,
        &pools.mask_buf[..tight_len],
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
    let Some(rect) = rasterize_path_mask_tight(
        &pools.stroke_out,
        crate::aaa::Rule::NonZero,
        w,
        h,
        crisp_edges,
        &mut pools.scratch,
        &mut pools.mask_buf,
    ) else {
        return Ok(None);
    };
    let tight_len = (rect[2] - rect[0]) as usize * (rect[3] - rect[1]) as usize;
    composite_or_spawn_pattern(
        pm,
        &pools.mask_buf[..tight_len],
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
    )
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
    let (x0_u, y0_u, x1_u, y1_u) = (x0 as usize, y0 as usize, x1 as usize, y1 as usize);
    let mask_stride = (rect[2] - rect[0]) as usize;
    let sub_w = x1_u - x0_u;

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
            if premul[3] == 255 {
                let mut solid32 = [0u8; 32];
                for px in solid32.as_chunks_mut::<4>().0 {
                    *px = premul;
                }
                for y in y0_u..y1_u {
                    let row = y * w_usize;
                    let src_row = (y - y0_u) * mask_stride;
                    let (dst_chunks, dst_rem) =
                        data[(row + x0_u) * 4..(row + x1_u) * 4].as_chunks_mut::<32>();
                    let (mask_chunks, mask_rem) = mask[src_row..src_row + sub_w].as_chunks::<8>();
                    for (dst32, m8) in dst_chunks.iter_mut().zip(mask_chunks) {
                        let word = u64::from_ne_bytes(*m8);
                        if word == 0 {
                            continue;
                        }
                        if word == u64::MAX {
                            dst32.copy_from_slice(&solid32);
                            continue;
                        }
                        for (dst, &cov) in dst32.as_chunks_mut::<4>().0.iter_mut().zip(m8) {
                            if cov == 255 {
                                *dst = premul;
                            } else if cov != 0 {
                                src_over_pixel(dst, scale_premul(premul, cov));
                            }
                        }
                    }
                    for (dst, &cov) in dst_rem.as_chunks_mut::<4>().0.iter_mut().zip(mask_rem) {
                        if cov == 255 {
                            *dst = premul;
                        } else if cov != 0 {
                            src_over_pixel(dst, scale_premul(premul, cov));
                        }
                    }
                }
            } else {
                for y in y0_u..y1_u {
                    let row = y * w_usize;
                    let src_row = (y - y0_u) * mask_stride;
                    let (dst_chunks, dst_rem) =
                        data[(row + x0_u) * 4..(row + x1_u) * 4].as_chunks_mut::<32>();
                    let (mask_chunks, mask_rem) = mask[src_row..src_row + sub_w].as_chunks::<8>();
                    for (dst32, m8) in dst_chunks.iter_mut().zip(mask_chunks) {
                        let word = u64::from_ne_bytes(*m8);
                        if word == 0 {
                            continue;
                        }
                        if word == u64::MAX {
                            for dst in dst32.as_chunks_mut::<4>().0 {
                                src_over_pixel(dst, premul);
                            }
                            continue;
                        }
                        for (dst, &cov) in dst32.as_chunks_mut::<4>().0.iter_mut().zip(m8) {
                            if cov != 0 {
                                let src = if cov == 255 {
                                    premul
                                } else {
                                    scale_premul(premul, cov)
                                };
                                src_over_pixel(dst, src);
                            }
                        }
                    }
                    for (dst, &cov) in dst_rem.as_chunks_mut::<4>().0.iter_mut().zip(mask_rem) {
                        if cov != 0 {
                            let src = if cov == 255 {
                                premul
                            } else {
                                scale_premul(premul, cov)
                            };
                            src_over_pixel(dst, src);
                        }
                    }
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
                let src_row = (y - y0) as usize * mask_stride;
                sampler.composite_row(
                    y,
                    x0,
                    &mask[src_row..src_row + sub_w],
                    &mut data[(row + x0_u) * 4..(row + x1_u) * 4],
                );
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
            let sub_h = y1_u - y0_u;
            let sub_len = sub_w * sub_h;
            let mask_bytes = sub_len as u64;
            if let Err(e) = budget.charge_bytes(mask_bytes) {
                budget.release_bytes(prep.charged_bytes);
                return Err(e);
            }
            let tile_tf = prep.tile_root_tf;
            let tile_vp = [prep.tile_w, prep.tile_h];
            let tile_charge = prep.charged_bytes;
            let saved_mask = if mask_stride == sub_w {
                mask[..sub_len].to_vec()
            } else {
                let mut saved = Vec::with_capacity(sub_len);
                for y in 0..sub_h {
                    let src_row = y * mask_stride;
                    saved.extend_from_slice(&mask[src_row..src_row + sub_w]);
                }
                saved
            };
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
    let (x0_u, x1_u) = (x0 as usize, x1 as usize);
    let sub_w = x1_u - x0_u;
    let data = pm.data_mut();
    for y in y0..y1 {
        let pm_row = (y as usize) * w_usize;
        let sub_row = (y - y0) as usize * raw_sub_w;
        let (dst_chunks, dst_rem) =
            data[(pm_row + x0_u) * 4..(pm_row + x1_u) * 4].as_chunks_mut::<32>();
        let (mask_chunks, mask_rem) = mask[sub_row..sub_row + sub_w].as_chunks::<8>();
        for (chunk_idx, (dst32, m8)) in dst_chunks.iter_mut().zip(mask_chunks).enumerate() {
            if u64::from_ne_bytes(*m8) == 0 {
                continue;
            }
            let base_x = x0 + (chunk_idx as u32) * 8;
            for (lane, (dst, &cov)) in dst32.as_chunks_mut::<4>().0.iter_mut().zip(m8).enumerate()
            {
                if cov == 0 {
                    continue;
                }
                let sp = scale_premul(sampler.sample(base_x + lane as u32, y), cov);
                src_over_pixel(dst, sp);
            }
        }
        let tail_x = x0 + (mask_chunks.len() as u32) * 8;
        for (lane, (dst, &cov)) in dst_rem
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(mask_rem)
            .enumerate()
        {
            if cov == 0 {
                continue;
            }
            let sp = scale_premul(sampler.sample(tail_x + lane as u32, y), cov);
            src_over_pixel(dst, sp);
        }
    }
}

#[cfg(test)]
#[path = "paint_mask_tests.rs"]
mod paint_mask_tests;
